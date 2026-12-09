use awsim_core::tags::validate_aws_tag_keys;
use awsim_core::{AwsError, RequestContext};
use serde_json::{Value, json};

use crate::errors;
use crate::operations::hub::parse_tags;
use crate::state::{Hub, SecurityHubState};

/// Only the hub is taggable here; any other ARN is unknown.
fn with_hub<T>(
    state: &SecurityHubState,
    input: &Value,
    f: impl FnOnce(&mut Hub) -> T,
) -> Result<T, AwsError> {
    let arn = input
        .get("ResourceArn")
        .and_then(Value::as_str)
        .ok_or_else(|| errors::invalid_input("ResourceArn is required."))?;
    let mut s = state.write();
    match s.hub.as_mut() {
        Some(hub) if hub.arn == arn => Ok(f(hub)),
        _ => Err(errors::resource_not_found(format!(
            "Resource {arn} not found"
        ))),
    }
}

/// `TagResource`.
pub fn tag_resource(
    state: &SecurityHubState,
    input: &Value,
    _ctx: &RequestContext,
) -> Result<Value, AwsError> {
    if input.get("Tags").is_none_or(Value::is_null) {
        return Err(errors::invalid_input("Tags is required."));
    }
    let tags = parse_tags(input.get("Tags"))?;
    with_hub(state, input, |hub| {
        let mut merged = hub.tags.clone();
        merged.extend(tags);
        if merged.len() > 50 {
            return Err(errors::invalid_input(
                "A resource can have at most 50 tags.",
            ));
        }
        hub.tags = merged;
        Ok(json!({}))
    })?
}

/// The `tagKeys` query values. The REST parser keeps only the first
/// value of a repeated query parameter, so read them from the URI.
fn tag_keys(input: &Value, ctx: &RequestContext) -> Vec<String> {
    let from_uri: Vec<String> = ctx
        .uri
        .split_once('?')
        .map(|(_, q)| {
            q.split('&')
                .filter_map(|pair| pair.split_once('='))
                .filter(|(k, _)| *k == "tagKeys")
                .map(|(_, v)| percent_decode(v))
                .collect()
        })
        .unwrap_or_default();
    if !from_uri.is_empty() {
        return from_uri;
    }
    match input.get("TagKeys").or_else(|| input.get("tagKeys")) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%' && i + 2 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (hex, bytes[i]) {
            (Some(b), _) => {
                out.push(b);
                i += 3;
            }
            (None, b'+') => {
                out.push(b' ');
                i += 1;
            }
            (None, b) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `UntagResource`.
pub fn untag_resource(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let keys = tag_keys(input, ctx);
    if keys.is_empty() {
        return Err(errors::invalid_input("TagKeys is required."));
    }
    validate_aws_tag_keys(&json!(keys)).map_err(|e| errors::invalid_input(e.message))?;
    with_hub(state, input, |hub| {
        for key in &keys {
            hub.tags.remove(key);
        }
        json!({})
    })
}

/// `ListTagsForResource`.
pub fn list_tags_for_resource(
    state: &SecurityHubState,
    input: &Value,
    _ctx: &RequestContext,
) -> Result<Value, AwsError> {
    with_hub(state, input, |hub| json!({ "Tags": hub.tags }))
}
