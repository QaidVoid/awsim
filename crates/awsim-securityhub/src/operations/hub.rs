use std::collections::BTreeMap;

use awsim_core::tags::{TagOpts, validate_aws_tags};
use awsim_core::{AwsError, RequestContext};
use serde_json::{Value, json};

use crate::errors;
use crate::operations::{now_iso, opt_str};
use crate::state::{AccountState, Hub, SecurityHubState};

/// `arn:<partition>:securityhub:<region>:<account>:hub/default`.
pub fn hub_arn(ctx: &RequestContext) -> String {
    format!(
        "arn:{}:securityhub:{}:{}:hub/default",
        ctx.partition, ctx.region, ctx.account_id
    )
}

/// Refuse the call unless Security Hub is enabled for the caller.
pub fn require_hub<'a>(state: &'a AccountState, ctx: &RequestContext) -> Result<&'a Hub, AwsError> {
    state
        .hub
        .as_ref()
        .ok_or_else(|| errors::not_subscribed(&ctx.account_id))
}

/// Parse and validate a `Tags` map.
pub fn parse_tags(tags: Option<&Value>) -> Result<BTreeMap<String, String>, AwsError> {
    let Some(tags) = tags.filter(|v| !v.is_null()) else {
        return Ok(BTreeMap::new());
    };
    let map = tags
        .as_object()
        .ok_or_else(|| errors::invalid_input("Tags must be a map of strings."))?;
    validate_aws_tags(tags, &TagOpts::aws_default())
        .map_err(|e| errors::invalid_input(e.message))?;
    map.iter()
        .map(|(k, v)| {
            v.as_str()
                .map(|s| (k.clone(), s.to_string()))
                .ok_or_else(|| errors::invalid_input("Tag values must be strings."))
        })
        .collect()
}

/// `EnableSecurityHub`.
pub fn enable_security_hub(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let generator = opt_str(input, "ControlFindingGenerator").unwrap_or("SECURITY_CONTROL");
    if !matches!(generator, "SECURITY_CONTROL" | "STANDARD_CONTROL") {
        return Err(errors::invalid_input(format!(
            "Invalid ControlFindingGenerator: {generator}"
        )));
    }
    let tags = parse_tags(input.get("Tags"))?;
    let enable_defaults = input
        .get("EnableDefaultStandards")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let mut s = state.write();
    if s.hub.is_some() {
        return Err(errors::resource_conflict(format!(
            "Account {} is already subscribed to Security Hub",
            ctx.account_id
        )));
    }
    *s = AccountState {
        hub: Some(Hub {
            arn: hub_arn(ctx),
            subscribed_at: now_iso(),
            auto_enable_controls: true,
            control_finding_generator: generator.to_string(),
            tags,
        }),
        ..AccountState::default()
    };
    if enable_defaults {
        super::standards::enable_default_standards(&mut s)?;
    }
    Ok(json!({}))
}

/// `DescribeHub`.
pub fn describe_hub(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let s = state.read();
    let hub = require_hub(&s, ctx)?;
    if let Some(arn) = opt_str(input, "HubArn")
        && arn != hub.arn
    {
        return Err(errors::resource_not_found(format!("Hub {arn} not found")));
    }
    Ok(json!({
        "HubArn": hub.arn,
        "SubscribedAt": hub.subscribed_at,
        "AutoEnableControls": hub.auto_enable_controls,
        "ControlFindingGenerator": hub.control_finding_generator,
    }))
}

/// `DisableSecurityHub`. Drops the hub with its findings and standards.
pub fn disable_security_hub(
    state: &SecurityHubState,
    _input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let mut s = state.write();
    require_hub(&s, ctx)?;
    *s = AccountState::default();
    Ok(json!({}))
}
