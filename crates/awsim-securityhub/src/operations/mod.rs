pub mod findings;
pub mod hub;
pub mod standards;
pub mod tags;
pub mod update;

use awsim_core::{AwsError, decode_token, encode_token};
use serde_json::Value;

use crate::errors;

/// Current time in the ISO 8601 form Security Hub returns.
pub fn now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// A string member, or `None` when absent or not a string.
pub fn opt_str<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// `MaxResults` from the body or the query string, validated against
/// the model's 1 to `max` range.
pub fn max_results(input: &Value, default: usize, max: usize) -> Result<usize, AwsError> {
    let raw = match input.get("MaxResults") {
        None | Some(Value::Null) => return Ok(default),
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.parse::<i64>().ok(),
        Some(_) => None,
    };
    match raw {
        Some(n) if n >= 1 && (n as usize) <= max => Ok(n as usize),
        _ => Err(errors::invalid_input(format!(
            "MaxResults must be an integer between 1 and {max}."
        ))),
    }
}

/// Page a fully materialised list by offset. The list must come out in
/// the same order on every call, which holds for the static catalog and
/// the ordered maps the state keeps.
pub fn page_by_offset<T>(
    items: Vec<T>,
    input: &Value,
    default: usize,
    max: usize,
) -> Result<(Vec<T>, Option<String>), AwsError> {
    let limit = max_results(input, default, max)?;
    let start = match opt_str(input, "NextToken") {
        None | Some("") => 0,
        Some(token) => decode_token(token)
            .ok()
            .and_then(|m| m.strip_prefix("offset:").map(str::to_string))
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| errors::invalid_input("The NextToken is invalid."))?,
    };
    let total = items.len();
    let page: Vec<T> = items.into_iter().skip(start).take(limit).collect();
    let end = start.saturating_add(page.len());
    let next = (end < total).then(|| encode_token(&format!("offset:{end}")));
    Ok((page, next))
}
