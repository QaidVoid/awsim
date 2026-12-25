use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Instant;

use super::ast::{
    Arithmetic, Comparison, Expr, Logic, MapProjectionItem, Name, PathPattern, Quantifier,
};
use super::matcher::Matcher;
use super::value::Value;
use crate::errors::{QueryError, QueryResult};
use crate::graph::{Graph, Node, Rel};

/// The reserved property name that reads the id of an entity.
pub const ID_PROPERTY: &str = "~id";

/// Longest list or string that one value may have.
const MAX_VALUE_LENGTH: usize = 10_000_000;

/// Deepest nesting of lists and maps in one value. Most steps go one level
/// deeper on the stack for each.
const MAX_VALUE_DEPTH: usize = 500;

/// Most parts that the lists, maps and strings of a query may have together.
const MAX_HELD_PARTS: usize = 40_000_000;

/// Bytes that count as one part.
const PART_LENGTH: usize = size_of::<Value>();

/// Settings of one run of a query.
pub struct Run {
    pub parameters: BTreeMap<Name, Value>,
    /// The one instant that `datetime()` and `timestamp()` answer.
    pub now_millis: i64,
    pub deadline: Instant,
    ticks: Cell<u32>,
    held_parts: Cell<usize>,
}

impl Run {
    pub fn new(parameters: BTreeMap<Name, Value>, now_millis: i64, deadline: Instant) -> Self {
        Self {
            parameters,
            now_millis,
            deadline,
            ticks: Cell::new(0),
            held_parts: Cell::new(0),
        }
    }

    /// Counts a value that stays until the end of the query. What it shares
    /// with another value is free.
    pub fn keep(&self, value: &Value) -> QueryResult<()> {
        self.keep_parts(own_parts(value))
    }

    /// [`Run::keep`] for the bytes that stand for a row or a value in a set.
    pub fn keep_key(&self, key: &[u8]) -> QueryResult<()> {
        self.keep_parts(key.len() / PART_LENGTH)
    }

    /// [`Run::keep`] for a known number of parts.
    pub fn keep_parts(&self, parts: usize) -> QueryResult<()> {
        self.held_parts
            .set(self.held_parts.get().saturating_add(parts));
        if self.held_parts.get() > MAX_HELD_PARTS {
            return Err(QueryError::out_of_memory());
        }
        Ok(())
    }

    /// Counts a unit of work and fails when the time is over.
    pub fn tick(&self) -> QueryResult<()> {
        let ticks = self.ticks.get().wrapping_add(1);
        self.ticks.set(ticks);
        if ticks.is_multiple_of(1024) && Instant::now() >= self.deadline {
            return Err(QueryError::deadline());
        }
        Ok(())
    }
}

/// The variables that an expression can read.
#[derive(Clone, Copy, Default)]
pub struct Scope<'a> {
    pub names: &'a [Name],
    pub values: &'a [Value],
    pub aggregates: &'a [Value],
    pub parent: Option<&'a Scope<'a>>,
}

impl<'a> Scope<'a> {
    /// A scope with one row of values.
    pub fn row(names: &'a [Name], values: &'a [Value]) -> Self {
        Self {
            names,
            values,
            ..Self::default()
        }
    }

    /// The same scope inside of another one.
    pub fn within(self, parent: &'a Scope<'a>) -> Self {
        Self {
            parent: Some(parent),
            ..self
        }
    }

    /// The value of a variable.
    pub fn get(&self, name: &str) -> Option<&'a Value> {
        let own = self.names.iter().position(|known| **known == *name);
        match own {
            Some(index) => self.values.get(index),
            None => self.parent.and_then(|parent| parent.get(name)),
        }
    }

    fn aggregate(&self, index: usize) -> Option<&'a Value> {
        self.aggregates
            .get(index)
            .or_else(|| self.parent.and_then(|parent| parent.aggregate(index)))
    }
}

/// The values that a running expression has collected. They count as held
/// until the expression ends.
struct Collected<'r> {
    run: &'r Run,
    values: Vec<Value>,
    parts: usize,
}

impl<'r> Collected<'r> {
    fn new(run: &'r Run) -> Self {
        Self {
            run,
            values: Vec::new(),
            parts: 0,
        }
    }

    fn push(&mut self, value: Value) -> QueryResult<()> {
        let parts = own_parts(&value);
        self.parts += parts;
        self.run.keep_parts(parts)?;
        self.values.push(value);
        Ok(())
    }

    fn finish(mut self) -> Vec<Value> {
        std::mem::take(&mut self.values)
    }
}

impl Drop for Collected<'_> {
    fn drop(&mut self) {
        let held = self.run.held_parts.get();
        self.run.held_parts.set(held.saturating_sub(self.parts));
    }
}

/// What an expression needs beside its variables.
#[derive(Clone, Copy)]
pub struct Context<'g> {
    pub graph: &'g Graph,
    pub run: &'g Run,
}

impl<'g> Context<'g> {
    /// Computes the value of an expression.
    pub fn eval(&self, expr: &Expr, scope: &Scope<'_>) -> QueryResult<Value> {
        match expr {
            Expr::Constant(value) => Ok(value.clone()),
            Expr::Variable(name) => variable(name, scope),
            Expr::Parameter(name) => self
                .run
                .parameters
                .get(name)
                .cloned()
                .ok_or_else(|| QueryError::malformed(format!("Expected parameter(s): {name}"))),
            Expr::Property(base, name) => self.property(&self.eval(base, scope)?, name),
            Expr::HasLabels(base, labels) => match self.eval(base, scope)? {
                Value::Null => Ok(Value::Null),
                Value::Node(key) => {
                    let node = self.live_node(key)?;
                    Ok(Value::Bool(
                        labels.iter().all(|label| node.labels.contains(label)),
                    ))
                }
                Value::Rel(key) => {
                    let kind = &self.live_rel(key)?.kind;
                    Ok(Value::Bool(labels.iter().all(|label| label == kind)))
                }
                other => Err(type_error(
                    "A label test",
                    "a Node or a Relationship",
                    &other,
                )),
            },
            Expr::List(items) => sized(Value::list(self.eval_all(items, scope)?)),
            Expr::Map(entries) => {
                let values = self.eval_all(entries.iter().map(|(_, value)| value), scope)?;
                let names = entries.iter().map(|(name, _)| name.clone());
                sized(Value::Map(Arc::new(names.zip(values).collect())))
            }
            Expr::Not(operand) => Ok(Value::ternary(
                self.truth(operand, scope)?.map(|value| !value),
            )),
            Expr::Negate(operand) => match self.eval(operand, scope)? {
                Value::Null => Ok(Value::Null),
                Value::Int(value) => value.checked_neg().map(Value::Int).ok_or_else(overflow),
                Value::Float(value) => Ok(Value::Float(-value)),
                other => Err(type_error("-", "a number", &other)),
            },
            Expr::Arithmetic(operator, a, b) => {
                arithmetic(*operator, &self.eval(a, scope)?, &self.eval(b, scope)?)
            }
            Expr::Logic(operator, a, b) => self.logic(*operator, a, b, scope),
            Expr::Compare(first, rest) => self.comparison_chain(first, rest, scope),
            Expr::In(item, list) => {
                let item = self.eval(item, scope)?;
                match self.eval(list, scope)? {
                    Value::Null => Ok(Value::Null),
                    Value::List(items) => Ok(Value::ternary(contains(&items, &item))),
                    other => Err(type_error("IN", "a List", &other)),
                }
            }
            Expr::IsNull(operand) => Ok(Value::Bool(self.eval(operand, scope)? == Value::Null)),
            Expr::Index(list, index) => match (self.eval(list, scope)?, self.eval(index, scope)?) {
                (Value::Null, _) => Ok(Value::Null),
                (Value::List(_), Value::Null) => Ok(Value::Null),
                (Value::List(items), Value::Int(index)) => {
                    Ok(at(&items, index).cloned().unwrap_or(Value::Null))
                }
                (Value::List(_), other) => Err(type_error("A list index", "an Integer", &other)),
                (Value::Node(_) | Value::Rel(_) | Value::Map(_), _) => Err(QueryError::malformed(
                    "The [] expression with a computed property key is not supported.",
                )),
                (other, _) => Err(type_error("[]", "a List", &other)),
            },
            Expr::Slice(list, from, to) => {
                let list = self.eval(list, scope)?;
                let from = self.eval_optional(from.as_deref(), scope, Value::Int(0))?;
                let to = self.eval_optional(to.as_deref(), scope, Value::Int(i64::MAX))?;
                slice(&list, &from, &to)
            }
            Expr::Call(function, arguments) => {
                function.call(self, &self.eval_all(arguments, scope)?)
            }
            Expr::Aggregate(index) => scope
                .aggregate(*index)
                .cloned()
                .ok_or_else(|| QueryError::malformed("An aggregate function is not allowed here.")),
            Expr::Case {
                operand,
                arms,
                default,
            } => {
                let operand = operand
                    .as_deref()
                    .map(|operand| self.eval(operand, scope))
                    .transpose()?;
                for (when, then) in arms {
                    let chosen = match &operand {
                        Some(operand) => operand.equals(&self.eval(when, scope)?),
                        None => self.truth(when, scope)?,
                    };
                    if chosen == Some(true) {
                        return self.eval(then, scope);
                    }
                }
                self.eval_optional(default.as_deref(), scope, Value::Null)
            }
            Expr::ListComprehension {
                variable,
                list,
                filter,
                map,
            } => {
                let Some(items) = self.items("A list comprehension", list, scope)? else {
                    return Ok(Value::Null);
                };
                let names = std::slice::from_ref(variable);
                let mut result = Collected::new(self.run);
                for item in items.iter() {
                    self.run.tick()?;
                    let scope = Scope::row(names, std::slice::from_ref(item)).within(scope);
                    if let Some(filter) = filter
                        && self.truth(filter, &scope)? != Some(true)
                    {
                        continue;
                    }
                    result.push(match map {
                        Some(map) => self.eval(map, &scope)?,
                        None => item.clone(),
                    })?;
                }
                sized(Value::list(result.finish()))
            }
            Expr::Quantifier {
                kind,
                variable,
                list,
                filter,
            } => {
                let Some(items) = self.items("A list predicate", list, scope)? else {
                    return Ok(Value::Null);
                };
                let names = std::slice::from_ref(variable);
                let (mut yes, mut no, mut unknown) = (0_usize, 0_usize, 0_usize);
                for item in items.iter() {
                    self.run.tick()?;
                    let scope = Scope::row(names, std::slice::from_ref(item)).within(scope);
                    match self.truth(filter, &scope)? {
                        Some(true) => yes += 1,
                        Some(false) => no += 1,
                        None => unknown += 1,
                    }
                }
                let known = |value: bool| if unknown > 0 { None } else { Some(value) };
                Ok(Value::ternary(match kind {
                    Quantifier::All if no > 0 => Some(false),
                    Quantifier::Any if yes > 0 => Some(true),
                    Quantifier::None if yes > 0 => Some(false),
                    Quantifier::Single if yes > 1 => Some(false),
                    Quantifier::All | Quantifier::None => known(true),
                    Quantifier::Any => known(false),
                    Quantifier::Single => known(yes == 1),
                }))
            }
            Expr::Reduce {
                accumulator,
                initial,
                variable,
                list,
                step,
            } => {
                let names = [accumulator.clone(), variable.clone()];
                let mut result = self.eval(initial, scope)?;
                let Some(items) = self.items("reduce()", list, scope)? else {
                    return Ok(Value::Null);
                };
                for item in items.iter() {
                    self.run.tick()?;
                    let values = [result, item.clone()];
                    result = self.eval(step, &Scope::row(&names, &values).within(scope))?;
                }
                Ok(result)
            }
            Expr::PatternExists(path) => {
                let mut found = false;
                self.for_each_match(path, &[], scope, &mut |_| {
                    found = true;
                    Ok(ControlFlow::Break(()))
                })?;
                Ok(Value::Bool(found))
            }
            Expr::PatternComprehension { path, filter, map } => {
                let mut result = Collected::new(self.run);
                self.for_each_match(path, filter, scope, &mut |scope| {
                    result.push(self.eval(map, scope)?)?;
                    Ok(ControlFlow::Continue(()))
                })?;
                sized(Value::list(result.finish()))
            }
            Expr::MapProjection { base, items } => {
                let base = variable(base, scope)?;
                if base == Value::Null {
                    return Ok(Value::Null);
                }
                let mut result = BTreeMap::new();
                for item in items {
                    match item {
                        MapProjectionItem::AllProperties => {
                            if let Value::Map(all) = self.properties(&base)? {
                                result.extend(all.iter().map(|(k, v)| (k.clone(), v.clone())));
                            }
                        }
                        MapProjectionItem::Entry(name, value) => {
                            result.insert(name.clone(), self.eval(value, scope)?);
                        }
                    }
                }
                sized(Value::Map(Arc::new(result)))
            }
        }
    }

    /// Computes a condition: `None` is unknown.
    pub fn truth(&self, expr: &Expr, scope: &Scope<'_>) -> QueryResult<Option<bool>> {
        match self.eval(expr, scope)? {
            Value::Null => Ok(None),
            Value::Bool(value) => Ok(Some(value)),
            other => Err(type_error("A condition", "a Boolean", &other)),
        }
    }

    /// Reads a property of an entity or an entry of a map.
    pub fn property(&self, base: &Value, name: &str) -> QueryResult<Value> {
        match base {
            Value::Null => Ok(Value::Null),
            Value::Map(entries) => Ok(entries.get(name).cloned().unwrap_or(Value::Null)),
            Value::Node(key) => {
                let node = self.live_node(*key)?;
                Ok(entity_property(&node.id, &node.properties, name))
            }
            Value::Rel(key) => {
                let rel = self.live_rel(*key)?;
                Ok(entity_property(&rel.id, &rel.properties, name))
            }
            other => Err(type_error(
                "A property access",
                "a Node, a Relationship or a Map",
                other,
            )),
        }
    }

    /// All properties of an entity, or the map itself.
    pub fn properties(&self, base: &Value) -> QueryResult<Value> {
        let properties = match base {
            Value::Node(key) => &self.live_node(*key)?.properties,
            Value::Rel(key) => &self.live_rel(*key)?.properties,
            Value::Map(_) => return Ok(base.clone()),
            other => {
                return Err(type_error(
                    "properties()",
                    "a Node, a Relationship or a Map",
                    other,
                ));
            }
        };
        Ok(Value::Map(Arc::new(
            properties
                .iter()
                .map(|(name, value)| (name.clone(), value.into()))
                .collect(),
        )))
    }

    /// The node, unless the query has deleted it.
    pub fn live_node(&self, key: u64) -> QueryResult<&'g Node> {
        self.graph
            .node(key)
            .filter(|_| self.graph.has_node(key))
            .ok_or_else(|| deleted("node"))
    }

    /// The relationship, unless the query has deleted it.
    pub fn live_rel(&self, key: u64) -> QueryResult<&'g Rel> {
        self.graph
            .rel(key)
            .filter(|_| self.graph.has_rel(key))
            .ok_or_else(|| deleted("relationship"))
    }

    fn for_each_match(
        &self,
        path: &PathPattern,
        filter: &[Expr],
        scope: &Scope<'_>,
        emit: &mut dyn FnMut(&Scope<'_>) -> QueryResult<ControlFlow<()>>,
    ) -> QueryResult<()> {
        Matcher::new(std::slice::from_ref(path), filter).run(*self, scope, emit)
    }

    fn eval_all<'e>(
        &self,
        items: impl IntoIterator<Item = &'e Expr>,
        scope: &Scope<'_>,
    ) -> QueryResult<Vec<Value>> {
        let mut values = Collected::new(self.run);
        for item in items {
            values.push(self.eval(item, scope)?)?;
        }
        Ok(values.finish())
    }

    fn eval_optional(
        &self,
        expr: Option<&Expr>,
        scope: &Scope<'_>,
        default: Value,
    ) -> QueryResult<Value> {
        expr.map_or(Ok(default), |expr| self.eval(expr, scope))
    }

    fn items(
        &self,
        what: &str,
        list: &Expr,
        scope: &Scope<'_>,
    ) -> QueryResult<Option<Arc<Vec<Value>>>> {
        match self.eval(list, scope)? {
            Value::Null => Ok(None),
            Value::List(items) => Ok(Some(items)),
            other => Err(type_error(what, "a List", &other)),
        }
    }

    fn logic(&self, operator: Logic, a: &Expr, b: &Expr, scope: &Scope<'_>) -> QueryResult<Value> {
        let a = self.truth(a, scope)?;
        match (operator, a) {
            (Logic::And, Some(false)) => return Ok(Value::Bool(false)),
            (Logic::Or, Some(true)) => return Ok(Value::Bool(true)),
            _ => {}
        }
        let b = self.truth(b, scope)?;
        Ok(Value::ternary(match operator {
            Logic::And if b == Some(false) => b,
            Logic::Or if b == Some(true) => b,
            Logic::And => a.zip(b).map(|(a, b)| a && b),
            Logic::Or => a.zip(b).map(|(a, b)| a || b),
            Logic::Xor => a.zip(b).map(|(a, b)| a != b),
        }))
    }

    fn comparison_chain(
        &self,
        first: &Expr,
        rest: &[(Comparison, Expr)],
        scope: &Scope<'_>,
    ) -> QueryResult<Value> {
        let mut left = self.eval(first, scope)?;
        let mut result = Some(true);
        for (operator, right) in rest {
            let right = self.eval(right, scope)?;
            match compare(*operator, &left, &right)? {
                Some(false) => return Ok(Value::Bool(false)),
                None => result = None,
                Some(true) => {}
            }
            left = right;
        }
        Ok(Value::ternary(result))
    }
}

/// The error for a value of a wrong type.
pub fn type_error(what: &str, expected: &str, found: &Value) -> QueryError {
    QueryError::bad_request(format!(
        "Type mismatch: {what} expected {expected} but was {}",
        found.type_name()
    ))
}

/// The error for an integer result that does not fit in 64 bits.
pub fn overflow() -> QueryError {
    QueryError::numeric("long overflow")
}

/// Fails for a list or a string that is too large to keep.
pub fn check_length(length: usize) -> QueryResult<()> {
    if length > MAX_VALUE_LENGTH {
        return Err(QueryError::out_of_memory());
    }
    Ok(())
}

/// Fails for a list or a map with too many parts or levels. A query can double
/// a list in each clause without more memory, because equal parts are shared.
pub fn sized(value: Value) -> QueryResult<Value> {
    check_size(&value, 0, &mut 0)?;
    Ok(value)
}

fn check_size(value: &Value, depth: usize, parts: &mut usize) -> QueryResult<()> {
    *parts += 1;
    check_length(*parts)?;
    if depth > MAX_VALUE_DEPTH {
        return Err(QueryError::out_of_memory());
    }
    let mut check = |item| check_size(item, depth + 1, parts);
    match value {
        Value::List(items) => items.iter().try_for_each(check),
        Value::Map(entries) => entries.values().try_for_each(&mut check),
        _ => Ok(()),
    }
}

/// The parts that no other value shares.
fn own_parts(value: &Value) -> usize {
    match value {
        Value::Str(text) if Arc::strong_count(text) == 1 => text.len() / PART_LENGTH,
        Value::List(items) if Arc::strong_count(items) == 1 => {
            items.len() + items.iter().map(own_parts).sum::<usize>()
        }
        Value::Map(entries) if Arc::strong_count(entries) == 1 => {
            entries.len() + entries.values().map(own_parts).sum::<usize>()
        }
        _ => 0,
    }
}

/// Whether the list has the item, with openCypher's null rules.
pub fn contains(items: &[Value], item: &Value) -> Option<bool> {
    let mut result = Some(false);
    for candidate in items {
        match candidate.equals(item) {
            Some(true) => return Some(true),
            None => result = None,
            Some(false) => {}
        }
    }
    result
}

/// Applies an arithmetic operator.
pub fn arithmetic(operator: Arithmetic, a: &Value, b: &Value) -> QueryResult<Value> {
    use Arithmetic::{Add, Divide, Modulo, Multiply, Subtract};
    match (operator, a, b) {
        (_, Value::Null, _) | (_, _, Value::Null) => Ok(Value::Null),
        (_, Value::Int(a), Value::Int(b)) => {
            if *b == 0 && matches!(operator, Divide | Modulo) {
                return Err(QueryError::bad_request("/ by zero"));
            }
            match operator {
                Add => a.checked_add(*b),
                Subtract => a.checked_sub(*b),
                Multiply => a.checked_mul(*b),
                Divide => a.checked_div(*b),
                Modulo => Some(a.wrapping_rem(*b)),
            }
            .map(Value::Int)
            .ok_or_else(overflow)
        }
        (_, Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
            let (a, b) = (as_float(a), as_float(b));
            Ok(Value::Float(match operator {
                Add => a + b,
                Subtract => a - b,
                Multiply => a * b,
                Divide => a / b,
                Modulo => a % b,
            }))
        }
        (Add, Value::List(a), Value::List(b)) => {
            check_length(a.len() + b.len())?;
            sized(Value::list(a.iter().chain(b.iter()).cloned().collect()))
        }
        (Add, Value::List(items), item) => {
            check_length(items.len() + 1)?;
            sized(Value::list(items.iter().chain([item]).cloned().collect()))
        }
        (Add, item, Value::List(items)) => {
            check_length(items.len() + 1)?;
            sized(Value::list(
                [item].into_iter().chain(items.iter()).cloned().collect(),
            ))
        }
        (Add, Value::Str(_), Value::Str(_) | Value::Int(_) | Value::Float(_))
        | (Add, Value::Int(_) | Value::Float(_), Value::Str(_)) => {
            let text = to_text(a)? + &to_text(b)?;
            check_length(text.len())?;
            Ok(Value::string(text))
        }
        _ => Err(QueryError::bad_request(format!(
            "Type mismatch: {} is not possible between {} and {}",
            match operator {
                Add => "+",
                Subtract => "-",
                Multiply => "*",
                Divide => "/",
                Modulo => "%",
            },
            a.type_name(),
            b.type_name()
        ))),
    }
}

/// The text of a simple literal, as `toString()` writes it.
pub fn to_text(value: &Value) -> QueryResult<String> {
    match value {
        Value::Str(text) => Ok(text.to_string()),
        Value::Int(value) => Ok(value.to_string()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Float(value) => Ok(float_text(*value)),
        Value::DateTime(value) => Ok(super::datetime::format(*value)),
        other => Err(type_error("toString()", "a simple literal", other)),
    }
}

/// The number as a float. Other values are NaN.
pub fn as_float(value: &Value) -> f64 {
    match value {
        Value::Int(value) => *value as f64,
        Value::Float(value) => *value,
        _ => f64::NAN,
    }
}

/// Writes a float as Java does, which is the engine behind Neptune.
fn float_text(value: f64) -> String {
    let size = value.abs();
    if value.is_nan() {
        "NaN".into()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else if size == 0.0 || (1e-3..1e7).contains(&size) {
        format!("{value:?}")
    } else {
        let text = format!("{value:e}");
        match text.split_once('e') {
            Some((digits, exponent)) if !digits.contains('.') => format!("{digits}.0E{exponent}"),
            _ => text.replace('e', "E"),
        }
    }
}

fn variable(name: &str, scope: &Scope<'_>) -> QueryResult<Value> {
    scope
        .get(name)
        .cloned()
        .ok_or_else(|| QueryError::malformed(format!("Variable `{name}` not defined")))
}

fn entity_property(id: &Arc<str>, properties: &crate::graph::Properties, name: &str) -> Value {
    if name == ID_PROPERTY {
        return Value::Str(id.clone());
    }
    properties.get(name).map_or(Value::Null, Value::from)
}

fn deleted(kind: &str) -> QueryError {
    QueryError::bad_request(format!("The {kind} has been deleted in this query."))
}

fn compare(operator: Comparison, a: &Value, b: &Value) -> QueryResult<Option<bool>> {
    use Comparison::{
        Contains, EndsWith, Equal, Greater, GreaterOrEqual, Less, LessOrEqual, NotEqual, StartsWith,
    };
    match operator {
        Equal => Ok(a.equals(b)),
        NotEqual => Ok(a.equals(b).map(|equal| !equal)),
        StartsWith | EndsWith | Contains => Ok(match (a, b) {
            (Value::Str(a), Value::Str(b)) => Some(match operator {
                StartsWith => a.starts_with(&**b),
                EndsWith => a.ends_with(&**b),
                _ => a.contains(&**b),
            }),
            _ => None,
        }),
        Less | LessOrEqual | Greater | GreaterOrEqual => {
            if let Some(refused) = [a, b]
                .into_iter()
                .find(|value| matches!(value, Value::List(_) | Value::Map(_) | Value::Path(_)))
            {
                return Err(QueryError::unsupported(format!(
                    "The operators <, <=, > and >= are not supported for a {}.",
                    refused.type_name()
                )));
            }
            let numbers = |value: &Value| matches!(value, Value::Int(_) | Value::Float(_));
            Ok(match a.compare(b) {
                Some(order) => Some(match operator {
                    Less => order == Ordering::Less,
                    LessOrEqual => order != Ordering::Greater,
                    Greater => order == Ordering::Greater,
                    _ => order != Ordering::Less,
                }),
                None if numbers(a) && numbers(b) => Some(false),
                None => None,
            })
        }
    }
}

fn at(items: &[Value], index: i64) -> Option<&Value> {
    let index = if index < 0 {
        index.checked_add(i64::try_from(items.len()).ok()?)?
    } else {
        index
    };
    items.get(usize::try_from(index).ok()?)
}

fn slice(list: &Value, from: &Value, to: &Value) -> QueryResult<Value> {
    let items = match list {
        Value::Null => return Ok(Value::Null),
        Value::List(items) => items,
        other => return Err(type_error("A list slice", "a List", other)),
    };
    let position = |bound: &Value| match bound {
        Value::Null => Ok(None),
        Value::Int(index) => {
            let length = i64::try_from(items.len()).unwrap_or(i64::MAX);
            let index = if *index < 0 {
                index.saturating_add(length)
            } else {
                *index
            };
            Ok(usize::try_from(index.clamp(0, length)).ok())
        }
        other => Err(type_error("A list slice", "an Integer", other)),
    };
    let (Some(from), Some(to)) = (position(from)?, position(to)?) else {
        return Ok(Value::Null);
    };
    Ok(Value::list(
        items
            .get(from..to)
            .map(<[Value]>::to_vec)
            .unwrap_or_default(),
    ))
}
