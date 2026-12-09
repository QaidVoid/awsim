use std::collections::BTreeSet;

use awsim_core::{AwsError, RequestContext};
use serde_json::{Map, Value, json};

use crate::errors;
use crate::operations::findings::{
    Failure, check_enum, check_ratio, check_severity, check_types, complete_severity, label_for,
    normalized_for,
};
use crate::operations::hub::require_hub;
use crate::operations::now_iso;
use crate::state::{SecurityHubState, finding_key};

const UPDATE_FIELDS: &[&str] = &[
    "Note",
    "Severity",
    "VerificationState",
    "Confidence",
    "Criticality",
    "Types",
    "UserDefinedFields",
    "Workflow",
    "RelatedFindings",
];

fn reject((_, message): Failure) -> AwsError {
    let detail = message
        .strip_prefix("Finding does not adhere to Amazon Finding Format. ")
        .unwrap_or(&message);
    errors::invalid_input(detail.replace("data.", ""))
}

fn present<'a>(input: &'a Value, name: &str) -> Option<&'a Value> {
    input.get(name).filter(|v| !v.is_null())
}

/// Validate every update member before touching any finding.
fn validate(input: &Value) -> Result<(), AwsError> {
    if !UPDATE_FIELDS.iter().any(|f| present(input, f).is_some()) {
        return Err(errors::invalid_input(
            "At least one finding attribute to update is required.",
        ));
    }
    if let Some(note) = present(input, "Note") {
        let text = note.get("Text").and_then(Value::as_str);
        let by = note.get("UpdatedBy").and_then(Value::as_str);
        match (text, by) {
            (Some(t), Some(b)) if !t.is_empty() && !b.is_empty() => {
                if t.chars().count() > 512 {
                    return Err(errors::invalid_input(
                        "Note.Text should NOT be longer than 512 characters.",
                    ));
                }
            }
            _ => {
                return Err(errors::invalid_input(
                    "Note requires both Text and UpdatedBy.",
                ));
            }
        }
    }
    check_severity(present(input, "Severity"), "Severity").map_err(reject)?;
    check_enum(
        present(input, "VerificationState"),
        "VerificationState",
        &[
            "UNKNOWN",
            "TRUE_POSITIVE",
            "FALSE_POSITIVE",
            "BENIGN_POSITIVE",
        ],
    )
    .map_err(reject)?;
    check_ratio(present(input, "Confidence"), "Confidence").map_err(reject)?;
    check_ratio(present(input, "Criticality"), "Criticality").map_err(reject)?;
    check_types(present(input, "Types"), "Types").map_err(reject)?;
    check_enum(
        present(input, "Workflow").and_then(|w| w.get("Status")),
        "Workflow.Status",
        &["NEW", "NOTIFIED", "RESOLVED", "SUPPRESSED"],
    )
    .map_err(reject)?;
    if let Some(fields) = present(input, "UserDefinedFields") {
        let ok = fields
            .as_object()
            .is_some_and(|m| m.len() <= 50 && m.values().all(Value::is_string));
        if !ok {
            return Err(errors::invalid_input(
                "UserDefinedFields should be a map of at most 50 strings.",
            ));
        }
    }
    if let Some(related) = present(input, "RelatedFindings") {
        let ok = related.as_array().is_some_and(|a| {
            a.len() <= 10
                && a.iter().all(|r| {
                    r.get("ProductArn").is_some_and(Value::is_string)
                        && r.get("Id").is_some_and(Value::is_string)
                })
        });
        if !ok {
            return Err(errors::invalid_input(
                "RelatedFindings should hold at most 10 items, each with ProductArn and Id.",
            ));
        }
    }
    Ok(())
}

/// Apply the update members to one finding. Returns the provider
/// fields the customer has now taken over.
fn apply(f: &mut Map<String, Value>, input: &Value, now: &str) -> Vec<&'static str> {
    let mut owned = Vec::new();
    if let Some(note) = present(input, "Note") {
        f.insert(
            "Note".into(),
            json!({
                "Text": note.get("Text"),
                "UpdatedBy": note.get("UpdatedBy"),
                "UpdatedAt": now,
            }),
        );
    }
    if let Some(update) = present(input, "Severity").and_then(Value::as_object) {
        let mut sev = f
            .get("Severity")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(product) = update.get("Product") {
            sev.insert("Product".into(), product.clone());
        }
        let label = update.get("Label").and_then(Value::as_str);
        let normalized = update.get("Normalized").and_then(Value::as_i64);
        match (label, normalized) {
            (Some(l), n) => {
                sev.insert("Label".into(), json!(l));
                let n = n.or_else(|| normalized_for(l));
                sev.insert("Normalized".into(), json!(n));
            }
            (None, Some(n)) => {
                sev.insert("Normalized".into(), json!(n));
                sev.insert("Label".into(), json!(label_for(n)));
            }
            (None, None) => {}
        }
        complete_severity(&mut sev);
        f.insert("Severity".into(), Value::Object(sev));
        owned.push("Severity");
    }
    for (name, provider) in [
        ("Confidence", true),
        ("Criticality", true),
        ("Types", true),
        ("RelatedFindings", true),
        ("VerificationState", false),
    ] {
        if let Some(v) = present(input, name) {
            f.insert(name.into(), v.clone());
            if provider {
                owned.push(name);
            }
        }
    }
    if let Some(fields) = present(input, "UserDefinedFields").and_then(Value::as_object) {
        let mut merged = f
            .get("UserDefinedFields")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        merged.extend(fields.clone());
        f.insert("UserDefinedFields".into(), Value::Object(merged));
    }
    if let Some(status) = present(input, "Workflow").and_then(|w| w.get("Status")) {
        f.insert("Workflow".into(), json!({ "Status": status }));
    }
    f.insert("ProcessedAt".into(), json!(now));
    owned
}

/// `BatchUpdateFindings`. As in AWS, the update leaves `UpdatedAt` alone.
pub fn batch_update_findings(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let identifiers = input
        .get("FindingIdentifiers")
        .and_then(Value::as_array)
        .ok_or_else(|| errors::invalid_input("FindingIdentifiers is required."))?;
    if identifiers.is_empty() || identifiers.len() > 100 {
        return Err(errors::invalid_input(
            "FindingIdentifiers must contain between 1 and 100 identifiers.",
        ));
    }
    let mut ids = Vec::with_capacity(identifiers.len());
    for ident in identifiers {
        let id = ident.get("Id").and_then(Value::as_str);
        let product = ident.get("ProductArn").and_then(Value::as_str);
        match (id, product) {
            (Some(id), Some(product)) if !id.is_empty() && !product.is_empty() => {
                ids.push((id, product));
            }
            _ => {
                return Err(errors::invalid_input(
                    "Each finding identifier requires Id and ProductArn.",
                ));
            }
        }
    }
    validate(input)?;

    let now = now_iso();
    let mut s = state.write();
    require_hub(&s, ctx)?;
    let mut processed = Vec::new();
    let mut unprocessed = Vec::new();
    let mut seen = BTreeSet::new();
    for (id, product) in ids {
        let identifier = json!({ "Id": id, "ProductArn": product });
        let key = finding_key(product, id);
        if !seen.insert(key.clone()) {
            unprocessed.push(json!({
                "FindingIdentifier": identifier,
                "ErrorCode": "DuplicatedFindingIdentifier",
                "ErrorMessage": "Duplicated finding identifier in the request.",
            }));
            continue;
        }
        match s.findings.get_mut(&key) {
            Some(stored) => {
                let owned = apply(&mut stored.finding, input, &now);
                stored
                    .customer_updated
                    .extend(owned.into_iter().map(str::to_string));
                processed.push(identifier);
            }
            None => unprocessed.push(json!({
                "FindingIdentifier": identifier,
                "ErrorCode": "FindingNotFound",
                "ErrorMessage": "Finding Not Found",
            })),
        }
    }
    Ok(json!({
        "ProcessedFindings": processed,
        "UnprocessedFindings": unprocessed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SecurityHubService;
    use awsim_core::ServiceHandler;

    const ACCOUNT: &str = "111111111111";

    fn product() -> String {
        format!("arn:aws:securityhub:us-east-1:{ACCOUNT}:product/{ACCOUNT}/default")
    }

    fn sample(id: &str, updated_at: &str) -> Value {
        json!({
            "SchemaVersion": "2018-10-08",
            "Id": id,
            "ProductArn": product(),
            "GeneratorId": "app-scanner",
            "AwsAccountId": ACCOUNT,
            "Types": ["Software and Configuration Checks"],
            "CreatedAt": "2026-01-01T00:00:00Z",
            "UpdatedAt": updated_at,
            "FindingProviderFields": { "Severity": { "Label": "LOW" } },
            "Title": "t",
            "Description": "d",
            "Resources": [{ "Type": "Other", "Id": "app-resource" }],
        })
    }

    async fn setup() -> (SecurityHubService, RequestContext) {
        let svc = SecurityHubService::new();
        let ctx = RequestContext::new_with_account("securityhub", "us-east-1", ACCOUNT);
        svc.handle("EnableSecurityHub", json!({}), &ctx)
            .await
            .unwrap();
        svc.handle(
            "BatchImportFindings",
            json!({ "Findings": [sample("f-1", "2026-01-01T00:00:00Z")] }),
            &ctx,
        )
        .await
        .unwrap();
        (svc, ctx)
    }

    async fn finding(svc: &SecurityHubService, ctx: &RequestContext) -> Value {
        svc.handle("GetFindings", json!({}), ctx).await.unwrap()["Findings"][0].clone()
    }

    #[tokio::test]
    async fn update_sets_customer_fields_and_keeps_updated_at() {
        let (svc, ctx) = setup().await;
        let out = svc
            .handle(
                "BatchUpdateFindings",
                json!({
                    "FindingIdentifiers": [{ "Id": "f-1", "ProductArn": product() }],
                    "Workflow": { "Status": "SUPPRESSED" },
                    "Note": { "Text": "accepted risk", "UpdatedBy": "app-admin" },
                    "Severity": { "Label": "CRITICAL" },
                    "VerificationState": "BENIGN_POSITIVE",
                    "Confidence": 80,
                    "UserDefinedFields": { "ticket": "APP-1" },
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out["ProcessedFindings"].as_array().unwrap().len(), 1);
        assert_eq!(out["UnprocessedFindings"], json!([]));

        let f = finding(&svc, &ctx).await;
        assert_eq!(f["Workflow"]["Status"], json!("SUPPRESSED"));
        assert_eq!(f["Note"]["Text"], json!("accepted risk"));
        assert!(f["Note"]["UpdatedAt"].is_string());
        assert_eq!(f["Severity"]["Label"], json!("CRITICAL"));
        assert_eq!(f["Severity"]["Normalized"], json!(90));
        assert_eq!(f["UpdatedAt"], json!("2026-01-01T00:00:00Z"));
    }

    #[tokio::test]
    async fn reimport_does_not_overwrite_batch_updates() {
        let (svc, ctx) = setup().await;
        svc.handle(
            "BatchUpdateFindings",
            json!({
                "FindingIdentifiers": [{ "Id": "f-1", "ProductArn": product() }],
                "Workflow": { "Status": "NOTIFIED" },
                "Severity": { "Label": "CRITICAL" },
                "UserDefinedFields": { "ticket": "APP-1" },
            }),
            &ctx,
        )
        .await
        .unwrap();

        let mut again = sample("f-1", "2026-02-01T00:00:00Z");
        again["FindingProviderFields"] =
            json!({ "Severity": { "Label": "MEDIUM" }, "Confidence": 10 });
        again["UserDefinedFields"] = json!({ "ticket": "overwritten" });
        svc.handle("BatchImportFindings", json!({ "Findings": [again] }), &ctx)
            .await
            .unwrap();

        let f = finding(&svc, &ctx).await;
        assert_eq!(f["Workflow"]["Status"], json!("NOTIFIED"));
        assert_eq!(f["Severity"]["Label"], json!("CRITICAL"));
        assert_eq!(
            f["FindingProviderFields"]["Severity"]["Label"],
            json!("MEDIUM")
        );
        assert_eq!(f["Confidence"], json!(10));
        assert_eq!(f["UserDefinedFields"], json!({ "ticket": "APP-1" }));
        assert_eq!(f["UpdatedAt"], json!("2026-02-01T00:00:00Z"));
    }

    #[tokio::test]
    async fn unknown_and_duplicate_identifiers_are_unprocessed() {
        let (svc, ctx) = setup().await;
        let out = svc
            .handle(
                "BatchUpdateFindings",
                json!({
                    "FindingIdentifiers": [
                        { "Id": "f-1", "ProductArn": product() },
                        { "Id": "f-1", "ProductArn": product() },
                        { "Id": "missing", "ProductArn": product() },
                    ],
                    "Workflow": { "Status": "RESOLVED" },
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out["ProcessedFindings"].as_array().unwrap().len(), 1);
        let codes: Vec<&str> = out["UnprocessedFindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["ErrorCode"].as_str().unwrap())
            .collect();
        assert_eq!(
            codes,
            vec!["DuplicatedFindingIdentifier", "FindingNotFound"]
        );
        assert_eq!(
            out["UnprocessedFindings"][1]["FindingIdentifier"]["Id"],
            json!("missing")
        );
    }

    #[tokio::test]
    async fn invalid_updates_are_refused() {
        let (svc, ctx) = setup().await;
        let ident = json!([{ "Id": "f-1", "ProductArn": product() }]);
        for bad in [
            json!({ "FindingIdentifiers": ident }),
            json!({ "FindingIdentifiers": ident, "Note": { "Text": "only text" } }),
            json!({ "FindingIdentifiers": ident, "Workflow": { "Status": "DONE" } }),
            json!({ "FindingIdentifiers": ident, "Severity": { "Label": "SEVERE" } }),
            json!({ "FindingIdentifiers": ident, "Confidence": 101 }),
            json!({ "FindingIdentifiers": [], "Workflow": { "Status": "NEW" } }),
        ] {
            let err = svc
                .handle("BatchUpdateFindings", bad.clone(), &ctx)
                .await
                .unwrap_err();
            assert_eq!(err.code, "InvalidInputException", "{bad}");
        }
    }
}
