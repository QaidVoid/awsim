#![deny(warnings)]
//! AWS Security Hub emulator.
//!
//! Covers the hub subscription, finding import, query and update, a built-in
//! sample catalog of standards and controls, and hub tags. State is
//! kept per account and Region.

mod catalog;
mod errors;
mod filters;
mod operations;
mod state;

pub use state::SecurityHubState;

use std::sync::Arc;

use async_trait::async_trait;
use awsim_core::{
    AccountRegionStore, AwsError, Protocol, RequestContext, RouteDefinition, ServiceHandler,
    restore_store, snapshot_store,
};
use serde_json::Value;
use tracing::debug;

use operations::{findings, hub, standards, tags, update};

/// Every operation this service implements, with its HTTP binding.
const ROUTES: &[(&str, &str, &str)] = &[
    ("POST", "/accounts", "EnableSecurityHub"),
    ("GET", "/accounts", "DescribeHub"),
    ("DELETE", "/accounts", "DisableSecurityHub"),
    ("POST", "/findings/import", "BatchImportFindings"),
    ("POST", "/findings", "GetFindings"),
    ("PATCH", "/findings/batchupdate", "BatchUpdateFindings"),
    ("GET", "/standards", "DescribeStandards"),
    ("POST", "/standards/get", "GetEnabledStandards"),
    ("POST", "/standards/register", "BatchEnableStandards"),
    ("POST", "/standards/deregister", "BatchDisableStandards"),
    (
        "GET",
        "/standards/controls/{StandardsSubscriptionArn+}",
        "DescribeStandardsControls",
    ),
    (
        "GET",
        "/securityControls/definitions",
        "ListSecurityControlDefinitions",
    ),
    ("POST", "/tags/{ResourceArn}", "TagResource"),
    ("DELETE", "/tags/{ResourceArn}", "UntagResource"),
    ("GET", "/tags/{ResourceArn}", "ListTagsForResource"),
];

/// The Security Hub service handler.
pub struct SecurityHubService {
    store: AccountRegionStore<SecurityHubState>,
}

impl SecurityHubService {
    /// Create a service with no account enabled.
    pub fn new() -> Self {
        Self {
            store: AccountRegionStore::new(),
        }
    }

    fn get_state(&self, ctx: &RequestContext) -> Arc<SecurityHubState> {
        self.store.get(&ctx.account_id, &ctx.region)
    }
}

impl Default for SecurityHubService {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ServiceHandler for SecurityHubService {
    fn service_name(&self) -> &str {
        "securityhub"
    }

    fn protocol(&self) -> Protocol {
        Protocol::RestJson1
    }

    fn routes(&self) -> Vec<RouteDefinition> {
        ROUTES
            .iter()
            .map(|&(method, path_pattern, operation)| RouteDefinition {
                method,
                path_pattern,
                operation,
                required_query_param: None,
            })
            .collect()
    }

    async fn handle(
        &self,
        operation: &str,
        input: Value,
        ctx: &RequestContext,
    ) -> Result<Value, AwsError> {
        debug!(operation, "Security Hub request");
        let state = self.get_state(ctx);
        let state = state.as_ref();
        match operation {
            "EnableSecurityHub" => hub::enable_security_hub(state, &input, ctx),
            "DescribeHub" => hub::describe_hub(state, &input, ctx),
            "DisableSecurityHub" => hub::disable_security_hub(state, &input, ctx),
            "BatchImportFindings" => findings::batch_import_findings(state, &input, ctx),
            "GetFindings" => findings::get_findings(state, &input, ctx),
            "BatchUpdateFindings" => update::batch_update_findings(state, &input, ctx),
            "DescribeStandards" => standards::describe_standards(state, &input, ctx),
            "GetEnabledStandards" => standards::get_enabled_standards(state, &input, ctx),
            "BatchEnableStandards" => standards::batch_enable_standards(state, &input, ctx),
            "BatchDisableStandards" => standards::batch_disable_standards(state, &input, ctx),
            "DescribeStandardsControls" => {
                standards::describe_standards_controls(state, &input, ctx)
            }
            "ListSecurityControlDefinitions" => {
                standards::list_security_control_definitions(state, &input, ctx)
            }
            "TagResource" => tags::tag_resource(state, &input, ctx),
            "UntagResource" => tags::untag_resource(state, &input, ctx),
            "ListTagsForResource" => tags::list_tags_for_resource(state, &input, ctx),
            _ => Err(AwsError::unknown_operation(operation)),
        }
    }

    fn snapshot(&self) -> Option<Vec<u8>> {
        snapshot_store(&self.store)
    }

    fn restore(&self, data: &[u8]) -> Result<(), String> {
        restore_store(&self.store, data)
    }

    fn iam_action(&self, operation: &str) -> Option<String> {
        ROUTES
            .iter()
            .any(|&(_, _, op)| op == operation)
            .then(|| format!("securityhub:{operation}"))
    }

    fn iam_resource(&self, operation: &str, input: &Value, ctx: &RequestContext) -> Option<String> {
        match operation {
            "ListSecurityControlDefinitions" => Some("*".to_string()),
            "TagResource" | "UntagResource" | "ListTagsForResource" => input
                .get("ResourceArn")
                .and_then(Value::as_str)
                .map(str::to_string),
            _ => Some(hub::hub_arn(ctx)),
        }
    }

    /// `BatchImportFindings` authorizes against each product it writes
    /// to; everything else is the single action and resource pair.
    fn iam_checks(
        &self,
        operation: &str,
        input: &Value,
        ctx: &RequestContext,
    ) -> Vec<(String, String)> {
        let Some(action) = self.iam_action(operation) else {
            return Vec::new();
        };
        if operation != "BatchImportFindings" {
            return self
                .iam_resource(operation, input, ctx)
                .map(|r| vec![(action, r)])
                .unwrap_or_default();
        }
        let mut products: Vec<String> = input
            .get("Findings")
            .and_then(Value::as_array)
            .map(|fs| {
                fs.iter()
                    .filter_map(|f| f.get("ProductArn").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        products.sort();
        products.dedup();
        if products.is_empty() {
            products.push(format!(
                "arn:{}:securityhub:{}:{}:product/{}/default",
                ctx.partition, ctx.region, ctx.account_id, ctx.account_id
            ));
        }
        products.into_iter().map(|p| (action.clone(), p)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn ctx_for(account: &str) -> RequestContext {
        RequestContext::new_with_account("securityhub", "us-east-1", account)
    }

    pub(crate) async fn enabled(account: &str) -> (SecurityHubService, RequestContext) {
        let svc = SecurityHubService::new();
        let ctx = ctx_for(account);
        svc.handle("EnableSecurityHub", json!({}), &ctx)
            .await
            .expect("enable");
        (svc, ctx)
    }

    #[tokio::test]
    async fn operations_refuse_until_hub_is_enabled() {
        let svc = SecurityHubService::new();
        let ctx = ctx_for("111111111111");
        for op in [
            "DescribeHub",
            "DisableSecurityHub",
            "DescribeStandards",
            "GetEnabledStandards",
            "ListSecurityControlDefinitions",
        ] {
            let err = svc.handle(op, json!({}), &ctx).await.unwrap_err();
            assert_eq!(err.code, "InvalidAccessException", "{op}");
            assert_eq!(err.status.as_u16(), 401, "{op}");
        }
    }

    #[tokio::test]
    async fn enable_twice_conflicts_and_disable_resets() {
        let (svc, ctx) = enabled("111111111111").await;
        let err = svc
            .handle("EnableSecurityHub", json!({}), &ctx)
            .await
            .unwrap_err();
        assert_eq!(err.code, "ResourceConflictException");

        let hub = svc.handle("DescribeHub", json!({}), &ctx).await.unwrap();
        assert_eq!(
            hub["HubArn"],
            json!("arn:aws:securityhub:us-east-1:111111111111:hub/default")
        );
        assert_eq!(hub["ControlFindingGenerator"], json!("SECURITY_CONTROL"));

        svc.handle("DisableSecurityHub", json!({}), &ctx)
            .await
            .unwrap();
        let err = svc
            .handle("DescribeHub", json!({}), &ctx)
            .await
            .unwrap_err();
        assert_eq!(err.code, "InvalidAccessException");
    }

    #[tokio::test]
    async fn default_standards_are_enabled_unless_declined() {
        let (svc, ctx) = enabled("111111111111").await;
        let out = svc
            .handle("GetEnabledStandards", json!({}), &ctx)
            .await
            .unwrap();
        let arns: Vec<&str> = out["StandardsSubscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["StandardsArn"].as_str().unwrap())
            .collect();
        assert_eq!(
            arns,
            vec![
                "arn:aws:securityhub:us-east-1::standards/aws-foundational-security-best-practices/v/1.0.0",
                "arn:aws:securityhub:us-east-1::standards/cis-aws-foundations-benchmark/v/1.4.0",
            ]
        );

        let svc = SecurityHubService::new();
        svc.handle(
            "EnableSecurityHub",
            json!({ "EnableDefaultStandards": false }),
            &ctx,
        )
        .await
        .unwrap();
        let out = svc
            .handle("GetEnabledStandards", json!({}), &ctx)
            .await
            .unwrap();
        assert_eq!(out["StandardsSubscriptions"], json!([]));
    }

    #[tokio::test]
    async fn enable_and_disable_a_standard() {
        let (svc, ctx) = enabled("111111111111").await;
        let nist = "arn:aws:securityhub:us-east-1::standards/nist-800-53/v/5.0.0";
        let out = svc
            .handle(
                "BatchEnableStandards",
                json!({ "StandardsSubscriptionRequests": [{ "StandardsArn": nist }] }),
                &ctx,
            )
            .await
            .unwrap();
        let sub = &out["StandardsSubscriptions"][0];
        assert_eq!(
            sub["StandardsSubscriptionArn"],
            json!("arn:aws:securityhub:us-east-1:111111111111:subscription/nist-800-53/v/5.0.0")
        );
        assert_eq!(sub["StandardsStatus"], json!("READY"));

        let err = svc
            .handle(
                "BatchEnableStandards",
                json!({ "StandardsSubscriptionRequests": [{ "StandardsArn": "arn:aws:securityhub:us-east-1::standards/nope/v/1" }] }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "InvalidInputException");

        let out = svc
            .handle(
                "BatchDisableStandards",
                json!({ "StandardsSubscriptionArns": [sub["StandardsSubscriptionArn"]] }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(
            out["StandardsSubscriptions"][0]["StandardsStatus"],
            json!("DELETING")
        );
        let out = svc
            .handle("GetEnabledStandards", json!({}), &ctx)
            .await
            .unwrap();
        assert_eq!(out["StandardsSubscriptions"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn control_definitions_page_by_standard() {
        let (svc, ctx) = enabled("111111111111").await;
        let fsbp = "arn:aws:securityhub:us-east-1::standards/aws-foundational-security-best-practices/v/1.0.0";
        let mut ids = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut input = json!({ "StandardsArn": fsbp, "MaxResults": "10" });
            if let Some(t) = &token {
                input["NextToken"] = json!(t);
            }
            let out = svc
                .handle("ListSecurityControlDefinitions", input, &ctx)
                .await
                .unwrap();
            let page = out["SecurityControlDefinitions"].as_array().unwrap();
            assert!(page.len() <= 10);
            ids.extend(page.iter().map(|d| d["SecurityControlId"].clone()));
            match out.get("NextToken").and_then(Value::as_str) {
                Some(t) => token = Some(t.to_string()),
                None => break,
            }
        }
        let catalog = catalog::catalog().unwrap();
        let standard = catalog
            .standard_by_path("aws-foundational-security-best-practices/v/1.0.0")
            .unwrap();
        assert_eq!(ids.len(), catalog.controls_of(standard).count());

        let err = svc
            .handle(
                "ListSecurityControlDefinitions",
                json!({ "MaxResults": 101 }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "InvalidInputException");
    }

    #[tokio::test]
    async fn hub_tags_round_trip() {
        let svc = SecurityHubService::new();
        let mut ctx = ctx_for("111111111111");
        svc.handle(
            "EnableSecurityHub",
            json!({ "Tags": { "team": "sec" } }),
            &ctx,
        )
        .await
        .unwrap();
        let arn = "arn:aws:securityhub:us-east-1:111111111111:hub/default";
        svc.handle(
            "TagResource",
            json!({ "ResourceArn": arn, "Tags": { "env": "dev", "tier": "1" } }),
            &ctx,
        )
        .await
        .unwrap();
        ctx.uri = "/tags/x?tagKeys=env&tagKeys=tier".to_string();
        svc.handle(
            "UntagResource",
            json!({ "ResourceArn": arn, "TagKeys": "env" }),
            &ctx,
        )
        .await
        .unwrap();
        let out = svc
            .handle("ListTagsForResource", json!({ "ResourceArn": arn }), &ctx)
            .await
            .unwrap();
        assert_eq!(out["Tags"], json!({ "team": "sec" }));

        let err = svc
            .handle(
                "ListTagsForResource",
                json!({ "ResourceArn": "arn:aws:securityhub:us-east-1:222222222222:hub/default" }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "ResourceNotFoundException");
    }

    #[tokio::test]
    async fn iam_mapping_uses_service_actions() {
        let svc = SecurityHubService::new();
        let ctx = ctx_for("111111111111");
        assert_eq!(
            svc.iam_action("DescribeHub").as_deref(),
            Some("securityhub:DescribeHub")
        );
        assert_eq!(svc.iam_action("Bogus"), None);
        assert_eq!(
            svc.iam_resource("GetEnabledStandards", &json!({}), &ctx)
                .as_deref(),
            Some("arn:aws:securityhub:us-east-1:111111111111:hub/default")
        );
        assert_eq!(
            svc.iam_resource("ListSecurityControlDefinitions", &json!({}), &ctx)
                .as_deref(),
            Some("*")
        );
    }
}
