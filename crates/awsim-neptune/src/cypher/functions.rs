use std::collections::BTreeMap;
use std::sync::Arc;

use rand::Rng;

use super::ast::Name;
use super::datetime;
use super::eval::{Context, as_float, check_length, overflow, to_text, type_error};
use super::value::Value;
use crate::errors::{QueryError, QueryResult};

type Run = fn(&Context<'_>, &[Value]) -> QueryResult<Value>;

/// A scalar function of Neptune's openCypher.
pub struct Function {
    pub name: &'static str,
    pub min_arguments: usize,
    /// `None` when any number is allowed.
    pub max_arguments: Option<usize>,
    /// Whether a null argument makes the result null.
    null_in_null_out: bool,
    run: Run,
}

impl std::fmt::Debug for Function {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

impl PartialEq for Function {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Function {
    const fn new(name: &'static str, arguments: usize, run: Run) -> Self {
        Self {
            name,
            min_arguments: arguments,
            max_arguments: Some(arguments),
            null_in_null_out: true,
            run,
        }
    }

    const fn up_to(self, arguments: usize) -> Self {
        Self {
            max_arguments: Some(arguments),
            ..self
        }
    }

    /// Calls the function.
    pub fn call(&self, context: &Context<'_>, arguments: &[Value]) -> QueryResult<Value> {
        if self.null_in_null_out && arguments.contains(&Value::Null) {
            return Ok(Value::Null);
        }
        (self.run)(context, arguments)
    }
}

/// Finds a function by its name, in any case.
pub fn find(name: &str) -> Option<&'static Function> {
    FUNCTIONS
        .iter()
        .find(|function| function.name.eq_ignore_ascii_case(name))
}

/// The functions that Neptune's documentation lists for openCypher.
pub static FUNCTIONS: &[Function] = &[
    Function {
        name: "coalesce",
        min_arguments: 1,
        max_arguments: None,
        null_in_null_out: false,
        run: |_, arguments| {
            Ok(arguments
                .iter()
                .find(|value| **value != Value::Null)
                .cloned()
                .unwrap_or(Value::Null))
        },
    },
    Function::new("startNode", 1, |context, arguments| match &arguments[0] {
        Value::Rel(key) => Ok(Value::Node(context.live_rel(*key)?.start)),
        other => Err(type_error("startNode()", "a Relationship", other)),
    }),
    Function::new("endNode", 1, |context, arguments| match &arguments[0] {
        Value::Rel(key) => Ok(Value::Node(context.live_rel(*key)?.end)),
        other => Err(type_error("endNode()", "a Relationship", other)),
    }),
    Function::new("id", 1, |context, arguments| {
        let id = match &arguments[0] {
            Value::Node(key) => context.graph.node(*key).map(|node| node.id.clone()),
            Value::Rel(key) => context.graph.rel(*key).map(|rel| rel.id.clone()),
            other => return Err(type_error("id()", "a Node or a Relationship", other)),
        };
        Ok(id.map_or(Value::Null, Value::Str))
    }),
    Function::new("type", 1, |context, arguments| match &arguments[0] {
        Value::Rel(key) => Ok(context
            .graph
            .rel(*key)
            .map_or(Value::Null, |rel| Value::Str(rel.kind.clone()))),
        other => Err(type_error("type()", "a Relationship", other)),
    }),
    Function::new("labels", 1, |context, arguments| match &arguments[0] {
        Value::Node(key) => {
            let labels = context.live_node(*key)?.labels.iter().cloned();
            Ok(Value::list(labels.map(Value::Str).collect()))
        }
        other => Err(type_error("labels()", "a Node", other)),
    }),
    Function::new("properties", 1, |context, arguments| {
        context.properties(&arguments[0])
    }),
    Function::new("keys", 1, |context, arguments| {
        match context.properties(&arguments[0])? {
            Value::Map(entries) => Ok(Value::list(
                entries.keys().cloned().map(Value::Str).collect(),
            )),
            other => Ok(other),
        }
    }),
    Function::new("removeKeyFromMap", 2, |_, arguments| {
        match (&arguments[0], &arguments[1]) {
            (Value::Map(entries), Value::Str(key)) => {
                let mut entries = BTreeMap::clone(entries);
                entries.remove(key);
                Ok(Value::Map(Arc::new(entries)))
            }
            (Value::Map(_), other) => Err(type_error("removeKeyFromMap()", "a String", other)),
            (other, _) => Err(type_error("removeKeyFromMap()", "a Map", other)),
        }
    }),
    Function::new("nodes", 1, |_, arguments| match &arguments[0] {
        Value::Path(path) => Ok(Value::list(
            path.nodes.iter().map(|key| Value::Node(*key)).collect(),
        )),
        other => Err(type_error("nodes()", "a Path", other)),
    }),
    Function::new("relationships", 1, |_, arguments| match &arguments[0] {
        Value::Path(path) => Ok(Value::list(
            path.rels.iter().map(|key| Value::Rel(*key)).collect(),
        )),
        other => Err(type_error("relationships()", "a Path", other)),
    }),
    Function::new("length", 1, |_, arguments| match &arguments[0] {
        Value::Path(path) => count(path.rels.len()),
        other => Err(type_error("length()", "a Path", other)),
    }),
    Function::new("size", 1, |_, arguments| match &arguments[0] {
        Value::List(items) => count(items.len()),
        Value::Str(text) => count(text.chars().count()),
        other => Err(type_error("size()", "a String or a List", other)),
    }),
    Function::new("head", 1, |_, arguments| {
        Ok(list("head()", &arguments[0])?
            .first()
            .cloned()
            .unwrap_or(Value::Null))
    }),
    Function::new("last", 1, |_, arguments| {
        Ok(list("last()", &arguments[0])?
            .last()
            .cloned()
            .unwrap_or(Value::Null))
    }),
    Function::new("tail", 1, |_, arguments| {
        let items = list("tail()", &arguments[0])?;
        Ok(Value::list(items.iter().skip(1).cloned().collect()))
    }),
    Function::new("reverse", 1, |_, arguments| match &arguments[0] {
        Value::List(items) => Ok(Value::list(items.iter().rev().cloned().collect())),
        Value::Str(text) => Ok(Value::string(text.chars().rev().collect::<String>())),
        other => Err(type_error("reverse()", "a String or a List", other)),
    }),
    Function {
        null_in_null_out: false,
        ..Function::new("range", 2, |_, arguments| {
            let step = arguments
                .get(2)
                .map_or(Ok(1), |step| int("range()", step))?;
            range(
                int("range()", &arguments[0])?,
                int("range()", &arguments[1])?,
                step,
            )
        })
        .up_to(3)
    },
    Function::new("join", 2, |_, arguments| {
        let parts = list("join()", &arguments[0])?
            .iter()
            .filter(|part| **part != Value::Null)
            .map(|part| text("join()", part))
            .collect::<QueryResult<Vec<_>>>()?;
        let separator = text("join()", &arguments[1])?;
        let length: usize = parts.iter().map(|part| part.len()).sum();
        check_length(length + separator.len() * parts.len())?;
        Ok(Value::string(parts.join(&separator)))
    }),
    Function::new("randomUUID", 0, |_, _| {
        Ok(Value::string(uuid::Uuid::new_v4().to_string()))
    }),
    Function::new("timestamp", 0, |context, _| {
        Ok(Value::Int(context.run.now_millis))
    }),
    Function::new("datetime", 0, |context, arguments| {
        match arguments.first() {
            None => Ok(Value::DateTime(context.run.now_millis)),
            Some(Value::DateTime(value)) => Ok(Value::DateTime(*value)),
            Some(value) => {
                let text = text("datetime()", value)?;
                datetime::parse(&text).map(Value::DateTime).ok_or_else(|| {
                    QueryError::bad_request(format!("Invalid value for datetime(): '{text}'"))
                })
            }
        }
    })
    .up_to(1),
    Function::new("epochMillis", 1, |_, arguments| {
        instant("epochMillis()", &arguments[0]).map(Value::Int)
    }),
    Function::new("year", 1, |_, arguments| {
        Ok(Value::Int(
            datetime::date_parts(instant("year()", &arguments[0])?).0,
        ))
    }),
    Function::new("month", 1, |_, arguments| {
        Ok(Value::Int(
            datetime::date_parts(instant("month()", &arguments[0])?).1,
        ))
    }),
    Function::new("day", 1, |_, arguments| {
        Ok(Value::Int(
            datetime::date_parts(instant("day()", &arguments[0])?).2,
        ))
    }),
    Function::new("toString", 1, |_, arguments| {
        to_text(&arguments[0]).map(Value::string)
    }),
    Function::new("toBoolean", 1, |_, arguments| match &arguments[0] {
        Value::Bool(value) => Ok(Value::Bool(*value)),
        Value::Str(text) => Ok(match text.trim().to_ascii_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::Null,
        }),
        Value::Int(value) => Ok(Value::Bool(*value != 0)),
        other => Err(type_error(
            "toBoolean()",
            "a Boolean, an Integer or a String",
            other,
        )),
    }),
    Function::new("toFloat", 1, |_, arguments| match &arguments[0] {
        Value::Int(_) | Value::Float(_) => Ok(Value::Float(as_float(&arguments[0]))),
        Value::Str(text) => Ok(parse_float(text).map_or(Value::Null, Value::Float)),
        other => Err(type_error("toFloat()", "a number or a String", other)),
    }),
    Function::new("toInteger", 1, |_, arguments| match &arguments[0] {
        Value::Int(value) => Ok(Value::Int(*value)),
        Value::Float(value) => Ok(Value::Int(*value as i64)),
        Value::Str(text) if text.contains(char::is_whitespace) => Ok(Value::Null),
        Value::Str(text) => Ok(text
            .parse()
            .ok()
            .or_else(|| parse_float(text).map(|value| value as i64))
            .map_or(Value::Null, Value::Int)),
        Value::Bool(value) => Ok(Value::Int(i64::from(*value))),
        other => Err(type_error(
            "toInteger()",
            "a number, a Boolean or a String",
            other,
        )),
    }),
    Function::new("abs", 1, |_, arguments| match &arguments[0] {
        Value::Int(value) => value.checked_abs().map(Value::Int).ok_or_else(overflow),
        other => Ok(Value::Float(float("abs()", other)?.abs())),
    }),
    Function::new("sign", 1, |_, arguments| {
        let value = float("sign()", &arguments[0])?;
        Ok(Value::Int(i64::from(value > 0.0) - i64::from(value < 0.0)))
    }),
    Function::new("ceil", 1, |_, arguments| {
        math("ceil()", arguments, f64::ceil)
    }),
    Function::new("floor", 1, |_, arguments| {
        math("floor()", arguments, f64::floor)
    }),
    Function::new("round", 1, |_, arguments| {
        math("round()", arguments, |value| {
            let below = value.floor();
            if value - below >= 0.5 {
                below + 1.0
            } else {
                below
            }
        })
    }),
    Function::new("rand", 0, |_, _| {
        Ok(Value::Float(rand::thread_rng().r#gen()))
    }),
    Function::new("e", 0, |_, _| Ok(Value::Float(std::f64::consts::E))),
    Function::new("pi", 0, |_, _| Ok(Value::Float(std::f64::consts::PI))),
    Function::new("exp", 1, |_, arguments| math("exp()", arguments, f64::exp)),
    Function::new("log", 1, |_, arguments| math("log()", arguments, f64::ln)),
    Function::new("log10", 1, |_, arguments| {
        math("log10()", arguments, f64::log10)
    }),
    Function::new("sqrt", 1, |_, arguments| {
        math("sqrt()", arguments, f64::sqrt)
    }),
    Function::new("acos", 1, |_, arguments| {
        math("acos()", arguments, f64::acos)
    }),
    Function::new("asin", 1, |_, arguments| {
        math("asin()", arguments, f64::asin)
    }),
    Function::new("atan", 1, |_, arguments| {
        math("atan()", arguments, f64::atan)
    }),
    Function::new("atan2", 2, |_, arguments| {
        let y = float("atan2()", &arguments[0])?;
        Ok(Value::Float(y.atan2(float("atan2()", &arguments[1])?)))
    }),
    Function::new("cos", 1, |_, arguments| math("cos()", arguments, f64::cos)),
    Function::new("cot", 1, |_, arguments| {
        math("cot()", arguments, |value| value.tan().recip())
    }),
    Function::new("sin", 1, |_, arguments| math("sin()", arguments, f64::sin)),
    Function::new("tan", 1, |_, arguments| math("tan()", arguments, f64::tan)),
    Function::new("degrees", 1, |_, arguments| {
        math("degrees()", arguments, f64::to_degrees)
    }),
    Function::new("radians", 1, |_, arguments| {
        math("radians()", arguments, f64::to_radians)
    }),
    Function::new("toLower", 1, |_, arguments| {
        Ok(Value::string(
            text("toLower()", &arguments[0])?.to_lowercase(),
        ))
    }),
    Function::new("toUpper", 1, |_, arguments| {
        Ok(Value::string(
            text("toUpper()", &arguments[0])?.to_uppercase(),
        ))
    }),
    Function::new("trim", 1, |_, arguments| {
        Ok(Value::string(text("trim()", &arguments[0])?.trim()))
    }),
    Function::new("lTrim", 1, |_, arguments| {
        Ok(Value::string(text("lTrim()", &arguments[0])?.trim_start()))
    }),
    Function::new("rTrim", 1, |_, arguments| {
        Ok(Value::string(text("rTrim()", &arguments[0])?.trim_end()))
    }),
    Function::new("replace", 3, |_, arguments| {
        let whole = text("replace()", &arguments[0])?;
        let searched = text("replace()", &arguments[1])?;
        let replacement = text("replace()", &arguments[2])?;
        let found = whole.matches(&*searched).count();
        check_length(whole.len() - found * searched.len() + found * replacement.len())?;
        Ok(Value::string(whole.replace(&*searched, &replacement)))
    }),
    Function::new("split", 2, |_, arguments| {
        let whole = text("split()", &arguments[0])?;
        let separator = text("split()", &arguments[1])?;
        let parts = if separator.is_empty() {
            whole
                .chars()
                .map(|c| Value::string(c.to_string()))
                .collect()
        } else {
            whole.split(&*separator).map(Value::string).collect()
        };
        Ok(Value::list(parts))
    }),
    Function::new("left", 2, |_, arguments| {
        let length = position("left()", &arguments[1])?;
        let whole = text("left()", &arguments[0])?;
        Ok(Value::string(
            whole.chars().take(length).collect::<String>(),
        ))
    }),
    Function::new("right", 2, |_, arguments| {
        let length = position("right()", &arguments[1])?;
        let whole = text("right()", &arguments[0])?;
        let skipped = whole.chars().count().saturating_sub(length);
        Ok(Value::string(
            whole.chars().skip(skipped).collect::<String>(),
        ))
    }),
    Function::new("substring", 2, |_, arguments| {
        let whole = text("substring()", &arguments[0])?;
        let start = position("substring()", &arguments[1])?;
        let length = arguments
            .get(2)
            .map_or(Ok(usize::MAX), |length| position("substring()", length))?;
        Ok(Value::string(
            whole.chars().skip(start).take(length).collect::<String>(),
        ))
    })
    .up_to(3),
];

fn count(length: usize) -> QueryResult<Value> {
    i64::try_from(length)
        .map(Value::Int)
        .map_err(|_| overflow())
}

fn list<'v>(what: &str, value: &'v Value) -> QueryResult<&'v [Value]> {
    match value {
        Value::List(items) => Ok(items),
        other => Err(type_error(what, "a List", other)),
    }
}

fn text(what: &str, value: &Value) -> QueryResult<Name> {
    match value {
        Value::Str(text) => Ok(text.clone()),
        other => Err(type_error(what, "a String", other)),
    }
}

fn int(what: &str, value: &Value) -> QueryResult<i64> {
    match value {
        Value::Int(value) => Ok(*value),
        other => Err(type_error(what, "an Integer", other)),
    }
}

fn float(what: &str, value: &Value) -> QueryResult<f64> {
    match value {
        Value::Int(_) | Value::Float(_) => Ok(as_float(value)),
        other => Err(type_error(what, "a number", other)),
    }
}

fn instant(what: &str, value: &Value) -> QueryResult<i64> {
    match value {
        Value::DateTime(value) => Ok(*value),
        other => Err(type_error(what, "a DateTime", other)),
    }
}

fn position(what: &str, value: &Value) -> QueryResult<usize> {
    let value = int(what, value)?;
    usize::try_from(value)
        .map_err(|_| QueryError::bad_request(format!("{what} does not take a negative number")))
}

fn math(what: &str, arguments: &[Value], run: fn(f64) -> f64) -> QueryResult<Value> {
    Ok(Value::Float(run(float(what, &arguments[0])?)))
}

/// Reads a decimal number. Rust also reads `inf` and `nan`, which are text.
fn parse_float(text: &str) -> Option<f64> {
    let text = text.trim();
    let is_number = text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte));
    is_number.then(|| text.parse().ok()).flatten()
}

fn range(from: i64, to: i64, step: i64) -> QueryResult<Value> {
    if step == 0 {
        return Err(QueryError::bad_request("The step of range() cannot be 0."));
    }
    let (from, to, step) = (i128::from(from), i128::from(to), i128::from(step));
    let length = if (to - from) * step.signum() < 0 {
        0
    } else {
        (to - from) / step + 1
    };
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    check_length(length)?;
    Ok(Value::list(
        (0..length)
            .filter_map(|index| i64::try_from(from + index as i128 * step).ok())
            .map(Value::Int)
            .collect(),
    ))
}
