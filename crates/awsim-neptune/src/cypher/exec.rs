use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::Arc;

use super::aggregate::Accumulator;
use super::ast::{
    Clause, Direction, Expr, HIDDEN, Name, PathPattern, Projection, Query, RemoveItem, SetItem,
    SortKey,
};
use super::eval::{Context, ID_PROPERTY, Run, Scope};
use super::matcher::Matcher;
use super::seen::Seen;
use super::value::{MAX_ANSWER_LENGTH, Path, Value};
use crate::errors::{QueryError, QueryResult};
use crate::graph::{Graph, Node, Properties, Rel};

/// Most rows that a query may hold at one time.
const MAX_ROWS: usize = 2_000_000;

/// Label that Neptune gives to a node without labels.
const DEFAULT_LABEL: &str = "vertex";

type Row = Vec<Value>;

/// The graph that a query runs on.
pub enum Target<'g> {
    /// For queries without effects.
    Read(&'g Graph),
    Write(&'g mut Graph),
}

impl Target<'_> {
    fn graph(&self) -> &Graph {
        match self {
            Target::Read(graph) => graph,
            Target::Write(graph) => graph,
        }
    }

    fn graph_mut(&mut self) -> QueryResult<&mut Graph> {
        match self {
            Target::Read(_) => Err(QueryError::internal()),
            Target::Write(graph) => Ok(graph),
        }
    }
}

/// Runs a query and returns its result in Neptune's JSON form.
pub fn execute(query: &Query, target: &mut Target<'_>, run: &Run) -> QueryResult<String> {
    if let Some(missing) = query
        .parameters
        .iter()
        .find(|name| !run.parameters.contains_key(*name))
    {
        return Err(QueryError::malformed(format!(
            "Expected parameter(s): {missing}"
        )));
    }
    let mut result = Table::default();
    for branch in &query.branches {
        let table = Execution {
            target,
            run,
            table: Table::single_row(),
            deleted: Vec::new(),
        }
        .run(branch)?;
        result.append(table)?;
    }
    if query.distinct_union {
        result.keep_distinct(run)?;
    }
    result.to_json(target.graph())
}

/// The rows between two clauses.
#[derive(Default)]
struct Table {
    columns: Vec<Name>,
    rows: Vec<Row>,
}

impl Table {
    fn single_row() -> Self {
        Self {
            columns: Vec::new(),
            rows: vec![Row::new()],
        }
    }

    fn append(&mut self, other: Table) -> QueryResult<()> {
        if self.columns.is_empty() {
            *self = other;
            return Ok(());
        }
        let order: Vec<Option<usize>> = self
            .columns
            .iter()
            .map(|column| other.columns.iter().position(|name| name == column))
            .collect();
        for row in other.rows {
            let values = order.iter().map(|index| {
                index
                    .and_then(|index| row.get(index).cloned())
                    .unwrap_or(Value::Null)
            });
            push_row(&mut self.rows, values.collect())?;
        }
        Ok(())
    }

    fn keep_distinct(&mut self, run: &Run) -> QueryResult<()> {
        let mut seen = Seen::default();
        for row in std::mem::take(&mut self.rows) {
            if seen.insert(run, &row)? {
                self.rows.push(row);
            }
        }
        Ok(())
    }

    fn to_json(&self, graph: &Graph) -> QueryResult<String> {
        let keys: Vec<String> = self
            .columns
            .iter()
            .map(|column| serde_json::Value::from(&**column).to_string())
            .collect();
        let mut json = String::from("{\"results\":[");
        for (index, row) in self.rows.iter().enumerate() {
            json.push_str(if index > 0 { ",{" } else { "{" });
            for (index, (key, value)) in keys.iter().zip(row).enumerate() {
                if index > 0 {
                    json.push(',');
                }
                json.push_str(key);
                json.push(':');
                value.write_json(graph, &mut json);
                if json.len() > MAX_ANSWER_LENGTH {
                    return Err(QueryError::out_of_memory());
                }
            }
            json.push('}');
        }
        json.push_str("]}");
        Ok(json)
    }
}

fn push_row(rows: &mut Vec<Row>, row: Row) -> QueryResult<()> {
    if rows.len() >= MAX_ROWS {
        return Err(QueryError::out_of_memory());
    }
    rows.push(row);
    Ok(())
}

struct Execution<'t, 'g> {
    target: &'t mut Target<'g>,
    run: &'t Run,
    table: Table,
    /// Deleted nodes whose relationships are not checked yet.
    deleted: Vec<u64>,
}

impl Execution<'_, '_> {
    fn run(mut self, clauses: &[Clause]) -> QueryResult<Table> {
        for clause in clauses {
            if !matches!(
                clause,
                Clause::Set(_) | Clause::Remove(_) | Clause::Delete { .. }
            ) {
                self.check_deleted()?;
            }
            match clause {
                Clause::Match {
                    optional,
                    paths,
                    filter,
                } => self.match_paths(*optional, paths, filter)?,
                Clause::Unwind { list, variable } => self.unwind(list, variable)?,
                Clause::Create(paths) => self.create(paths)?,
                Clause::Merge {
                    path,
                    on_create,
                    on_match,
                } => self.merge(path, on_create, on_match)?,
                Clause::Set(items) => {
                    let table = std::mem::take(&mut self.table);
                    for row in &table.rows {
                        self.set(items, &Scope::row(&table.columns, row))?;
                    }
                    self.table = table;
                }
                Clause::Remove(items) => {
                    let table = std::mem::take(&mut self.table);
                    for row in &table.rows {
                        self.remove(items, &Scope::row(&table.columns, row))?;
                    }
                    self.table = table;
                }
                Clause::Delete { detach, targets } => self.delete(*detach, targets)?,
                Clause::Project(projection) => self.project(projection)?,
            }
        }
        self.check_deleted()?;
        match clauses.last() {
            Some(Clause::Project(projection)) if projection.is_return => Ok(self.table),
            _ => Ok(Table::default()),
        }
    }

    fn context(&self) -> Context<'_> {
        Context {
            graph: self.target.graph(),
            run: self.run,
        }
    }

    fn match_paths(
        &mut self,
        optional: bool,
        paths: &[PathPattern],
        filter: &[Expr],
    ) -> QueryResult<()> {
        let matcher = Matcher::new(paths, filter);
        let input = std::mem::take(&mut self.table);
        let added = new_names(&input.columns, matcher.variables());
        let mut rows = Vec::new();
        for row in &input.rows {
            let before = rows.len();
            matcher.run(
                self.context(),
                &Scope::row(&input.columns, row),
                &mut |scope| {
                    let found = extended(row, &added, scope);
                    let hops = found[row.len()..].iter().map(|value| match value {
                        Value::List(hops) => hops.len(),
                        Value::Path(path) => path.nodes.len(),
                        _ => 0,
                    });
                    self.run.keep_parts(hops.sum())?;
                    push_row(&mut rows, found)?;
                    Ok(ControlFlow::Continue(()))
                },
            )?;
            if optional && rows.len() == before {
                push_row(&mut rows, extended(row, &added, &Scope::default()))?;
            }
        }
        self.table = Table {
            columns: [input.columns, added].concat(),
            rows,
        };
        Ok(())
    }

    fn unwind(&mut self, list: &Expr, variable: &Name) -> QueryResult<()> {
        let input = std::mem::take(&mut self.table);
        let mut rows = Vec::new();
        for row in &input.rows {
            let scope = Scope::row(&input.columns, row);
            let list = self.context().eval(list, &scope)?;
            self.run.keep(&list)?;
            match list {
                Value::Null => {}
                Value::List(items) => {
                    for item in items.iter() {
                        self.run.tick()?;
                        push_row(&mut rows, with_value(row, item.clone()))?;
                    }
                }
                single => push_row(&mut rows, with_value(row, single))?,
            }
        }
        self.table = Table {
            columns: [input.columns, vec![variable.clone()]].concat(),
            rows,
        };
        Ok(())
    }

    fn create(&mut self, paths: &[PathPattern]) -> QueryResult<()> {
        let input = std::mem::take(&mut self.table);
        let added = new_names(&input.columns, paths.iter().flat_map(pattern_names));
        let mut rows = Vec::with_capacity(input.rows.len());
        for row in &input.rows {
            let mut created = Bindings::default();
            for path in paths {
                self.create_path(path, &Scope::row(&input.columns, row), &mut created)?;
            }
            rows.push(extended(row, &added, &created.scope()));
        }
        self.table = Table {
            columns: [input.columns, added].concat(),
            rows,
        };
        Ok(())
    }

    fn merge(
        &mut self,
        path: &PathPattern,
        on_create: &[SetItem],
        on_match: &[SetItem],
    ) -> QueryResult<()> {
        let paths = std::slice::from_ref(path);
        let matcher = Matcher::new(paths, &[]);
        let input = std::mem::take(&mut self.table);
        let added = new_names(&input.columns, pattern_names(path));
        let columns = [input.columns.clone(), added.clone()].concat();
        let mut rows = Vec::new();
        for row in &input.rows {
            let scope = Scope::row(&input.columns, row);
            self.check_merge(path, &scope)?;
            let first = rows.len();
            matcher.run(self.context(), &scope, &mut |found| {
                push_row(&mut rows, extended(row, &added, found))?;
                Ok(ControlFlow::Continue(()))
            })?;
            let actions = if rows.len() == first {
                let mut created = Bindings::default();
                self.create_path(path, &scope, &mut created)?;
                push_row(&mut rows, extended(row, &added, &created.scope()))?;
                on_create
            } else {
                on_match
            };
            for row in &rows[first..] {
                self.set(actions, &Scope::row(&columns, row))?;
            }
        }
        self.table = Table { columns, rows };
        Ok(())
    }

    /// A null in a `MERGE` pattern would never match and would create a new
    /// element each time, so it is an error.
    fn check_merge(&self, path: &PathPattern, scope: &Scope<'_>) -> QueryResult<()> {
        let nodes = path.nodes.iter().map(|node| &node.properties);
        let rels = path.rels.iter().map(|rel| &rel.properties);
        for (name, value) in nodes.chain(rels).flatten() {
            if self.context().eval(value, scope)? == Value::Null {
                return Err(QueryError::bad_request(format!(
                    "Cannot merge because the property value for '{name}' is null."
                )));
            }
        }
        for node in &path.nodes {
            if scope.get(&node.variable) == Some(&Value::Null) {
                return Err(QueryError::bad_request(format!(
                    "Cannot merge a relationship because the node `{}` is null.",
                    node.variable
                )));
            }
        }
        Ok(())
    }

    fn create_path(
        &mut self,
        path: &PathPattern,
        row: &Scope<'_>,
        created: &mut Bindings,
    ) -> QueryResult<()> {
        let mut nodes = Vec::with_capacity(path.nodes.len());
        for pattern in &path.nodes {
            let known = created.scope().within(row).get(&pattern.variable).cloned();
            let key = match known {
                Some(Value::Node(key)) => {
                    self.context().live_node(key)?;
                    key
                }
                Some(other) => {
                    return Err(super::eval::type_error(
                        &format!("`{}`", pattern.variable),
                        "a Node",
                        &other,
                    ));
                }
                None => {
                    let (id, properties) = self.new_entity(&pattern.properties, row, created)?;
                    let mut labels: Vec<Name> = Vec::with_capacity(1);
                    for label in &pattern.labels {
                        if !labels.contains(label) {
                            labels.push(label.clone());
                        }
                    }
                    if labels.is_empty() {
                        labels.push(DEFAULT_LABEL.into());
                    }
                    let key = self.target.graph_mut()?.add_node(Node {
                        id,
                        labels,
                        properties,
                    })?;
                    created.add(&pattern.variable, Value::Node(key));
                    key
                }
            };
            nodes.push(key);
        }
        let mut rels = Vec::with_capacity(path.rels.len());
        for (index, pattern) in path.rels.iter().enumerate() {
            let ([kind], None) = (&pattern.types[..], pattern.range) else {
                return Err(QueryError::malformed(
                    "A relationship to create needs exactly one type.",
                ));
            };
            let (left, right) = (nodes[index], nodes[index + 1]);
            let (start, end) = match pattern.direction {
                Direction::Incoming => (right, left),
                Direction::Outgoing | Direction::Either => (left, right),
            };
            let (id, properties) = self.new_entity(&pattern.properties, row, created)?;
            let key = self.target.graph_mut()?.add_rel(Rel {
                id,
                kind: kind.clone(),
                start,
                end,
                properties,
            })?;
            created.add(&pattern.variable, Value::Rel(key));
            rels.push(key);
        }
        if let Some(variable) = &path.variable {
            created.add(variable, Value::Path(Arc::new(Path { nodes, rels })));
        }
        Ok(())
    }

    /// The id and the properties of a new node or relationship.
    fn new_entity(
        &self,
        pattern: &[(Name, Expr)],
        row: &Scope<'_>,
        created: &Bindings,
    ) -> QueryResult<(Name, Properties)> {
        let mut id = None;
        let mut properties = Properties::new();
        for (name, value) in pattern {
            self.run.tick()?;
            let value = self.context().eval(value, &created.scope().within(row))?;
            self.run.keep(&value)?;
            if **name == *ID_PROPERTY {
                match value {
                    Value::Str(text) if !text.is_empty() => id = Some(text),
                    _ => {
                        return Err(QueryError::bad_request(
                            "The custom id (`~id`) must be a string that is not empty.",
                        ));
                    }
                }
            } else {
                store_property(&mut properties, name, &value)?;
            }
        }
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string().into());
        Ok((id, properties))
    }

    fn set(&mut self, items: &[SetItem], scope: &Scope<'_>) -> QueryResult<()> {
        for item in items {
            match item {
                SetItem::Property {
                    target,
                    name,
                    value,
                } => {
                    let context = self.context();
                    let target = context.eval(target, scope)?;
                    let value = context.eval(value, scope)?;
                    self.run.keep(&value)?;
                    self.change_properties(&target, |properties| {
                        store_property(properties, name, &value)
                    })?;
                }
                SetItem::Properties {
                    variable,
                    value,
                    keep,
                } => {
                    let context = self.context();
                    let target = context.eval(&Expr::Variable(variable.clone()), scope)?;
                    let value = context.eval(value, scope)?;
                    self.run.keep(&value)?;
                    let map = match &value {
                        Value::Map(_) | Value::Node(_) | Value::Rel(_) => {
                            context.properties(&value)?
                        }
                        _ => Value::Null,
                    };
                    let Value::Map(entries) = map else {
                        return Err(QueryError::bad_request(
                            "Expected Map for Set properties but didn't find one.",
                        ));
                    };
                    if entries.contains_key(ID_PROPERTY) {
                        return Err(QueryError::bad_request(
                            "The id of a node or a relationship (`~id`) cannot be changed. \
                             Use removeKeyFromMap() to leave it out.",
                        ));
                    }
                    self.change_properties(&target, |properties| {
                        if !keep {
                            properties.clear();
                        }
                        entries
                            .iter()
                            .try_for_each(|(name, value)| store_property(properties, name, value))
                    })?;
                }
                SetItem::Labels { variable, labels } => {
                    self.change_labels(variable, scope, |own| {
                        for label in labels {
                            if !own.contains(label) {
                                own.push(label.clone());
                            }
                        }
                    })?;
                }
            }
        }
        Ok(())
    }

    fn remove(&mut self, items: &[RemoveItem], scope: &Scope<'_>) -> QueryResult<()> {
        for item in items {
            match item {
                RemoveItem::Property { target, name } => {
                    let target = self.context().eval(target, scope)?;
                    self.change_properties(&target, |properties| {
                        properties.remove(name);
                        Ok(())
                    })?;
                }
                RemoveItem::Labels { variable, labels } => {
                    self.change_labels(variable, scope, |own| {
                        own.retain(|label| !labels.contains(label));
                    })?;
                }
            }
        }
        Ok(())
    }

    fn change_properties(
        &mut self,
        target: &Value,
        change: impl FnOnce(&mut Properties) -> QueryResult<()>,
    ) -> QueryResult<()> {
        self.run.tick()?;
        let mut properties = match target {
            Value::Null => return Ok(()),
            Value::Node(key) if !self.target.graph().has_node(*key) => return Ok(()),
            Value::Rel(key) if !self.target.graph().has_rel(*key) => return Ok(()),
            Value::Node(key) => self.context().live_node(*key)?.properties.clone(),
            Value::Rel(key) => self.context().live_rel(*key)?.properties.clone(),
            other => {
                return Err(super::eval::type_error(
                    "A property change",
                    "a Node or a Relationship",
                    other,
                ));
            }
        };
        change(&mut properties)?;
        let graph = self.target.graph_mut()?;
        match target {
            Value::Node(key) => graph.update_node(*key, |node| node.properties = properties),
            Value::Rel(key) => graph.update_rel(*key, |rel| rel.properties = properties),
            _ => {}
        }
        Ok(())
    }

    fn change_labels(
        &mut self,
        variable: &Name,
        scope: &Scope<'_>,
        change: impl FnOnce(&mut Vec<Name>),
    ) -> QueryResult<()> {
        let key = match scope.get(variable) {
            Some(Value::Node(key)) if self.target.graph().has_node(*key) => *key,
            Some(Value::Node(_) | Value::Null) | None => return Ok(()),
            Some(other) => {
                return Err(super::eval::type_error("A label change", "a Node", other));
            }
        };
        let mut labels = self.context().live_node(key)?.labels.clone();
        change(&mut labels);
        if labels.is_empty() {
            return Err(QueryError::bad_request(
                "Invalid operation: attempting to remove the last label of a node. \
                 A node must have at least one label.",
            ));
        }
        self.target
            .graph_mut()?
            .update_node(key, |node| node.labels = labels);
        Ok(())
    }

    fn delete(&mut self, detach: bool, targets: &[Expr]) -> QueryResult<()> {
        let mut nodes = BTreeSet::new();
        let mut rels = BTreeSet::new();
        for row in &self.table.rows {
            let scope = Scope::row(&self.table.columns, row);
            for target in targets {
                self.run.tick()?;
                match self.context().eval(target, &scope)? {
                    Value::Null => {}
                    Value::Node(key) => {
                        nodes.insert(key);
                    }
                    Value::Rel(key) => {
                        rels.insert(key);
                    }
                    Value::Path(path) => {
                        nodes.extend(&path.nodes);
                        rels.extend(&path.rels);
                    }
                    _ => {
                        return Err(QueryError::bad_request(
                            "Expected a [one of: Node, Relationship or Path] and got a Literal",
                        ));
                    }
                }
            }
        }
        let graph = self.target.graph_mut()?;
        if detach {
            for node in &nodes {
                rels.extend(graph.relationships(*node));
            }
        }
        for rel in rels {
            graph.remove_rel(rel);
        }
        for node in &nodes {
            graph.remove_node(*node);
        }
        self.deleted.extend(nodes);
        Ok(())
    }

    /// Fails when a deleted node still has a relationship. Later clauses may
    /// delete the relationship, but none may read the graph before that.
    fn check_deleted(&mut self) -> QueryResult<()> {
        let graph = self.target.graph();
        let is_bound = |node: u64| graph.relationships(node).next().is_some();
        if std::mem::take(&mut self.deleted).into_iter().any(is_bound) {
            return Err(QueryError::bad_request(
                "Cannot delete node, because it still has relationships. To delete this \
                 node, you must first delete its relationships.",
            ));
        }
        Ok(())
    }

    fn project(&mut self, projection: &Projection) -> QueryResult<()> {
        let input = std::mem::take(&mut self.table);
        let context = self.context();
        let star: Vec<(Name, Expr)> = input
            .columns
            .iter()
            .filter(|_| projection.star)
            .map(|column| (column.clone(), Expr::Variable(column.clone())))
            .collect();
        let items: Vec<&(Name, Expr)> = star.iter().chain(&projection.columns).collect();
        let columns: Vec<Name> = items.iter().map(|(name, _)| name.clone()).collect();

        let mut projected = if projection.aggregates.is_empty() {
            let mut projected = Vec::with_capacity(input.rows.len());
            for row in input.rows {
                self.run.tick()?;
                let scope = Scope::row(&input.columns, &row);
                let values = items
                    .iter()
                    .map(|(_, expr)| context.eval(expr, &scope))
                    .collect::<QueryResult<Row>>()?;
                values.iter().try_for_each(|value| self.run.keep(value))?;
                projected.push(Projected {
                    values,
                    source: row,
                    aggregates: Vec::new(),
                });
            }
            projected
        } else {
            aggregate_rows(context, projection, &items, input.columns.len(), &input)?
        };

        if projection.distinct {
            let mut seen = Seen::default();
            for row in std::mem::take(&mut projected) {
                if seen.insert(self.run, &row.values)? {
                    projected.push(row);
                }
            }
        }
        if !projection.order.is_empty() {
            sort_rows(
                context,
                &projection.order,
                &items,
                &columns,
                &input.columns,
                &mut projected,
            )?;
        }
        let skip = row_count(context, "SKIP", projection.skip.as_ref())?.unwrap_or(0);
        let limit = row_count(context, "LIMIT", projection.limit.as_ref())?.unwrap_or(usize::MAX);
        let mut rows = Vec::new();
        for row in projected.into_iter().skip(skip).take(limit) {
            let keep = match &projection.filter {
                Some(filter) => {
                    let source = row.source_scope(&input.columns);
                    let scope = Scope::row(&columns, &row.values).within(&source);
                    context.truth(filter, &scope)? == Some(true)
                }
                None => true,
            };
            if keep {
                rows.push(row.values);
            }
        }
        self.table = Table { columns, rows };
        Ok(())
    }
}

/// A row of a projection with the input row that it comes from. A group has
/// the first of its input rows.
struct Projected {
    values: Row,
    source: Row,
    aggregates: Vec<Value>,
}

impl Projected {
    fn source_scope<'a>(&'a self, columns: &'a [Name]) -> Scope<'a> {
        Scope {
            aggregates: &self.aggregates,
            ..Scope::row(columns, &self.source)
        }
    }
}

struct Group<'p> {
    source: Row,
    accumulators: Vec<Accumulator<'p>>,
}

fn aggregate_rows(
    context: Context<'_>,
    projection: &Projection,
    items: &[&(Name, Expr)],
    width: usize,
    input: &Table,
) -> QueryResult<Vec<Projected>> {
    let keys: Vec<&Expr> = items
        .iter()
        .map(|(_, expr)| expr)
        .filter(|expr| !expr.has_aggregate())
        .collect();
    let new_group = |source: &[Value]| Group {
        source: source.to_vec(),
        accumulators: projection.aggregates.iter().map(Accumulator::new).collect(),
    };
    let mut groups: Vec<Group<'_>> = Vec::new();
    let mut seen = Seen::default();
    for row in &input.rows {
        context.run.tick()?;
        let scope = Scope::row(&input.columns, row);
        let key = keys
            .iter()
            .map(|expr| context.eval(expr, &scope))
            .collect::<QueryResult<Row>>()?;
        let group = seen.position(context.run, &key)?;
        if group == groups.len() {
            groups.push(new_group(row));
        }
        for accumulator in &mut groups[group].accumulators {
            accumulator.add(&context, &scope)?;
        }
    }
    if groups.is_empty() && keys.is_empty() {
        groups.push(new_group(&vec![Value::Null; width]));
    }
    groups
        .into_iter()
        .map(|group| {
            let mut row = Projected {
                values: Row::new(),
                source: group.source,
                aggregates: group
                    .accumulators
                    .into_iter()
                    .map(Accumulator::finish)
                    .collect::<QueryResult<_>>()?,
            };
            let scope = row.source_scope(&input.columns);
            row.values = items
                .iter()
                .map(|(_, expr)| context.eval(expr, &scope))
                .collect::<QueryResult<_>>()?;
            row.values
                .iter()
                .try_for_each(|value| context.run.keep(value))?;
            Ok(row)
        })
        .collect()
}

fn sort_rows(
    context: Context<'_>,
    order: &[SortKey],
    items: &[&(Name, Expr)],
    columns: &[Name],
    source_columns: &[Name],
    rows: &mut Vec<Projected>,
) -> QueryResult<()> {
    // A key that repeats a projected expression means that column, also when
    // an alias hides a variable of the expression.
    let same_column = |key: &Expr| match key {
        Expr::Variable(_) => None,
        _ => items.iter().position(|(_, expr)| expr == key),
    };
    let positions: Vec<Option<usize>> = order
        .iter()
        .map(|key| same_column(&key.expression))
        .collect();
    let mut keyed = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        context.run.tick()?;
        let source = row.source_scope(source_columns);
        let scope = Scope::row(columns, &row.values).within(&source);
        let keys = order
            .iter()
            .zip(&positions)
            .map(|(key, position)| match position {
                Some(position) => Ok(row.values[*position].clone()),
                None => context.eval(&key.expression, &scope),
            })
            .collect::<QueryResult<Row>>()?;
        keys.iter().try_for_each(|key| context.run.keep(key))?;
        keyed.push((keys, row));
    }
    keyed.sort_by(|(a, _), (b, _)| {
        a.iter()
            .zip(b)
            .zip(order)
            .map(|((a, b), key)| {
                let found = a.sort_order(b);
                if key.descending {
                    found.reverse()
                } else {
                    found
                }
            })
            .find(|found| found.is_ne())
            .unwrap_or(Ordering::Equal)
    });
    rows.extend(keyed.into_iter().map(|(_, row)| row));
    Ok(())
}

fn row_count(
    context: Context<'_>,
    clause: &str,
    count: Option<&Expr>,
) -> QueryResult<Option<usize>> {
    let Some(count) = count else {
        return Ok(None);
    };
    match context.eval(count, &Scope::default())? {
        Value::Int(count) if count >= 0 => Ok(Some(usize::try_from(count).unwrap_or(usize::MAX))),
        _ => Err(QueryError::malformed(format!(
            "{clause} takes an integer that is not negative."
        ))),
    }
}

/// Names and values of the elements that a clause created for one row.
#[derive(Default)]
struct Bindings {
    names: Vec<Name>,
    values: Vec<Value>,
}

impl Bindings {
    fn add(&mut self, name: &Name, value: Value) {
        self.names.push(name.clone());
        self.values.push(value);
    }

    fn scope(&self) -> Scope<'_> {
        Scope::row(&self.names, &self.values)
    }
}

fn pattern_names(path: &PathPattern) -> impl Iterator<Item = &Name> {
    let nodes = path.nodes.iter().map(|node| &node.variable);
    let rels = path.rels.iter().map(|rel| &rel.variable);
    nodes
        .chain(rels)
        .chain(&path.variable)
        .filter(|name| !name.starts_with(HIDDEN))
}

fn new_names<'a>(known: &[Name], names: impl Iterator<Item = &'a Name>) -> Vec<Name> {
    let mut added: Vec<Name> = Vec::new();
    for name in names {
        if !known.contains(name) && !added.contains(name) {
            added.push(name.clone());
        }
    }
    added
}

fn extended(row: &[Value], added: &[Name], scope: &Scope<'_>) -> Row {
    let mut extended = Vec::with_capacity(row.len() + added.len());
    extended.extend_from_slice(row);
    extended.extend(
        added
            .iter()
            .map(|name| scope.get(name).cloned().unwrap_or(Value::Null)),
    );
    extended
}

fn with_value(row: &[Value], value: Value) -> Row {
    let mut extended = Vec::with_capacity(row.len() + 1);
    extended.extend_from_slice(row);
    extended.push(value);
    extended
}

/// Sets a property. A null removes it.
fn store_property(properties: &mut Properties, name: &Name, value: &Value) -> QueryResult<()> {
    if *value == Value::Null {
        properties.remove(name);
        return Ok(());
    }
    let property = value
        .as_property()
        .ok_or_else(|| QueryError::bad_request("Property value must be a simple literal"))?;
    properties.insert(name.clone(), property);
    Ok(())
}
