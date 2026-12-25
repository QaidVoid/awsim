//! The query as the evaluator sees it. Only [`super::parse`] knows the parser.

use std::sync::Arc;

use super::functions::Function;
use super::value::Value;

pub type Name = Arc<str>;

/// A checked query.
#[derive(Debug)]
pub struct Query {
    /// The parts of a `UNION`, or the only part.
    pub branches: Vec<Vec<Clause>>,
    /// Whether `UNION` drops equal rows.
    pub distinct_union: bool,
    /// Names of the parameters that the query uses.
    pub parameters: Vec<Name>,
    pub effects: Effects,
}

/// What a query does to the graph beside reading it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Effects {
    /// It has `CREATE`, `MERGE` or `SET`.
    pub writes: bool,
    /// It has `DELETE`, `REMOVE` or `SET`.
    pub deletes: bool,
}

impl Effects {
    /// Whether the query changes the graph.
    pub fn any(self) -> bool {
        self.writes || self.deletes
    }
}

#[derive(Debug)]
pub enum Clause {
    Match {
        optional: bool,
        paths: Vec<PathPattern>,
        /// The conditions that `AND` connects in `WHERE`.
        filter: Vec<Expr>,
    },
    Unwind {
        list: Expr,
        variable: Name,
    },
    Create(Vec<PathPattern>),
    Merge {
        path: PathPattern,
        on_create: Vec<SetItem>,
        on_match: Vec<SetItem>,
    },
    Set(Vec<SetItem>),
    Remove(Vec<RemoveItem>),
    Delete {
        detach: bool,
        targets: Vec<Expr>,
    },
    Project(Projection),
}

/// `WITH` or `RETURN`.
#[derive(Debug)]
pub struct Projection {
    pub distinct: bool,
    /// `*`: all variables in scope come before `columns`.
    pub star: bool,
    pub columns: Vec<(Name, Expr)>,
    /// The aggregate calls that [`Expr::Aggregate`] points to.
    pub aggregates: Vec<Aggregate>,
    pub order: Vec<SortKey>,
    pub skip: Option<Expr>,
    pub limit: Option<Expr>,
    pub filter: Option<Expr>,
    pub is_return: bool,
}

#[derive(Debug, PartialEq)]
pub struct Aggregate {
    pub kind: AggregateKind,
    pub distinct: bool,
    /// Nothing for `count(*)`.
    pub argument: Option<Expr>,
    pub percentile: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateKind {
    Count,
    Collect,
    Sum,
    Avg,
    Min,
    Max,
    StDev,
    StDevP,
    PercentileCont,
    PercentileDisc,
}

#[derive(Debug)]
pub struct SortKey {
    pub expression: Expr,
    pub descending: bool,
}

#[derive(Debug)]
pub enum SetItem {
    /// `n.name = value`
    Property {
        target: Expr,
        name: Name,
        value: Expr,
    },
    /// `n = map`, or `n += map` when `keep` is set.
    Properties {
        variable: Name,
        value: Expr,
        keep: bool,
    },
    Labels {
        variable: Name,
        labels: Vec<Name>,
    },
}

#[derive(Debug)]
pub enum RemoveItem {
    Property { target: Expr, name: Name },
    Labels { variable: Name, labels: Vec<Name> },
}

/// `nodes[i]` and `nodes[i + 1]` are the ends of `rels[i]`.
#[derive(Debug, PartialEq)]
pub struct PathPattern {
    pub variable: Option<Name>,
    pub nodes: Vec<NodePattern>,
    pub rels: Vec<RelPattern>,
}

#[derive(Debug, PartialEq)]
pub struct NodePattern {
    pub variable: Name,
    pub labels: Vec<Name>,
    pub properties: Vec<(Name, Expr)>,
}

#[derive(Debug, PartialEq)]
pub struct RelPattern {
    pub variable: Name,
    pub direction: Direction,
    pub types: Vec<Name>,
    /// Shortest and longest length of a variable length relationship.
    pub range: Option<(usize, usize)>,
    pub properties: Vec<(Name, Expr)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
    Either,
}

/// Names of pattern elements without a variable start with this character,
/// which no query can write, so they never reach a result.
pub const HIDDEN: char = '\0';

#[derive(Debug, PartialEq)]
pub enum Expr {
    Constant(Value),
    Variable(Name),
    Parameter(Name),
    Property(Box<Expr>, Name),
    HasLabels(Box<Expr>, Vec<Name>),
    List(Vec<Expr>),
    Map(Vec<(Name, Expr)>),
    Not(Box<Expr>),
    Negate(Box<Expr>),
    Arithmetic(Arithmetic, Box<Expr>, Box<Expr>),
    Logic(Logic, Box<Expr>, Box<Expr>),
    /// `a < b <= c` compares each neighbour pair.
    Compare(Box<Expr>, Vec<(Comparison, Expr)>),
    In(Box<Expr>, Box<Expr>),
    IsNull(Box<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
    Call(&'static Function, Vec<Expr>),
    /// The result of an aggregate of the projection.
    Aggregate(usize),
    Case {
        operand: Option<Box<Expr>>,
        arms: Vec<(Expr, Expr)>,
        default: Option<Box<Expr>>,
    },
    ListComprehension {
        variable: Name,
        list: Box<Expr>,
        filter: Option<Box<Expr>>,
        map: Option<Box<Expr>>,
    },
    Quantifier {
        kind: Quantifier,
        variable: Name,
        list: Box<Expr>,
        filter: Box<Expr>,
    },
    Reduce {
        accumulator: Name,
        initial: Box<Expr>,
        variable: Name,
        list: Box<Expr>,
        step: Box<Expr>,
    },
    /// Whether the pattern matches at least once.
    PatternExists(Box<PathPattern>),
    PatternComprehension {
        path: Box<PathPattern>,
        filter: Vec<Expr>,
        map: Box<Expr>,
    },
    MapProjection {
        base: Name,
        items: Vec<MapProjectionItem>,
    },
}

#[derive(Debug, PartialEq)]
pub enum MapProjectionItem {
    AllProperties,
    Entry(Name, Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Logic {
    And,
    Or,
    Xor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    StartsWith,
    EndsWith,
    Contains,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantifier {
    All,
    Any,
    None,
    Single,
}

impl Expr {
    /// Calls `visit` with every variable that the expression reads from the
    /// scope around it. The variables of a pattern are included.
    pub fn free_variables<'a>(&'a self, visit: &mut dyn FnMut(&'a Name)) {
        match self {
            Expr::Variable(name) => visit(name),
            Expr::MapProjection { base, .. } => visit(base),
            Expr::PatternExists(path) | Expr::PatternComprehension { path, .. } => {
                path.nodes.iter().for_each(|node| visit(&node.variable));
                path.rels.iter().for_each(|rel| visit(&rel.variable));
            }
            _ => {}
        }
        self.for_each_child(&mut |child, bound| {
            child.free_variables(&mut |name| {
                if !bound.contains(&name) {
                    visit(name);
                }
            });
        });
    }

    /// Whether an aggregate function is part of the expression.
    pub fn has_aggregate(&self) -> bool {
        let mut found = matches!(self, Expr::Aggregate(_));
        self.for_each_child(&mut |child, _| found = found || child.has_aggregate());
        found
    }

    /// Whether the test holds for each direct part of the expression.
    pub fn all_children(&self, test: &mut dyn FnMut(&Expr) -> bool) -> bool {
        let mut result = true;
        self.for_each_child(&mut |child, _| result = result && test(child));
        result
    }

    /// Calls `visit` with each direct part of the expression and with the
    /// variables that exist only inside of that part.
    fn for_each_child<'a>(&'a self, visit: &mut dyn FnMut(&'a Expr, &[&'a Name])) {
        match self {
            Expr::Constant(_) | Expr::Parameter(_) | Expr::Aggregate(_) | Expr::Variable(_) => {}
            Expr::Property(base, _)
            | Expr::HasLabels(base, _)
            | Expr::Not(base)
            | Expr::Negate(base)
            | Expr::IsNull(base) => visit(base, &[]),
            Expr::List(items) | Expr::Call(_, items) => {
                items.iter().for_each(|item| visit(item, &[]));
            }
            Expr::Map(entries) => entries.iter().for_each(|(_, value)| visit(value, &[])),
            Expr::Arithmetic(_, a, b)
            | Expr::Logic(_, a, b)
            | Expr::In(a, b)
            | Expr::Index(a, b) => {
                visit(a, &[]);
                visit(b, &[]);
            }
            Expr::Compare(first, rest) => {
                visit(first, &[]);
                rest.iter().for_each(|(_, value)| visit(value, &[]));
            }
            Expr::Slice(list, from, to) => {
                visit(list, &[]);
                for bound in [from, to].into_iter().flatten() {
                    visit(bound, &[]);
                }
            }
            Expr::Case {
                operand,
                arms,
                default,
            } => {
                for part in [operand, default].into_iter().flatten() {
                    visit(part, &[]);
                }
                for (when, then) in arms {
                    visit(when, &[]);
                    visit(then, &[]);
                }
            }
            Expr::ListComprehension {
                variable,
                list,
                filter,
                map,
            } => {
                visit(list, &[]);
                for part in [filter, map].into_iter().flatten() {
                    visit(part, &[variable]);
                }
            }
            Expr::Quantifier {
                variable,
                list,
                filter,
                ..
            } => {
                visit(list, &[]);
                visit(filter, &[variable]);
            }
            Expr::Reduce {
                accumulator,
                initial,
                variable,
                list,
                step,
            } => {
                visit(initial, &[]);
                visit(list, &[]);
                visit(step, &[accumulator, variable]);
            }
            Expr::PatternExists(path) => path.values().for_each(|value| visit(value, &[])),
            Expr::PatternComprehension { path, filter, map } => {
                path.values().for_each(|value| visit(value, &[]));
                filter.iter().for_each(|part| visit(part, &[]));
                visit(map, &[]);
            }
            Expr::MapProjection { items, .. } => {
                for item in items {
                    if let MapProjectionItem::Entry(_, value) = item {
                        visit(value, &[]);
                    }
                }
            }
        }
    }
}

impl PathPattern {
    /// The values of the property maps of the pattern.
    fn values(&self) -> impl Iterator<Item = &Expr> {
        let nodes = self.nodes.iter().flat_map(|node| &node.properties);
        let rels = self.rels.iter().flat_map(|rel| &rel.properties);
        nodes.chain(rels).map(|(_, value)| value)
    }
}
