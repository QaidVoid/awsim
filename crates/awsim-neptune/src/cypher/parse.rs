//! Turns the text of a query into a [`Query`].
//!
//! This is the only module that knows the parser. It also refuses every
//! construct that the evaluator does not run, so that no query gets a wrong
//! answer.

use std::sync::{Arc, LazyLock};

use decypher::ValueTypes;
use decypher::ast::clause::{self, ProjectionItem, SortDirection};
use decypher::ast::expr::{
    self, BinaryOperator, ComparisonOperator, ExistsInner, Expression, Literal, NumberLiteral,
    UnaryOperator,
};
use decypher::ast::pattern::{
    self, LabelExpression, PatternElement, PatternElementChain, RelationshipDirection,
};
use decypher::ast::query::{
    QueryBody, QueryClause, ReadingClause, RegularQuery, SinglePartBody, SinglePartQuery,
    SingleQuery, SingleQueryKind, UpdatingClause,
};
use decypher::sema::{self, Catalog, Signature};

use super::ast::{
    Aggregate, AggregateKind, Arithmetic, Clause, Comparison, Direction, Effects, Expr, HIDDEN,
    Logic, MapProjectionItem, Name, NodePattern, PathPattern, Projection, Quantifier, Query,
    RelPattern, RemoveItem, SetItem, SortKey,
};
use super::eval::ID_PROPERTY;
use super::functions;
use super::value::Value;
use crate::errors::{QueryError, QueryResult};

/// Most nodes and relationships that one search may look for, together with
/// the searches around it. The search goes one level deeper for each, so a
/// limit keeps it on the stack.
const MAX_SEARCH_LENGTH: usize = 400;

const AGGREGATES: &[(&str, AggregateKind)] = &[
    ("avg", AggregateKind::Avg),
    ("collect", AggregateKind::Collect),
    ("count", AggregateKind::Count),
    ("max", AggregateKind::Max),
    ("min", AggregateKind::Min),
    ("percentileCont", AggregateKind::PercentileCont),
    ("percentileDisc", AggregateKind::PercentileDisc),
    ("stDev", AggregateKind::StDev),
    ("stDevP", AggregateKind::StDevP),
    ("sum", AggregateKind::Sum),
];

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let mut catalog = Catalog::empty();
    catalog.set_strict(true);
    for function in functions::FUNCTIONS {
        let most = function.max_arguments.unwrap_or(function.min_arguments);
        let types = vec![argument_type(function.name); most];
        let mut signature = Signature::new(&types).optional(most - function.min_arguments);
        if function.max_arguments.is_none() {
            signature = signature.variadic();
        }
        catalog.register_function(function.name, signature);
    }
    let any = ValueTypes::ANY;
    catalog.register_function("exists", Signature::new(&[any]));
    for (name, kind) in AGGREGATES {
        let arguments: &[_] = match kind {
            AggregateKind::PercentileCont | AggregateKind::PercentileDisc => &[any, any],
            _ => &[any],
        };
        catalog.register_function(name, Signature::new(arguments).aggregate());
    }
    catalog
});

/// The type of the arguments, for the functions that take a graph element.
/// The others check their arguments when they run.
fn argument_type(function: &str) -> ValueTypes {
    match function {
        "type" | "startNode" | "endNode" => ValueTypes::RELATIONSHIP,
        "labels" => ValueTypes::NODE,
        "id" => ValueTypes::NODE | ValueTypes::RELATIONSHIP,
        "length" | "nodes" | "relationships" => ValueTypes::PATH,
        "size" => ValueTypes::LIST | ValueTypes::STRING,
        _ => ValueTypes::ANY,
    }
}

/// Reads and checks a query.
pub fn parse(text: &str) -> QueryResult<Query> {
    let tree = decypher::parse(text).map_err(|error| describe(&error, text))?;
    let mut statements = tree.statements.iter();
    let (Some(statement), None) = (statements.next(), statements.next()) else {
        return Err(QueryError::malformed("Expected exactly one statement."));
    };
    if !statement.options.is_empty() {
        return Err(refused("EXPLAIN, PROFILE or CYPHER before a query"));
    }
    let mut lowering = Lowering::default();
    let lowered = lowering.body(&statement.body);
    // A refusal names the construct, which helps more than what the general
    // checks say about it.
    let (branches, distinct_union) = lowered?;
    sema::analyze_with(&tree, &CATALOG).map_err(|found| {
        found.errors.first().map_or_else(
            || QueryError::malformed("The query is not valid."),
            |error| describe(error, text),
        )
    })?;
    if branches.len() > 1 && lowering.effects.any() {
        return Err(refused("UNION of queries that change data"));
    }
    Ok(Query {
        branches,
        distinct_union,
        parameters: lowering.parameters,
        effects: lowering.effects,
    })
}

fn describe(error: &decypher::error::CypherError, text: &str) -> QueryError {
    let (line, column) = error.span.line_col(text);
    QueryError::malformed(format!("{} (line {line}, column {column})", error.kind))
}

fn refused(construct: &str) -> QueryError {
    QueryError::malformed(format!("{construct} is not supported."))
}

fn name(text: &str) -> Name {
    Arc::from(text)
}

#[derive(Default)]
struct Lowering {
    parameters: Vec<Name>,
    effects: Effects,
    hidden: usize,
    /// Nodes and relationships of the patterns around the part that is read.
    search_length: usize,
    /// Aggregates of the projection that is being read.
    aggregates: Option<Vec<Aggregate>>,
}

impl Lowering {
    fn body(&mut self, body: &QueryBody) -> QueryResult<(Vec<Vec<Clause>>, bool)> {
        match body {
            QueryBody::SingleQuery(query) => Ok((vec![self.single_query(query)?], false)),
            QueryBody::Composite(composite) => {
                let ([], [RegularQuery::Union(union)]) =
                    (&composite.definitions[..], &composite.parts[..])
                else {
                    return Err(refused("A query with NEXT, WHEN or local definitions"));
                };
                let mut branches = vec![self.single_query(&union.single_query)?];
                for branch in &union.unions {
                    branches.push(self.single_query(&branch.single_query)?);
                }
                let distinct = union.unions.iter().filter(|branch| !branch.all).count();
                if distinct != 0 && distinct != union.unions.len() {
                    return Err(refused("UNION together with UNION ALL"));
                }
                Ok((branches, distinct != 0))
            }
            QueryBody::Standalone(_) => Err(refused("CALL")),
            QueryBody::SchemaCommand(_) => Err(refused("A schema command")),
            QueryBody::Show(_) => Err(refused("SHOW")),
            QueryBody::Use(_) => Err(refused("USE")),
        }
    }

    fn single_query(&mut self, query: &SingleQuery) -> QueryResult<Vec<Clause>> {
        if query.use_clause.is_some() {
            return Err(refused("USE"));
        }
        let mut clauses = Vec::new();
        match &query.kind {
            SingleQueryKind::SinglePart(part) => self.final_part(part, &mut clauses)?,
            SingleQueryKind::MultiPart(query) => {
                for part in &query.parts {
                    self.clauses(&part.clauses, &mut clauses)?;
                    clauses.push(self.with(&part.with)?);
                }
                self.final_part(&query.final_part, &mut clauses)?;
            }
            SingleQueryKind::Block(_) => return Err(refused("A query in braces")),
        }
        Ok(clauses)
    }

    fn final_part(&mut self, part: &SinglePartQuery, clauses: &mut Vec<Clause>) -> QueryResult<()> {
        self.clauses(&part.clauses, clauses)?;
        match &part.body {
            SinglePartBody::Return(body) => {
                if body.group_by.is_some() {
                    return Err(refused("GROUP BY"));
                }
                clauses.push(self.projection(ProjectionSource {
                    distinct: body.distinct,
                    star: body.star,
                    items: &body.items,
                    order: body.order.as_ref(),
                    skip: body.skip.as_ref(),
                    limit: body.limit.as_ref(),
                    filter: None,
                    is_return: true,
                })?);
                Ok(())
            }
            SinglePartBody::Finish(_) => Err(refused("FINISH")),
            SinglePartBody::None => Ok(()),
        }
    }

    fn with(&mut self, with: &clause::With) -> QueryResult<Clause> {
        if with.group_by.is_some() {
            return Err(refused("GROUP BY"));
        }
        if with.let_clause {
            return Err(refused("LET"));
        }
        self.projection(ProjectionSource {
            distinct: with.distinct,
            star: with.star,
            items: &with.items,
            order: with.order.as_ref(),
            skip: with.skip.as_ref(),
            limit: with.limit.as_ref(),
            filter: with.where_clause.as_ref(),
            is_return: false,
        })
    }

    fn clauses(&mut self, from: &[QueryClause], into: &mut Vec<Clause>) -> QueryResult<()> {
        for clause in from {
            into.push(match clause {
                QueryClause::Reading(clause) => self.reading_clause(clause)?,
                QueryClause::Updating(clause) => self.updating_clause(clause)?,
                QueryClause::Annotation(_) => return Err(refused("An annotation")),
            });
        }
        Ok(())
    }

    fn reading_clause(&mut self, clause: &ReadingClause) -> QueryResult<Clause> {
        match clause {
            ReadingClause::Match(clause) => self.match_clause(clause),
            ReadingClause::Unwind(clause) => Ok(Clause::Unwind {
                list: self.expr(&clause.expression)?,
                variable: name(&clause.variable.name.name),
            }),
            ReadingClause::InQueryCall(_) => Err(refused("CALL")),
            ReadingClause::CallSubquery(_) => Err(refused("A CALL subquery")),
            ReadingClause::LoadCsv(_) => Err(refused("LOAD CSV")),
            ReadingClause::Show(_) => Err(refused("SHOW")),
        }
    }

    fn match_clause(&mut self, clause: &clause::Match) -> QueryResult<Clause> {
        if clause.mode.is_some() {
            return Err(refused("A match mode"));
        }
        if clause.search.is_some() {
            return Err(refused("SEARCH"));
        }
        if !clause.hints.is_empty() {
            return Err(refused("USING"));
        }
        let length = clause.pattern.parts.iter().map(path_length).sum();
        let (paths, filter) = self.search(length, |lowering| {
            let paths = clause
                .pattern
                .parts
                .iter()
                .map(|part| lowering.path(part))
                .collect::<QueryResult<Vec<_>>>()?;
            Ok((paths, lowering.conditions(clause.where_clause.as_ref())?))
        })?;
        let mut rels = Vec::new();
        for rel in paths.iter().flat_map(|path| &path.rels) {
            if rels.contains(&&rel.variable) {
                return Err(QueryError::malformed(format!(
                    "The relationship `{}` cannot be used twice in one MATCH.",
                    rel.variable
                )));
            }
            rels.push(&rel.variable);
        }
        Ok(Clause::Match {
            optional: clause.optional,
            paths,
            filter,
        })
    }

    fn updating_clause(&mut self, clause: &UpdatingClause) -> QueryResult<Clause> {
        match clause {
            UpdatingClause::Create(clause) => {
                self.effects.writes = true;
                if clause.insert {
                    return Err(refused("INSERT"));
                }
                let paths = clause
                    .pattern
                    .parts
                    .iter()
                    .map(|part| self.path(part))
                    .collect::<QueryResult<_>>()?;
                Ok(Clause::Create(paths))
            }
            UpdatingClause::Merge(clause) => {
                self.effects.writes = true;
                let path = self.search(path_length(&clause.pattern), |lowering| {
                    lowering.path(&clause.pattern)
                })?;
                let (mut on_create, mut on_match) = (Vec::new(), Vec::new());
                for action in &clause.actions {
                    let items = self.set_items(&action.set_items)?;
                    if action.on_match {
                        on_match.extend(items);
                    } else {
                        on_create.extend(items);
                    }
                }
                Ok(Clause::Merge {
                    path,
                    on_create,
                    on_match,
                })
            }
            UpdatingClause::Set(clause) => Ok(Clause::Set(self.set_items(&clause.items)?)),
            UpdatingClause::Remove(clause) => {
                self.effects.deletes = true;
                clause
                    .items
                    .iter()
                    .map(|item| self.remove_item(item))
                    .collect::<QueryResult<_>>()
                    .map(Clause::Remove)
            }
            UpdatingClause::Delete(clause) => {
                self.effects.deletes = true;
                Ok(Clause::Delete {
                    detach: clause.detach,
                    targets: self.exprs(&clause.targets)?,
                })
            }
            UpdatingClause::Foreach(_) => Err(refused("FOREACH")),
        }
    }

    fn set_items(&mut self, items: &[clause::SetItem]) -> QueryResult<Vec<SetItem>> {
        self.effects.writes = true;
        self.effects.deletes = true;
        items
            .iter()
            .map(|item| match item {
                clause::SetItem::Property {
                    property,
                    value,
                    operator: clause::SetOperator::Assign,
                } => {
                    let (target, name) = self.assigned_property(property)?;
                    let value = self.expr(value)?;
                    Ok(SetItem::Property {
                        target,
                        name,
                        value,
                    })
                }
                clause::SetItem::Property { .. } => Err(refused("+= on a property")),
                clause::SetItem::Variable {
                    variable,
                    value,
                    operator,
                } => Ok(SetItem::Properties {
                    variable: name(&variable.name.name),
                    value: self.expr(value)?,
                    keep: matches!(operator, clause::SetOperator::Add),
                }),
                clause::SetItem::DynamicProperty { .. } => {
                    Err(refused("SET with a computed property key"))
                }
                clause::SetItem::Labels { variable, labels } => Ok(SetItem::Labels {
                    variable: name(&variable.name.name),
                    labels: static_labels(labels)?,
                }),
            })
            .collect()
    }

    fn remove_item(&mut self, item: &clause::RemoveItem) -> QueryResult<RemoveItem> {
        match item {
            clause::RemoveItem::Labels { variable, labels } => Ok(RemoveItem::Labels {
                variable: name(&variable.name.name),
                labels: static_labels(labels)?,
            }),
            clause::RemoveItem::Property(property) => {
                let (target, name) = self.assigned_property(property)?;
                Ok(RemoveItem::Property { target, name })
            }
            clause::RemoveItem::DynamicProperty { .. } => {
                Err(refused("REMOVE with a computed property key"))
            }
        }
    }

    /// The entity and the name of a property that `SET` or `REMOVE` changes.
    fn assigned_property(&mut self, property: &Expression) -> QueryResult<(Expr, Name)> {
        let Expression::PropertyLookup { base, property, .. } = property else {
            return Err(refused("SET or REMOVE of something other than a property"));
        };
        if property.name.name == ID_PROPERTY {
            return Err(QueryError::malformed(
                "The id of a node or a relationship (`~id`) cannot be changed.",
            ));
        }
        Ok((self.expr(base)?, name(&property.name.name)))
    }

    fn projection(&mut self, source: ProjectionSource<'_>) -> QueryResult<Clause> {
        self.aggregates = Some(Vec::new());
        let mut columns = Vec::with_capacity(source.items.len());
        for item in source.items {
            columns.push((name(&item.column().0), self.expr(&item.expression)?));
        }
        let returned = self.aggregates.as_ref().map_or(0, Vec::len);
        let mut order = Vec::new();
        for item in source.order.iter().flat_map(|order| &order.items) {
            let expression = self.expr(&item.expression)?;
            if returned > 0 && !is_grouped(&expression, &columns, false) {
                return Err(QueryError::malformed(
                    "ORDER BY after an aggregation can only use the returned columns.",
                ));
            }
            order.push(SortKey {
                expression,
                descending: matches!(item.direction, Some(SortDirection::Descending)),
            });
        }
        let aggregates = self.aggregates.take().unwrap_or_default();
        if aggregates.len() != returned {
            return Err(QueryError::malformed(
                "ORDER BY can only use an aggregate function that is also returned.",
            ));
        }
        let filter = source.filter.map(|filter| self.expr(filter)).transpose()?;
        Ok(Clause::Project(Projection {
            distinct: source.distinct,
            star: source.star,
            columns,
            aggregates,
            order,
            skip: self.row_count("SKIP", source.skip)?,
            limit: self.row_count("LIMIT", source.limit)?,
            filter,
            is_return: source.is_return,
        }))
    }

    fn row_count(&mut self, clause: &str, count: Option<&Expression>) -> QueryResult<Option<Expr>> {
        let Some(count) = count else {
            return Ok(None);
        };
        match self.expr(count)? {
            count @ (Expr::Parameter(_) | Expr::Constant(_)) => Ok(Some(count)),
            _ => Err(refused(&format!("{clause} with a non-static value"))),
        }
    }

    fn conditions(&mut self, condition: Option<&Expression>) -> QueryResult<Vec<Expr>> {
        let mut conditions = Vec::new();
        if let Some(condition) = condition {
            split_and(self.expr(condition)?, &mut conditions);
        }
        Ok(conditions)
    }

    fn path(&mut self, part: &pattern::PatternPart) -> QueryResult<PathPattern> {
        if part.selector.is_some() {
            return Err(refused(
                "shortestPath(), allShortestPaths() or a path selector",
            ));
        }
        let variable = part.variable.as_ref().map(|v| name(&v.name.name));
        match &part.anonymous.element {
            PatternElement::Path { start, chains } => self.chain(variable, start, chains),
            PatternElement::Parenthesized {
                variable: None,
                selector: None,
                element,
                where_clause: None,
            } => match &**element {
                PatternElement::Path { start, chains } => self.chain(variable, start, chains),
                _ => Err(refused("A nested path pattern")),
            },
            _ => Err(refused("A quantified or nested path pattern")),
        }
    }

    /// Reads a pattern that a search looks for, with the parts that the search
    /// computes.
    fn search<T>(
        &mut self,
        length: usize,
        read: impl FnOnce(&mut Self) -> QueryResult<T>,
    ) -> QueryResult<T> {
        self.search_length += length;
        if self.search_length > MAX_SEARCH_LENGTH {
            return Err(refused(&format!(
                "A pattern with more than {MAX_SEARCH_LENGTH} nodes and relationships"
            )));
        }
        let result = read(self)?;
        self.search_length -= length;
        Ok(result)
    }

    fn chain(
        &mut self,
        variable: Option<Name>,
        start: &pattern::NodePattern,
        chains: &[PatternElementChain],
    ) -> QueryResult<PathPattern> {
        let mut nodes = vec![self.node(start)?];
        let mut rels = Vec::with_capacity(chains.len());
        for chain in chains {
            rels.push(self.rel(&chain.relationship)?);
            nodes.push(self.node(&chain.node)?);
        }
        Ok(PathPattern {
            variable,
            nodes,
            rels,
        })
    }

    fn node(&mut self, node: &pattern::NodePattern) -> QueryResult<NodePattern> {
        if node.where_clause.is_some() {
            return Err(refused("WHERE inside of a pattern"));
        }
        Ok(NodePattern {
            variable: self.pattern_variable(node.variable.as_ref()),
            labels: static_labels(&node.labels)?,
            properties: self.pattern_properties(node.properties.as_ref())?,
        })
    }

    fn rel(&mut self, rel: &pattern::RelationshipPattern) -> QueryResult<RelPattern> {
        if rel.quantifier.is_some() {
            return Err(refused("A quantified relationship"));
        }
        let detail = rel.detail.as_ref();
        if detail.is_some_and(|detail| detail.where_clause.is_some()) {
            return Err(refused("WHERE inside of a pattern"));
        }
        let mut types = Vec::new();
        if let Some(expression) = detail.and_then(|detail| detail.types.as_ref()) {
            relationship_types(expression, &mut types)?;
        }
        let range = detail
            .and_then(|detail| detail.range.as_ref())
            .map(|range| -> QueryResult<(usize, usize)> {
                let bound = |bound: Option<i64>, default: usize| match bound {
                    Some(bound) => usize::try_from(bound)
                        .map_err(|_| QueryError::malformed("A path length cannot be negative.")),
                    None => Ok(default),
                };
                Ok((bound(range.start, 1)?, bound(range.end, usize::MAX)?))
            })
            .transpose()?;
        let properties =
            self.pattern_properties(detail.and_then(|detail| detail.properties.as_ref()))?;
        if range.is_some() {
            let mut constant = true;
            for (_, value) in &properties {
                value.free_variables(&mut |_| constant = false);
            }
            if !constant {
                return Err(QueryError::unsupported(
                    "Property predicate over variable-length relationships with non-constant \
                     expression is not supported in this release.",
                ));
            }
        }
        Ok(RelPattern {
            variable: self.pattern_variable(detail.and_then(|detail| detail.variable.as_ref())),
            direction: match rel.direction {
                RelationshipDirection::Left => Direction::Incoming,
                RelationshipDirection::Right => Direction::Outgoing,
                RelationshipDirection::Both | RelationshipDirection::Undirected => {
                    Direction::Either
                }
            },
            types,
            range,
            properties,
        })
    }

    fn pattern_variable(&mut self, variable: Option<&decypher::ast::names::Variable>) -> Name {
        match variable {
            Some(variable) => name(&variable.name.name),
            None => {
                self.hidden += 1;
                name(&format!("{HIDDEN}{}", self.hidden))
            }
        }
    }

    fn pattern_properties(
        &mut self,
        properties: Option<&pattern::Properties>,
    ) -> QueryResult<Vec<(Name, Expr)>> {
        match properties {
            None => Ok(Vec::new()),
            Some(pattern::Properties::Map(map)) => self.entries(map),
            Some(pattern::Properties::Parameter(_)) => {
                Err(refused("A parameter as the property map of a pattern"))
            }
        }
    }

    fn entries(&mut self, map: &expr::MapLiteral) -> QueryResult<Vec<(Name, Expr)>> {
        map.entries
            .iter()
            .map(|(key, value)| Ok((name(&key.name.name), self.expr(value)?)))
            .collect()
    }

    fn exprs(&mut self, expressions: &[Expression]) -> QueryResult<Vec<Expr>> {
        expressions.iter().map(|item| self.expr(item)).collect()
    }

    fn boxed(&mut self, expression: &Expression) -> QueryResult<Box<Expr>> {
        self.expr(expression).map(Box::new)
    }

    fn optional(&mut self, expression: Option<&Expression>) -> QueryResult<Option<Box<Expr>>> {
        expression.map(|item| self.boxed(item)).transpose()
    }

    fn expr(&mut self, expression: &Expression) -> QueryResult<Expr> {
        Ok(match expression {
            Expression::Literal(literal) => self.literal(literal)?,
            Expression::Variable(variable) => Expr::Variable(name(&variable.name.name)),
            Expression::Parameter(parameter) => {
                let name = name(&parameter.name.name);
                if !self.parameters.contains(&name) {
                    self.parameters.push(name.clone());
                }
                Expr::Parameter(name)
            }
            Expression::PropertyLookup { base, property, .. } => {
                Expr::Property(self.boxed(base)?, name(&property.name.name))
            }
            Expression::NodeLabels { base, labels, .. } => {
                Expr::HasLabels(self.boxed(base)?, static_labels(labels)?)
            }
            Expression::BinaryOp { op, lhs, rhs, .. } => {
                let (a, b) = (self.boxed(lhs)?, self.boxed(rhs)?);
                match op {
                    BinaryOperator::Add => Expr::Arithmetic(Arithmetic::Add, a, b),
                    BinaryOperator::Subtract => Expr::Arithmetic(Arithmetic::Subtract, a, b),
                    BinaryOperator::Multiply => Expr::Arithmetic(Arithmetic::Multiply, a, b),
                    BinaryOperator::Divide => Expr::Arithmetic(Arithmetic::Divide, a, b),
                    BinaryOperator::Modulo => Expr::Arithmetic(Arithmetic::Modulo, a, b),
                    BinaryOperator::And => Expr::Logic(Logic::And, a, b),
                    BinaryOperator::Or => Expr::Logic(Logic::Or, a, b),
                    BinaryOperator::Xor => Expr::Logic(Logic::Xor, a, b),
                    BinaryOperator::Power => return Err(refused("The ^ operator")),
                    BinaryOperator::Concat => return Err(refused("The || operator")),
                }
            }
            Expression::UnaryOp { op, operand, .. } => match op {
                UnaryOperator::Not => Expr::Not(self.boxed(operand)?),
                UnaryOperator::Negate => match self.expr(operand)? {
                    Expr::Constant(Value::Int(value)) if value != i64::MIN => {
                        Expr::Constant(Value::Int(-value))
                    }
                    Expr::Constant(Value::Float(value)) => Expr::Constant(Value::Float(-value)),
                    operand => Expr::Negate(Box::new(operand)),
                },
                UnaryOperator::Plus => return Err(refused("The unary + operator")),
            },
            Expression::Comparison { lhs, operators, .. } => {
                let first = self.boxed(lhs)?;
                let rest = operators
                    .iter()
                    .map(|(operator, value)| Ok((comparison(operator)?, self.expr(value)?)))
                    .collect::<QueryResult<_>>()?;
                Expr::Compare(first, rest)
            }
            Expression::ListIndex { list, index, .. } => {
                Expr::Index(self.boxed(list)?, self.boxed(index)?)
            }
            Expression::ListSlice {
                list, start, end, ..
            } => Expr::Slice(
                self.boxed(list)?,
                self.optional(start.as_deref())?,
                self.optional(end.as_deref())?,
            ),
            Expression::In { lhs, rhs, .. } => Expr::In(self.boxed(lhs)?, self.boxed(rhs)?),
            Expression::IsNull {
                operand, negated, ..
            } => {
                let test = Expr::IsNull(self.boxed(operand)?);
                if *negated {
                    Expr::Not(Box::new(test))
                } else {
                    test
                }
            }
            Expression::FunctionCall(call) => self.call(call)?,
            Expression::CountStar { .. } => self.aggregate(Aggregate {
                kind: AggregateKind::Count,
                distinct: false,
                argument: None,
                percentile: None,
            })?,
            Expression::Case(case) => Expr::Case {
                operand: self.optional(case.scrutinee.as_deref())?,
                arms: case
                    .alternatives
                    .iter()
                    .map(|arm| Ok((self.expr(&arm.when)?, self.expr(&arm.then)?)))
                    .collect::<QueryResult<_>>()?,
                default: self.optional(case.default.as_deref())?,
            },
            Expression::ListComprehension(list) => Expr::ListComprehension {
                variable: name(&list.variable.name.name),
                list: self.boxed(&list.collection)?,
                filter: self.optional(list.filter.as_deref())?,
                map: self.optional(list.map.as_ref())?,
            },
            Expression::PatternComprehension(comprehension) => {
                let variable = comprehension.variable.as_ref().map(|v| name(&v.name.name));
                let pattern = &comprehension.pattern;
                self.search(chain_length(&pattern.chains), |lowering| {
                    Ok(Expr::PatternComprehension {
                        path: Box::new(lowering.chain(
                            variable,
                            &pattern.start,
                            &pattern.chains,
                        )?),
                        filter: lowering.conditions(comprehension.where_clause.as_ref())?,
                        map: lowering.boxed(&comprehension.map)?,
                    })
                })?
            }
            Expression::All(filter) => self.quantifier(Quantifier::All, filter)?,
            Expression::Any(filter) => self.quantifier(Quantifier::Any, filter)?,
            Expression::None(filter) => self.quantifier(Quantifier::None, filter)?,
            Expression::Single(filter) => self.quantifier(Quantifier::Single, filter)?,
            Expression::Reduce(reduce) => self.reduce(reduce)?,
            Expression::Parenthesized { expression, .. } => self.expr(expression)?,
            Expression::Pattern(pattern) => Expr::PatternExists(Box::new(
                self.search(chain_length(&pattern.chains), |lowering| {
                    lowering.chain(None, &pattern.start, &pattern.chains)
                })?,
            )),
            Expression::Exists(exists) => match &*exists.inner {
                ExistsInner::Pattern(pattern, None) if pattern.parts.len() == 1 => {
                    let part = &pattern.parts[0];
                    Expr::PatternExists(Box::new(
                        self.search(path_length(part), |lowering| lowering.path(part))?,
                    ))
                }
                _ => return Err(refused("An EXISTS subquery")),
            },
            Expression::MapProjection(projection) => {
                let base = name(&projection.base.name.name);
                let items = projection
                    .items
                    .iter()
                    .map(|item| self.map_projection_item(&base, item))
                    .collect::<QueryResult<_>>()?;
                Expr::MapProjection { base, items }
            }
            Expression::CountSubquery(_) => return Err(refused("A COUNT subquery")),
            Expression::CollectSubquery(_) => return Err(refused("A COLLECT subquery")),
            Expression::MapComprehension(_) => return Err(refused("A map comprehension")),
            Expression::IsNormalized { .. } | Expression::Normalize { .. } => {
                return Err(refused("NORMALIZE"));
            }
            Expression::Chronological { .. } => return Err(refused("A temporal comparison")),
            Expression::IsTyped { .. } => return Err(refused("A type predicate (IS ::)")),
            Expression::Trim { .. } => return Err(refused("trim() with a FROM argument")),
            Expression::CaseOperand { .. } => return Err(refused("CASE with a predicate operand")),
            Expression::InterpolatedString(_) => return Err(refused("An interpolated string")),
        })
    }

    fn literal(&mut self, literal: &Literal) -> QueryResult<Expr> {
        Ok(match literal {
            Literal::Number { value, .. } => Expr::Constant(match value {
                NumberLiteral::Integer(value) => Value::Int(*value),
                NumberLiteral::Float(value) => Value::Float(*value),
            }),
            Literal::String(text) => Expr::Constant(Value::string(text.value.as_str())),
            Literal::Boolean { value, .. } => Expr::Constant(Value::Bool(*value)),
            Literal::Null { .. } => Expr::Constant(Value::Null),
            Literal::List(list) => Expr::List(self.exprs(&list.elements)?),
            Literal::Map(map) => Expr::Map(self.entries(map)?),
        })
    }

    fn map_projection_item(
        &mut self,
        base: &Name,
        item: &expr::MapProjectionItem,
    ) -> QueryResult<MapProjectionItem> {
        Ok(match item {
            expr::MapProjectionItem::AllProperties { .. } => MapProjectionItem::AllProperties,
            expr::MapProjectionItem::PropertyLookup { property } => {
                let name = name(&property.name.name);
                let value = Expr::Property(Box::new(Expr::Variable(base.clone())), name.clone());
                MapProjectionItem::Entry(name, value)
            }
            expr::MapProjectionItem::Literal { key, value } => {
                MapProjectionItem::Entry(name(&key.name.name), self.expr(value)?)
            }
            expr::MapProjectionItem::Variable { variable } => {
                let name = name(&variable.name.name);
                MapProjectionItem::Entry(name.clone(), Expr::Variable(name))
            }
        })
    }

    fn quantifier(
        &mut self,
        kind: Quantifier,
        filter: &expr::FilterExpression,
    ) -> QueryResult<Expr> {
        let Some(predicate) = &filter.predicate else {
            return Err(refused("A list predicate without WHERE"));
        };
        Ok(Expr::Quantifier {
            kind,
            variable: name(&filter.variable.name.name),
            list: self.boxed(&filter.collection)?,
            filter: self.boxed(predicate)?,
        })
    }

    fn reduce(&mut self, reduce: &expr::ReduceExpression) -> QueryResult<Expr> {
        let accumulator = name(&reduce.accumulator.name.name);
        let step = self.expr(&reduce.expression)?;
        let allowed = matches!(
            &step,
            Expr::Arithmetic(Arithmetic::Add | Arithmetic::Multiply, first, _)
                if **first == Expr::Variable(accumulator.clone())
        );
        if !allowed || reduce.predicate.is_some() {
            return Err(refused(
                "reduce() with an expression other than `accumulator + value` or \
                 `accumulator * value`",
            ));
        }
        Ok(Expr::Reduce {
            accumulator,
            initial: self.boxed(&reduce.init)?,
            variable: name(&reduce.variable.name.name),
            list: self.boxed(&reduce.list)?,
            step: Box::new(step),
        })
    }

    fn call(&mut self, call: &expr::FunctionInvocation) -> QueryResult<Expr> {
        let called: Vec<&str> = call.name.iter().map(|part| part.name.as_str()).collect();
        let called = called.join(".");
        if let Some((_, kind)) = AGGREGATES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&called))
        {
            let mut arguments = self.exprs(&call.arguments)?.into_iter();
            let aggregate = Aggregate {
                kind: *kind,
                distinct: call.distinct,
                argument: arguments.next(),
                percentile: arguments.next(),
            };
            if aggregate.argument.is_none() {
                return Err(QueryError::malformed(format!(
                    "`{called}` takes an argument."
                )));
            }
            return self.aggregate(aggregate);
        }
        if call.distinct {
            return Err(QueryError::malformed(format!(
                "DISTINCT is not allowed in `{called}`, which is not an aggregate function."
            )));
        }
        if called.eq_ignore_ascii_case("exists")
            && let [argument] = &call.arguments[..]
        {
            return Ok(match self.expr(argument)? {
                pattern @ Expr::PatternExists(_) => pattern,
                property @ Expr::Property(..) => {
                    Expr::Not(Box::new(Expr::IsNull(Box::new(property))))
                }
                _ => {
                    return Err(QueryError::malformed(
                        "exists() takes a property or a pattern.",
                    ));
                }
            });
        }
        let Some(function) = functions::find(&called) else {
            return Err(QueryError::malformed(format!(
                "The function `{called}` is not supported."
            )));
        };
        Ok(Expr::Call(function, self.exprs(&call.arguments)?))
    }

    fn aggregate(&mut self, aggregate: Aggregate) -> QueryResult<Expr> {
        let Some(aggregates) = &mut self.aggregates else {
            return Err(QueryError::malformed(
                "An aggregate function is only allowed in WITH and RETURN.",
            ));
        };
        let known = aggregates.iter().position(|known| *known == aggregate);
        Ok(Expr::Aggregate(known.unwrap_or_else(|| {
            aggregates.push(aggregate);
            aggregates.len() - 1
        })))
    }
}

struct ProjectionSource<'a> {
    distinct: bool,
    star: bool,
    items: &'a [ProjectionItem],
    order: Option<&'a clause::Order>,
    skip: Option<&'a Expression>,
    limit: Option<&'a Expression>,
    filter: Option<&'a Expression>,
    is_return: bool,
}

/// Whether each row of an aggregation has one value for a part of a sort key.
/// `nested` tells that the part stands beside an aggregate function.
fn is_grouped(part: &Expr, columns: &[(Name, Expr)], nested: bool) -> bool {
    let is_column = columns.iter().any(|(_, expr)| expr == part);
    match part {
        Expr::Aggregate(_) => true,
        Expr::Variable(name) => is_column || columns.iter().any(|(alias, _)| alias == name),
        Expr::Property(..) if is_column => true,
        _ if is_column && !nested => true,
        _ => {
            let nested = nested || part.has_aggregate();
            part.all_children(&mut |child| is_grouped(child, columns, nested))
        }
    }
}

/// Number of nodes and relationships of a path pattern.
fn path_length(part: &pattern::PatternPart) -> usize {
    let mut element = &part.anonymous.element;
    while let PatternElement::Parenthesized { element: inner, .. } = element {
        element = inner;
    }
    match element {
        PatternElement::Path { chains, .. } => chain_length(chains),
        _ => 0,
    }
}

fn chain_length(chains: &[PatternElementChain]) -> usize {
    2 * chains.len() + 1
}

fn split_and(condition: Expr, into: &mut Vec<Expr>) {
    match condition {
        Expr::Logic(Logic::And, a, b) => {
            split_and(*a, into);
            split_and(*b, into);
        }
        other => into.push(other),
    }
}

fn comparison(operator: &ComparisonOperator) -> QueryResult<Comparison> {
    Ok(match operator {
        ComparisonOperator::Eq => Comparison::Equal,
        ComparisonOperator::Ne => Comparison::NotEqual,
        ComparisonOperator::Lt => Comparison::Less,
        ComparisonOperator::Le => Comparison::LessOrEqual,
        ComparisonOperator::Gt => Comparison::Greater,
        ComparisonOperator::Ge => Comparison::GreaterOrEqual,
        ComparisonOperator::StartsWith => Comparison::StartsWith,
        ComparisonOperator::EndsWith => Comparison::EndsWith,
        ComparisonOperator::Contains => Comparison::Contains,
        ComparisonOperator::RegexMatch => return Err(refused("The =~ operator")),
    })
}

fn static_labels(labels: &[LabelExpression]) -> QueryResult<Vec<Name>> {
    labels
        .iter()
        .map(|label| match label {
            LabelExpression::Static(label) => Ok(name(&label.name)),
            _ => Err(refused("A label expression other than `:A:B`")),
        })
        .collect()
}

fn relationship_types(types: &LabelExpression, into: &mut Vec<Name>) -> QueryResult<()> {
    match types {
        LabelExpression::Static(kind) => {
            into.push(name(&kind.name));
            Ok(())
        }
        LabelExpression::Or { lhs, rhs, .. } => {
            relationship_types(lhs, into)?;
            relationship_types(rhs, into)
        }
        _ => Err(refused("A relationship type expression other than `:A|B`")),
    }
}
