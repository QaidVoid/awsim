use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::datetime;
use crate::graph::Graph;

/// Most bytes in the answer of a query.
pub const MAX_ANSWER_LENGTH: usize = 256 * 1024 * 1024;

/// Most bytes in the key of a row or a value.
pub const MAX_KEY_LENGTH: usize = 256 * 1024 * 1024;

/// An openCypher value.
///
/// Nodes and relationships are references to the graph, so a value that a
/// clause bound earlier shows the changes of the clauses after it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Arc<str>),
    /// Milliseconds since the Unix epoch, in UTC.
    DateTime(i64),
    List(Arc<Vec<Value>>),
    Map(Arc<BTreeMap<Arc<str>, Value>>),
    Node(u64),
    Rel(u64),
    Path(Arc<Path>),
}

/// A path: `rels[i]` connects `nodes[i]` and `nodes[i + 1]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    pub nodes: Vec<u64>,
    pub rels: Vec<u64>,
}

/// A value that a node or a relationship can store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Property {
    Bool(bool),
    Int(i64),
    Float(#[serde(with = "any_float")] f64),
    Str(Arc<str>),
    DateTime(i64),
}

/// JSON has no NaN and no infinity, so those travel as text.
mod any_float {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Number(f64),
        Text(String),
    }

    pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        if value.is_finite() {
            serializer.serialize_f64(*value)
        } else {
            serializer.serialize_str(&value.to_string())
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        match Stored::deserialize(deserializer)? {
            Stored::Number(value) => Ok(value),
            Stored::Text(text) => text.parse().map_err(D::Error::custom),
        }
    }
}

impl From<&Property> for Value {
    fn from(property: &Property) -> Self {
        match property {
            Property::Bool(value) => Value::Bool(*value),
            Property::Int(value) => Value::Int(*value),
            Property::Float(value) => Value::Float(*value),
            Property::Str(value) => Value::Str(value.clone()),
            Property::DateTime(value) => Value::DateTime(*value),
        }
    }
}

impl Value {
    /// A string value.
    pub fn string(text: impl Into<Arc<str>>) -> Self {
        Value::Str(text.into())
    }

    /// A list value.
    pub fn list(items: Vec<Value>) -> Self {
        Value::List(Arc::new(items))
    }

    /// The boolean value of a ternary result.
    pub fn ternary(value: Option<bool>) -> Self {
        value.map_or(Value::Null, Value::Bool)
    }

    /// Reads a query parameter.
    pub fn from_json(json: &Json) -> Self {
        match json {
            Json::Null => Value::Null,
            Json::Bool(value) => Value::Bool(*value),
            Json::Number(number) => number.as_i64().map_or_else(
                || Value::Float(number.as_f64().unwrap_or(f64::NAN)),
                Value::Int,
            ),
            Json::String(text) => Value::string(text.as_str()),
            Json::Array(items) => Value::list(items.iter().map(Value::from_json).collect()),
            Json::Object(entries) => Value::Map(Arc::new(
                entries
                    .iter()
                    .map(|(key, value)| (Arc::from(key.as_str()), Value::from_json(value)))
                    .collect(),
            )),
        }
    }

    /// The property that this value can be stored as, or `None` for a value
    /// that is not a simple literal.
    pub fn as_property(&self) -> Option<Property> {
        match self {
            Value::Bool(value) => Some(Property::Bool(*value)),
            Value::Int(value) => Some(Property::Int(*value)),
            Value::Float(value) => Some(Property::Float(*value)),
            Value::Str(value) => Some(Property::Str(value.clone())),
            Value::DateTime(value) => Some(Property::DateTime(*value)),
            _ => None,
        }
    }

    /// Name of the type, for error texts.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "Null",
            Value::Bool(_) => "Boolean",
            Value::Int(_) => "Integer",
            Value::Float(_) => "Float",
            Value::Str(_) => "String",
            Value::DateTime(_) => "DateTime",
            Value::List(_) => "List",
            Value::Map(_) => "Map",
            Value::Node(_) => "Node",
            Value::Rel(_) => "Relationship",
            Value::Path(_) => "Path",
        }
    }

    /// `=` with openCypher's null rules: `None` is unknown.
    pub fn equals(&self, other: &Value) -> Option<bool> {
        match (self, other) {
            (Value::Null, _) | (_, Value::Null) => None,
            (Value::Int(a), Value::Float(b)) | (Value::Float(b), Value::Int(a)) => {
                Some(compare_int_float(*a, *b) == Some(Ordering::Equal))
            }
            (Value::List(a), Value::List(b)) => {
                if a.len() != b.len() {
                    return Some(false);
                }
                all_equal(a.iter().zip(b.iter()))
            }
            (Value::Map(a), Value::Map(b)) => {
                if a.len() != b.len() || !a.keys().eq(b.keys()) {
                    return Some(false);
                }
                all_equal(a.values().zip(b.values()))
            }
            _ => Some(self == other),
        }
    }

    /// The order that `<` and `>` use. `None` when the two values have no
    /// order between them.
    pub fn compare(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
            (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
            (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
            (Value::Int(a), Value::Float(b)) => compare_int_float(*a, *b),
            (Value::Float(a), Value::Int(b)) => compare_int_float(*b, *a).map(Ordering::reverse),
            (Value::Str(a), Value::Str(b)) => Some(a.cmp(b)),
            (Value::DateTime(a), Value::DateTime(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }

    /// The total order of `ORDER BY`, `min` and `max`. Values of different
    /// types order by type, NaN is the largest number and null is last.
    pub fn sort_order(&self, other: &Value) -> Ordering {
        self.type_rank()
            .cmp(&other.type_rank())
            .then_with(|| match (self, other) {
                (Value::List(a), Value::List(b)) => sort_slices(a.iter(), b.iter()),
                (Value::Map(a), Value::Map(b)) => a
                    .keys()
                    .cmp(b.keys())
                    .then_with(|| sort_slices(a.values(), b.values())),
                (Value::Node(a), Value::Node(b)) | (Value::Rel(a), Value::Rel(b)) => a.cmp(b),
                (Value::Path(a), Value::Path(b)) => {
                    a.nodes.cmp(&b.nodes).then_with(|| a.rels.cmp(&b.rels))
                }
                _ => self
                    .compare(other)
                    .unwrap_or_else(|| self.is_nan().cmp(&other.is_nan())),
            })
    }

    fn is_nan(&self) -> bool {
        matches!(self, Value::Float(value) if value.is_nan())
    }

    fn type_rank(&self) -> u8 {
        match self {
            Value::Map(_) => 0,
            Value::Node(_) => 1,
            Value::Rel(_) => 2,
            Value::List(_) => 3,
            Value::Path(_) => 4,
            Value::DateTime(_) => 5,
            Value::Str(_) => 6,
            Value::Bool(_) => 7,
            Value::Int(_) | Value::Float(_) => 8,
            Value::Null => 9,
        }
    }

    /// Appends bytes that are the same for two values exactly when
    /// `DISTINCT` and grouping treat the values as one.
    ///
    /// Stops when the key is longer than [`MAX_KEY_LENGTH`].
    pub fn write_key(&self, key: &mut Vec<u8>) {
        if key.len() > MAX_KEY_LENGTH {
            return;
        }
        key.push(self.type_rank());
        match self {
            Value::Null => {}
            Value::Bool(value) => key.push(u8::from(*value)),
            Value::Int(value) => write_int_key(*value, key),
            Value::Float(value) => {
                let whole = *value as i64;
                if compare_int_float(whole, *value) == Some(Ordering::Equal) {
                    write_int_key(whole, key);
                } else {
                    let bits = if value.is_nan() { f64::NAN } else { *value }.to_bits();
                    key.push(1);
                    key.extend(bits.to_le_bytes());
                }
            }
            Value::Str(value) => write_text_key(value, key),
            Value::DateTime(value) => key.extend(value.to_le_bytes()),
            Value::Node(id) | Value::Rel(id) => key.extend(id.to_le_bytes()),
            Value::List(items) => {
                key.extend(items.len().to_le_bytes());
                items.iter().for_each(|item| item.write_key(key));
            }
            Value::Map(entries) => {
                key.extend(entries.len().to_le_bytes());
                for (name, value) in entries.iter() {
                    write_text_key(name, key);
                    value.write_key(key);
                }
            }
            Value::Path(path) => {
                key.extend(path.nodes.len().to_le_bytes());
                for id in path.nodes.iter().chain(&path.rels) {
                    key.extend(id.to_le_bytes());
                }
            }
        }
    }

    /// Appends the value in the JSON form of Neptune's results.
    ///
    /// Stops when the text is longer than [`MAX_ANSWER_LENGTH`].
    pub fn write_json(&self, graph: &Graph, out: &mut String) {
        if out.len() > MAX_ANSWER_LENGTH {
            return;
        }
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Value::Int(value) => out.push_str(&value.to_string()),
            Value::Float(value) => write_json_float(*value, out),
            Value::Str(value) => write_json_text(value, out),
            Value::DateTime(value) => write_json_text(&datetime::format(*value), out),
            Value::List(items) => write_json_list(items.iter(), graph, out),
            Value::Map(entries) => write_json_map(
                entries.iter().map(|(key, value)| (key, value.clone())),
                graph,
                out,
            ),
            Value::Node(id) => {
                let Some(node) = graph.node(*id) else {
                    return out.push_str("null");
                };
                out.push_str("{\"~id\":");
                write_json_text(&node.id, out);
                out.push_str(",\"~entityType\":\"node\",\"~labels\":");
                let labels: Vec<Value> = node.labels.iter().cloned().map(Value::Str).collect();
                write_json_list(labels.iter(), graph, out);
                out.push_str(",\"~properties\":");
                write_json_map(
                    node.properties.iter().map(|(k, v)| (k, v.into())),
                    graph,
                    out,
                );
                out.push('}');
            }
            Value::Rel(id) => {
                let Some(rel) = graph.rel(*id) else {
                    return out.push_str("null");
                };
                out.push_str("{\"~id\":");
                write_json_text(&rel.id, out);
                out.push_str(",\"~entityType\":\"relationship\",\"~start\":");
                write_json_text(graph.node(rel.start).map_or("", |node| &node.id), out);
                out.push_str(",\"~end\":");
                write_json_text(graph.node(rel.end).map_or("", |node| &node.id), out);
                out.push_str(",\"~type\":");
                write_json_text(&rel.kind, out);
                out.push_str(",\"~properties\":");
                write_json_map(
                    rel.properties.iter().map(|(k, v)| (k, v.into())),
                    graph,
                    out,
                );
                out.push('}');
            }
            Value::Path(path) => {
                write_json_list(path.elements().iter(), graph, out);
            }
        }
    }
}

impl Path {
    /// The nodes and the relationships in walking order.
    pub fn elements(&self) -> Vec<Value> {
        let mut elements = Vec::with_capacity(self.nodes.len() + self.rels.len());
        for (index, node) in self.nodes.iter().enumerate() {
            elements.push(Value::Node(*node));
            elements.extend(self.rels.get(index).map(|rel| Value::Rel(*rel)));
        }
        elements
    }
}

fn all_equal<'a>(pairs: impl Iterator<Item = (&'a Value, &'a Value)>) -> Option<bool> {
    let mut result = Some(true);
    for (a, b) in pairs {
        match a.equals(b) {
            Some(false) => return Some(false),
            None => result = None,
            Some(true) => {}
        }
    }
    result
}

fn sort_slices<'a>(
    a: impl ExactSizeIterator<Item = &'a Value>,
    b: impl ExactSizeIterator<Item = &'a Value>,
) -> Ordering {
    let lengths = a.len().cmp(&b.len());
    a.zip(b)
        .map(|(a, b)| a.sort_order(b))
        .find(|order| order.is_ne())
        .unwrap_or(lengths)
}

/// Compares without the rounding of an `i64` to `f64` conversion.
fn compare_int_float(int: i64, float: f64) -> Option<Ordering> {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if float.is_nan() {
        None
    } else if float >= LIMIT {
        Some(Ordering::Less)
    } else if float < -LIMIT {
        Some(Ordering::Greater)
    } else {
        let whole = float.trunc();
        Some(
            int.cmp(&(whole as i64))
                .then_with(|| 0.0_f64.total_cmp(&(float - whole + 0.0))),
        )
    }
}

fn write_int_key(value: i64, key: &mut Vec<u8>) {
    key.push(0);
    key.extend(value.to_le_bytes());
}

fn write_text_key(text: &str, key: &mut Vec<u8>) {
    key.extend(text.len().to_le_bytes());
    key.extend(text.as_bytes());
}

fn write_json_text(text: &str, out: &mut String) {
    out.push_str(&Json::from(text).to_string());
}

fn write_json_float(value: f64, out: &mut String) {
    match serde_json::Number::from_f64(value) {
        Some(number) => out.push_str(&number.to_string()),
        None if value.is_nan() => out.push_str("\"NaN\""),
        None if value > 0.0 => out.push_str("\"INF\""),
        None => out.push_str("\"-INF\""),
    }
}

fn write_json_list<'a>(items: impl Iterator<Item = &'a Value>, graph: &Graph, out: &mut String) {
    out.push('[');
    for (index, item) in items.enumerate() {
        if index > 0 {
            out.push(',');
        }
        item.write_json(graph, out);
    }
    out.push(']');
}

fn write_json_map<'a>(
    entries: impl Iterator<Item = (&'a Arc<str>, Value)>,
    graph: &Graph,
    out: &mut String,
) {
    out.push('{');
    for (index, (key, value)) in entries.enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_text(key, out);
        out.push(':');
        value.write_json(graph, out);
    }
    out.push('}');
}
