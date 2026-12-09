use std::collections::BTreeMap;

use awsim_core::{AwsError, RequestContext};
use serde_json::{Value, json};

use crate::catalog::{self, Standard};
use crate::errors;
use crate::operations::hub::require_hub;
use crate::operations::{opt_str, page_by_offset};
use crate::state::{AccountState, SecurityHubState, Subscription};

/// Enable every catalog standard marked as enabled by default.
pub fn enable_default_standards(state: &mut AccountState) -> Result<(), AwsError> {
    for standard in catalog::catalog()?
        .standards
        .iter()
        .filter(|s| s.enabled_by_default)
    {
        state.subscriptions.insert(
            standard.path.clone(),
            Subscription {
                path: standard.path.clone(),
                standards_input: BTreeMap::new(),
            },
        );
    }
    Ok(())
}

fn subscription_json(ctx: &RequestContext, sub: &Subscription, status: &str) -> Value {
    json!({
        "StandardsSubscriptionArn": catalog::subscription_arn(ctx, &sub.path),
        "StandardsArn": catalog::standards_arn(ctx, &sub.path),
        "StandardsInput": sub.standards_input,
        "StandardsStatus": status,
        "StandardsControlsUpdatable": "READY_FOR_UPDATES",
    })
}

fn string_list<'a>(input: &'a Value, key: &str) -> Result<Vec<&'a str>, AwsError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| errors::invalid_input(format!("{key} must hold strings.")))
            })
            .collect(),
        Some(_) => Err(errors::invalid_input(format!("{key} must be a list."))),
    }
}

fn check_batch_len(key: &str, len: usize) -> Result<(), AwsError> {
    if (1..=25).contains(&len) {
        Ok(())
    } else {
        Err(errors::invalid_input(format!(
            "{key} must contain between 1 and 25 items."
        )))
    }
}

/// `DescribeStandards`.
pub fn describe_standards(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    require_hub(&state.read(), ctx)?;
    let standards: Vec<Value> = catalog::catalog()?
        .standards
        .iter()
        .map(|s| standard_json(ctx, s))
        .collect();
    let (page, next) = page_by_offset(standards, input, 100, 100)?;
    let mut out = json!({ "Standards": page });
    if let Some(token) = next {
        out["NextToken"] = json!(token);
    }
    Ok(out)
}

fn standard_json(ctx: &RequestContext, s: &Standard) -> Value {
    json!({
        "StandardsArn": catalog::standards_arn(ctx, &s.path),
        "Name": s.name,
        "Description": s.description,
        "EnabledByDefault": s.enabled_by_default,
        "StandardsManagedBy": { "Company": "AWS", "Product": "Security Hub" },
    })
}

/// `GetEnabledStandards`.
pub fn get_enabled_standards(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let s = state.read();
    require_hub(&s, ctx)?;
    let wanted = string_list(input, "StandardsSubscriptionArns")?;
    if input
        .get("StandardsSubscriptionArns")
        .is_some_and(|v| !v.is_null())
    {
        check_batch_len("StandardsSubscriptionArns", wanted.len())?;
    }
    let subs: Vec<Value> = s
        .subscriptions
        .values()
        .filter(|sub| {
            wanted.is_empty()
                || wanted
                    .iter()
                    .any(|arn| *arn == catalog::subscription_arn(ctx, &sub.path))
        })
        .map(|sub| subscription_json(ctx, sub, "READY"))
        .collect();
    let (page, next) = page_by_offset(subs, input, 100, 100)?;
    let mut out = json!({ "StandardsSubscriptions": page });
    if let Some(token) = next {
        out["NextToken"] = json!(token);
    }
    Ok(out)
}

/// `BatchEnableStandards`.
pub fn batch_enable_standards(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let requests = input
        .get("StandardsSubscriptionRequests")
        .and_then(Value::as_array)
        .ok_or_else(|| errors::invalid_input("StandardsSubscriptionRequests is required."))?;
    check_batch_len("StandardsSubscriptionRequests", requests.len())?;
    let catalog = catalog::catalog()?;

    let mut parsed = Vec::with_capacity(requests.len());
    for req in requests {
        let arn = opt_str(req, "StandardsArn")
            .ok_or_else(|| errors::invalid_input("StandardsArn is required."))?;
        let standard = catalog::path_of_standards_arn(ctx, arn)
            .and_then(|path| catalog.standard_by_path(path))
            .ok_or_else(|| errors::invalid_input(format!("Invalid StandardsArn: {arn}")))?;
        let standards_input = match req.get("StandardsInput") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|_| errors::invalid_input("StandardsInput must be a map of strings."))?,
        };
        parsed.push(Subscription {
            path: standard.path.clone(),
            standards_input,
        });
    }

    let mut s = state.write();
    require_hub(&s, ctx)?;
    let mut out = Vec::with_capacity(parsed.len());
    for sub in parsed {
        let entry = s.subscriptions.entry(sub.path.clone()).or_insert(sub);
        out.push(subscription_json(ctx, entry, "READY"));
    }
    Ok(json!({ "StandardsSubscriptions": out }))
}

/// `BatchDisableStandards`.
pub fn batch_disable_standards(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    if input
        .get("StandardsSubscriptionArns")
        .is_none_or(Value::is_null)
    {
        return Err(errors::invalid_input(
            "StandardsSubscriptionArns is required.",
        ));
    }
    let arns = string_list(input, "StandardsSubscriptionArns")?;
    check_batch_len("StandardsSubscriptionArns", arns.len())?;

    let mut s = state.write();
    require_hub(&s, ctx)?;
    let mut paths = Vec::with_capacity(arns.len());
    for arn in &arns {
        let path = catalog::path_of_subscription_arn(ctx, arn)
            .filter(|p| s.subscriptions.contains_key(*p))
            .ok_or_else(|| {
                errors::invalid_input(format!("Invalid StandardsSubscriptionArn: {arn}"))
            })?;
        paths.push(path.to_string());
    }
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        if let Some(sub) = s.subscriptions.remove(&path) {
            out.push(subscription_json(ctx, &sub, "DELETING"));
        }
    }
    Ok(json!({ "StandardsSubscriptions": out }))
}

/// `DescribeStandardsControls`.
pub fn describe_standards_controls(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let arn = opt_str(input, "StandardsSubscriptionArn")
        .ok_or_else(|| errors::invalid_input("StandardsSubscriptionArn is required."))?;
    let s = state.read();
    require_hub(&s, ctx)?;
    let catalog = catalog::catalog()?;
    let standard = catalog::path_of_subscription_arn(ctx, arn)
        .and_then(|path| catalog.standard_by_path(path))
        .ok_or_else(|| errors::invalid_input(format!("Invalid StandardsSubscriptionArn: {arn}")))?;
    let sub = s
        .subscriptions
        .get(&standard.path)
        .ok_or_else(|| errors::resource_not_found(format!("Subscription {arn} not found")))?;
    let enabled_at = s
        .hub
        .as_ref()
        .and_then(|h| chrono::DateTime::parse_from_rfc3339(&h.subscribed_at).ok())
        .map(|t| t.timestamp())
        .unwrap_or_default();

    let controls: Vec<Value> = catalog
        .controls_of(standard)
        .map(|c| {
            json!({
                "StandardsControlArn": catalog::control_arn(ctx, &sub.path, &c.id),
                "ControlStatus": "ENABLED",
                "ControlStatusUpdatedAt": enabled_at,
                "ControlId": c.id,
                "Title": c.title,
                "Description": c.description,
                "RemediationUrl": catalog::remediation_url(&c.id),
                "SeverityRating": c.severity,
                "RelatedRequirements": c.standards.get(&standard.key).cloned().unwrap_or_default(),
            })
        })
        .collect();
    let (page, next) = page_by_offset(controls, input, 100, 100)?;
    let mut out = json!({ "Controls": page });
    if let Some(token) = next {
        out["NextToken"] = json!(token);
    }
    Ok(out)
}

/// `ListSecurityControlDefinitions`.
pub fn list_security_control_definitions(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    require_hub(&state.read(), ctx)?;
    let catalog = catalog::catalog()?;
    let standard = match opt_str(input, "StandardsArn") {
        None => None,
        Some(arn) => Some(
            catalog::path_of_standards_arn(ctx, arn)
                .and_then(|path| catalog.standard_by_path(path))
                .ok_or_else(|| errors::invalid_input(format!("Invalid StandardsArn: {arn}")))?,
        ),
    };
    let defs: Vec<Value> = catalog
        .controls
        .iter()
        .filter(|c| standard.is_none_or(|s| c.standards.contains_key(&s.key)))
        .map(|c| {
            json!({
                "SecurityControlId": c.id,
                "Title": c.title,
                "Description": c.description,
                "RemediationUrl": catalog::remediation_url(&c.id),
                "SeverityRating": c.severity,
                "CurrentRegionAvailability": "AVAILABLE",
            })
        })
        .collect();
    let (page, next) = page_by_offset(defs, input, 25, 100)?;
    let mut out = json!({ "SecurityControlDefinitions": page });
    if let Some(token) = next {
        out["NextToken"] = json!(token);
    }
    Ok(out)
}
