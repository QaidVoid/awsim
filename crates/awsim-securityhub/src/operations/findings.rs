use std::cmp::Ordering;

use awsim_core::{AwsError, RequestContext, decode_token, encode_token};
use serde_json::{Map, Value, json};

use crate::errors;
use crate::filters::{FindingFilter, Sort, SortValue, parse_time};
use crate::operations::hub::require_hub;
use crate::operations::{max_results, now_iso, opt_str};
use crate::state::{SecurityHubState, StoredFinding, finding_key};

/// Top-level fields a finding provider supplies through
/// `FindingProviderFields` and customers change with `BatchUpdateFindings`.
pub const PROVIDER_FIELDS: &[&str] = &[
    "Confidence",
    "Criticality",
    "RelatedFindings",
    "Severity",
    "Types",
];

/// Fields `BatchImportFindings` never changes once a finding exists.
const CUSTOMER_FIELDS: &[&str] = &[
    "Note",
    "UserDefinedFields",
    "VerificationState",
    "Workflow",
    "WorkflowState",
];

const SCHEMA_VERSION: &str = "2018-10-08";
const MAX_FINDING_BYTES: usize = 240 * 1024;
const TYPE_NAMESPACES: &[&str] = &[
    "Software and Configuration Checks",
    "TTPs",
    "Effects",
    "Unusual Behaviors",
    "Sensitive Data Identifications",
];

/// A per-finding failure: `(ErrorCode, ErrorMessage)`.
pub(crate) type Failure = (&'static str, String);

fn asff(detail: impl AsRef<str>) -> Failure {
    (
        "InvalidInput",
        format!(
            "Finding does not adhere to Amazon Finding Format. {}",
            detail.as_ref()
        ),
    )
}

/// The `(CompanyName, ProductName)` of a product the caller may import
/// into: its own default product, or (an emulator allowance) the
/// AWS-owned Security Hub product, so tests can stand in for control
/// findings.
fn product_names(ctx: &RequestContext, product_arn: &str) -> Option<(&'static str, &'static str)> {
    let own_default = format!(
        "arn:{}:securityhub:{}:{}:product/{}/default",
        ctx.partition, ctx.region, ctx.account_id, ctx.account_id
    );
    let security_hub = format!(
        "arn:{}:securityhub:{}::product/aws/securityhub",
        ctx.partition, ctx.region
    );
    if product_arn == own_default {
        Some(("Personal", "Default"))
    } else if product_arn == security_hub {
        Some(("AWS", "Security Hub"))
    } else {
        None
    }
}

/// The label Security Hub derives from a normalized score.
pub fn label_for(normalized: i64) -> &'static str {
    match normalized {
        0 => "INFORMATIONAL",
        1..=39 => "LOW",
        40..=69 => "MEDIUM",
        70..=89 => "HIGH",
        _ => "CRITICAL",
    }
}

/// The normalized score Security Hub derives from a label.
pub fn normalized_for(label: &str) -> Option<i64> {
    match label {
        "INFORMATIONAL" => Some(0),
        "LOW" => Some(1),
        "MEDIUM" => Some(40),
        "HIGH" => Some(70),
        "CRITICAL" => Some(90),
        _ => None,
    }
}

/// Fill in whichever of `Label` and `Normalized` is missing.
pub fn complete_severity(severity: &mut Map<String, Value>) {
    let label = severity.get("Label").and_then(Value::as_str);
    let normalized = severity.get("Normalized").and_then(Value::as_i64);
    match (label, normalized) {
        (Some(l), None) => {
            if let Some(n) = normalized_for(l) {
                severity.insert("Normalized".into(), json!(n));
            }
        }
        (None, Some(n)) => {
            severity.insert("Label".into(), json!(label_for(n)));
        }
        _ => {}
    }
}

fn required_str<'a>(f: &'a Map<String, Value>, name: &str) -> Result<&'a str, Failure> {
    match f.get(name) {
        None | Some(Value::Null) => Err(asff(format!(
            "data should have required property '{name}'."
        ))),
        Some(Value::String(s)) if !s.is_empty() => Ok(s),
        Some(_) => Err(asff(format!("data.{name} should be a non-empty string."))),
    }
}

fn check_len(f: &Map<String, Value>, name: &str, max: usize) -> Result<(), Failure> {
    match f.get(name).and_then(Value::as_str) {
        Some(s) if s.chars().count() > max => Err(asff(format!(
            "data.{name} should NOT be longer than {max} characters."
        ))),
        _ => Ok(()),
    }
}

fn check_time(f: &Map<String, Value>, name: &str) -> Result<(), Failure> {
    match f.get(name) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) if parse_time(s).is_some() => Ok(()),
        Some(_) => Err(asff(format!(
            "data.{name} should match format \"date-time\"."
        ))),
    }
}

pub(crate) fn check_enum(v: Option<&Value>, path: &str, allowed: &[&str]) -> Result<(), Failure> {
    match v {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) if allowed.contains(&s.as_str()) => Ok(()),
        Some(_) => Err(asff(format!(
            "data.{path} should be equal to one of the allowed values: {}.",
            allowed.join(", ")
        ))),
    }
}

pub(crate) fn check_ratio(v: Option<&Value>, path: &str) -> Result<(), Failure> {
    match v {
        None | Some(Value::Null) => Ok(()),
        Some(n) if n.as_i64().is_some_and(|n| (0..=100).contains(&n)) => Ok(()),
        Some(_) => Err(asff(format!(
            "data.{path} should be an integer between 0 and 100."
        ))),
    }
}

pub(crate) fn check_types(v: Option<&Value>, path: &str) -> Result<(), Failure> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let list = v
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 50)
        .ok_or_else(|| asff(format!("data.{path} should have between 1 and 50 items.")))?;
    for t in list {
        let t = t
            .as_str()
            .ok_or_else(|| asff(format!("data.{path} should hold strings.")))?;
        let parts: Vec<&str> = t.split('/').collect();
        if parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
            return Err(asff(format!(
                "data.{path} entry '{t}' should be namespace/category/classifier."
            )));
        }
        if !TYPE_NAMESPACES.contains(&parts[0]) {
            return Err(asff(format!(
                "data.{path} entry '{t}' uses an unknown namespace."
            )));
        }
    }
    Ok(())
}

pub(crate) fn check_severity(v: Option<&Value>, path: &str) -> Result<(), Failure> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let obj = v
        .as_object()
        .ok_or_else(|| asff(format!("data.{path} should be an object.")))?;
    check_enum(
        obj.get("Label"),
        &format!("{path}.Label"),
        &["INFORMATIONAL", "LOW", "MEDIUM", "HIGH", "CRITICAL"],
    )?;
    check_ratio(obj.get("Normalized"), &format!("{path}.Normalized"))
}

/// Validate a finding against the ASFF rules Security Hub enforces.
fn validate(f: &Map<String, Value>, ctx: &RequestContext) -> Result<(), Failure> {
    for name in [
        "AwsAccountId",
        "CreatedAt",
        "Description",
        "GeneratorId",
        "Id",
        "ProductArn",
        "SchemaVersion",
        "Title",
        "UpdatedAt",
    ] {
        required_str(f, name)?;
    }
    let fpf = f.get("FindingProviderFields").filter(|v| !v.is_null());
    if let Some(fpf) = fpf
        && !fpf.is_object()
    {
        return Err(asff("data.FindingProviderFields should be an object."));
    }
    let fpf_member = |name: &str| fpf.and_then(|p| p.get(name)).filter(|v| !v.is_null());
    let resources = f
        .get("Resources")
        .ok_or_else(|| asff("data should have required property 'Resources'."))?
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 32)
        .ok_or_else(|| asff("data.Resources should have between 1 and 32 items."))?;
    for (i, r) in resources.iter().enumerate() {
        for member in ["Type", "Id"] {
            if !r
                .get(member)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                return Err(asff(format!(
                    "data.Resources[{i}] should have required property '{member}'."
                )));
            }
        }
    }
    if f.get("Types").is_none_or(Value::is_null) && fpf_member("Types").is_none() {
        return Err(asff("data should have required property 'Types'."));
    }
    let has_severity = f
        .get("Severity")
        .is_some_and(|s| s.get("Label").is_some() || s.get("Normalized").is_some())
        || fpf_member("Severity").is_some_and(|s| s.get("Label").is_some());
    if !has_severity {
        return Err(asff("data should have required property 'Severity'."));
    }

    if f.get("SchemaVersion").and_then(Value::as_str) != Some(SCHEMA_VERSION) {
        return Err(asff(format!(
            "data.SchemaVersion should be equal to {SCHEMA_VERSION}."
        )));
    }
    check_len(f, "Id", 512)?;
    check_len(f, "GeneratorId", 512)?;
    check_len(f, "Title", 256)?;
    check_len(f, "Description", 1024)?;
    for name in [
        "CreatedAt",
        "UpdatedAt",
        "FirstObservedAt",
        "LastObservedAt",
    ] {
        check_time(f, name)?;
    }
    check_types(f.get("Types"), "Types")?;
    check_types(fpf_member("Types"), "FindingProviderFields.Types")?;
    check_severity(f.get("Severity"), "Severity")?;
    check_severity(fpf_member("Severity"), "FindingProviderFields.Severity")?;
    for name in ["Confidence", "Criticality"] {
        check_ratio(f.get(name), name)?;
        check_ratio(fpf_member(name), &format!("FindingProviderFields.{name}"))?;
    }
    check_enum(f.get("RecordState"), "RecordState", &["ACTIVE", "ARCHIVED"])?;
    check_enum(
        f.get("Workflow").and_then(|w| w.get("Status")),
        "Workflow.Status",
        &["NEW", "NOTIFIED", "RESOLVED", "SUPPRESSED"],
    )?;
    check_enum(
        f.get("Compliance").and_then(|c| c.get("Status")),
        "Compliance.Status",
        &["PASSED", "WARNING", "FAILED", "NOT_AVAILABLE"],
    )?;
    check_enum(
        f.get("VerificationState"),
        "VerificationState",
        &[
            "UNKNOWN",
            "TRUE_POSITIVE",
            "FALSE_POSITIVE",
            "BENIGN_POSITIVE",
        ],
    )?;
    for name in ["ProductFields", "UserDefinedFields"] {
        if let Some(map) = f.get(name).filter(|v| !v.is_null()) {
            let ok = map
                .as_object()
                .is_some_and(|m| m.len() <= 50 && m.values().all(Value::is_string));
            if !ok {
                return Err(asff(format!(
                    "data.{name} should be a map of at most 50 strings."
                )));
            }
        }
    }
    if let Some(note) = f.get("Note").filter(|v| !v.is_null()) {
        for member in ["Text", "UpdatedBy", "UpdatedAt"] {
            if !note.get(member).is_some_and(Value::is_string) {
                return Err(asff(format!(
                    "data.Note should have required property '{member}'."
                )));
            }
        }
    }
    if serde_json::to_vec(f).map_or(0, |b| b.len()) > MAX_FINDING_BYTES {
        return Err((
            "FindingSizeExceeded",
            "Finding size exceeds the 240 KB limit.".to_string(),
        ));
    }

    let account = required_str(f, "AwsAccountId")?;
    if account != ctx.account_id {
        return Err((
            "AccessDeniedException",
            format!(
                "Account {} is not authorized to import findings for account {account}.",
                ctx.account_id
            ),
        ));
    }
    let product = required_str(f, "ProductArn")?;
    if product_names(ctx, product).is_none() {
        return Err((
            "AccessDeniedException",
            format!(
                "Account {} is not authorized to import findings for product {product}.",
                ctx.account_id
            ),
        ));
    }
    Ok(())
}

/// The provider-supplied form of a top-level field, as it is kept
/// under `FindingProviderFields`.
fn provider_form(name: &str, top: &Value) -> Value {
    if name != "Severity" {
        return top.clone();
    }
    let mut out = Map::new();
    for member in ["Label", "Original"] {
        if let Some(v) = top.get(member) {
            out.insert(member.into(), v.clone());
        }
    }
    if !out.contains_key("Label")
        && let Some(n) = top.get("Normalized").and_then(Value::as_i64)
    {
        out.insert("Label".into(), json!(label_for(n)));
    }
    Value::Object(out)
}

/// The top-level form of a provider-supplied field.
fn top_form(name: &str, provided: &Value, input_top: Option<&Value>) -> Value {
    if name != "Severity" {
        return provided.clone();
    }
    let mut sev = provided.as_object().cloned().unwrap_or_default();
    if let Some(product) = input_top.and_then(|t| t.get("Product")) {
        sev.insert("Product".into(), product.clone());
    }
    complete_severity(&mut sev);
    Value::Object(sev)
}

/// Turn a validated input finding into the stored finding, merging it
/// with the existing one when this is a re-import.
fn build(
    mut f: Map<String, Value>,
    existing: Option<&StoredFinding>,
    ctx: &RequestContext,
    now: &str,
) -> StoredFinding {
    let input_fpf = f
        .remove("FindingProviderFields")
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut fpf = Map::new();
    for name in PROVIDER_FIELDS {
        let input_top = f.get(*name).filter(|v| !v.is_null()).cloned();
        let provided = input_fpf
            .get(*name)
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| input_top.as_ref().map(|t| provider_form(name, t)));
        if let Some(p) = &provided {
            fpf.insert((*name).to_string(), p.clone());
        }
        let customer_owned = existing.is_some_and(|e| e.customer_updated.contains(*name));
        let top = if customer_owned {
            existing.and_then(|e| e.finding.get(*name).cloned())
        } else if let Some(p) = input_fpf.get(*name).filter(|v| !v.is_null()) {
            Some(top_form(name, p, input_top.as_ref()))
        } else {
            input_top.map(|mut t| {
                if *name == "Severity"
                    && let Some(sev) = t.as_object_mut()
                {
                    complete_severity(sev);
                }
                t
            })
        };
        match top {
            Some(v) => f.insert((*name).to_string(), v),
            None => f.remove(*name),
        };
    }
    f.insert("FindingProviderFields".into(), Value::Object(fpf));

    let product_arn = f
        .get("ProductArn")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let id = f
        .get("Id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (company, product) = product_names(ctx, &product_arn).unwrap_or(("Personal", "Default"));
    f.insert("ProductName".into(), json!(product));
    f.insert("CompanyName".into(), json!(company));
    f.insert("Region".into(), json!(ctx.region));
    f.insert("ProcessedAt".into(), json!(now));
    let mut product_fields = f
        .get("ProductFields")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    product_fields.insert(
        "aws/securityhub/FindingId".into(),
        json!(format!("{product_arn}/{id}")),
    );
    product_fields.insert("aws/securityhub/ProductName".into(), json!(product));
    product_fields.insert("aws/securityhub/CompanyName".into(), json!(company));
    f.insert("ProductFields".into(), Value::Object(product_fields));

    match existing {
        None => {
            f.entry("RecordState").or_insert(json!("ACTIVE"));
            f.entry("Workflow").or_insert(json!({ "Status": "NEW" }));
            f.entry("WorkflowState").or_insert(json!("NEW"));
            StoredFinding {
                finding: f,
                customer_updated: Default::default(),
            }
        }
        Some(old) => {
            for name in CUSTOMER_FIELDS {
                match old.finding.get(*name) {
                    Some(v) => f.insert((*name).to_string(), v.clone()),
                    None => f.remove(*name),
                };
            }
            for name in ["CreatedAt", "FirstObservedAt"] {
                if let Some(v) = old.finding.get(name) {
                    f.insert(name.to_string(), v.clone());
                }
            }
            f.entry("RecordState").or_insert(json!("ACTIVE"));
            reset_workflow(&old.finding, &mut f);
            StoredFinding {
                finding: f,
                customer_updated: old.customer_updated.clone(),
            }
        }
    }
}

/// Security Hub moves a `NOTIFIED` or `RESOLVED` finding back to `NEW`
/// when it becomes active again or its compliance check stops passing.
fn reset_workflow(old: &Map<String, Value>, new: &mut Map<String, Value>) {
    let get = |m: &Map<String, Value>, a: &str, b: Option<&str>| -> Option<String> {
        let v = m.get(a)?;
        let v = match b {
            Some(b) => v.get(b)?,
            None => v,
        };
        v.as_str().map(str::to_string)
    };
    let reactivated = get(old, "RecordState", None).as_deref() == Some("ARCHIVED")
        && get(new, "RecordState", None).as_deref() == Some("ACTIVE");
    let compliance_regressed = get(old, "Compliance", Some("Status")).as_deref() == Some("PASSED")
        && matches!(
            get(new, "Compliance", Some("Status")).as_deref(),
            Some("WARNING" | "FAILED" | "NOT_AVAILABLE")
        );
    let status = get(new, "Workflow", Some("Status"));
    if (reactivated || compliance_regressed)
        && matches!(status.as_deref(), Some("NOTIFIED" | "RESOLVED"))
    {
        new.insert("Workflow".into(), json!({ "Status": "NEW" }));
        new.insert("WorkflowState".into(), json!("NEW"));
    }
}

/// `BatchImportFindings`.
pub fn batch_import_findings(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let findings = input
        .get("Findings")
        .and_then(Value::as_array)
        .ok_or_else(|| errors::invalid_input("Findings is required."))?;
    if findings.is_empty() || findings.len() > 100 {
        return Err(errors::invalid_input(
            "Findings must contain between 1 and 100 findings.",
        ));
    }
    let now = now_iso();
    let mut s = state.write();
    require_hub(&s, ctx)?;

    let mut failed = Vec::new();
    let mut success = 0usize;
    for raw in findings {
        let id = raw
            .get("Id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let Some(obj) = raw.as_object() else {
            failed.push(failure(&id, asff("data should be an object.")));
            continue;
        };
        if let Err(e) = validate(obj, ctx) {
            failed.push(failure(&id, e));
            continue;
        }
        let product_arn = opt_str(raw, "ProductArn").unwrap_or_default();
        let key = finding_key(product_arn, &id);
        let existing = s.findings.get(&key);
        let stale = existing.is_some_and(|old| {
            let at = |m: &Map<String, Value>| {
                m.get("UpdatedAt")
                    .and_then(Value::as_str)
                    .and_then(parse_time)
            };
            at(obj) < at(&old.finding)
        });
        if !stale {
            let stored = build(obj.clone(), existing, ctx, &now);
            s.findings.insert(key, stored);
        }
        success += 1;
    }
    Ok(json!({
        "SuccessCount": success,
        "FailedCount": failed.len(),
        "FailedFindings": failed,
    }))
}

fn failure(id: &str, (code, message): Failure) -> Value {
    json!({ "Id": id, "ErrorCode": code, "ErrorMessage": message })
}

/// `GetFindings`.
pub fn get_findings(
    state: &SecurityHubState,
    input: &Value,
    ctx: &RequestContext,
) -> Result<Value, AwsError> {
    let filter = FindingFilter::parse(input.get("Filters"))?;
    let sort = Sort::parse(input.get("SortCriteria"))?;
    let limit = max_results(input, 100, 100)?;
    let after: Option<Vec<SortValue>> = match opt_str(input, "NextToken") {
        None | Some("") => None,
        Some(token) => Some(
            decode_token(token)
                .ok()
                .and_then(|m| serde_json::from_str(&m).ok())
                .ok_or_else(|| errors::invalid_input("The NextToken is invalid."))?,
        ),
    };

    let s = state.read();
    require_hub(&s, ctx)?;
    let mut rows: Vec<(Vec<SortValue>, &Map<String, Value>)> = s
        .findings
        .values()
        .map(|f| &f.finding)
        .filter(|f| filter.matches(f))
        .map(|f| (sort.key(f), f))
        .collect();
    rows.sort_by(|a, b| sort.compare(&a.0, &b.0));
    let start = after.map_or(0, |after| {
        rows.partition_point(|r| sort.compare(&r.0, &after) != Ordering::Greater)
    });
    let end = start.saturating_add(limit).min(rows.len());
    let page = &rows[start..end];
    let mut out = json!({
        "Findings": page.iter().map(|(_, f)| Value::Object((*f).clone())).collect::<Vec<_>>(),
    });
    if end < rows.len()
        && let Some((key, _)) = page.last()
    {
        let marker = serde_json::to_string(key)
            .map_err(|e| errors::internal(format!("Could not build NextToken: {e}")))?;
        out["NextToken"] = json!(encode_token(&marker));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SecurityHubService;
    use awsim_core::ServiceHandler;

    const ACCOUNT: &str = "111111111111";

    pub(crate) fn default_product(account: &str) -> String {
        format!("arn:aws:securityhub:us-east-1:{account}:product/{account}/default")
    }

    pub(crate) fn sample(account: &str, id: &str) -> Value {
        json!({
            "SchemaVersion": "2018-10-08",
            "Id": id,
            "ProductArn": default_product(account),
            "GeneratorId": "app-scanner",
            "AwsAccountId": account,
            "Types": ["Software and Configuration Checks/Vulnerabilities/CVE"],
            "CreatedAt": "2026-01-01T00:00:00Z",
            "UpdatedAt": "2026-01-01T00:00:00Z",
            "Severity": { "Label": "HIGH" },
            "Title": format!("Finding {id}"),
            "Description": "A test finding.",
            "Resources": [{ "Type": "AwsS3Bucket", "Id": "arn:aws:s3:::app-bucket" }],
        })
    }

    async fn setup() -> (SecurityHubService, RequestContext) {
        let svc = SecurityHubService::new();
        let ctx = RequestContext::new_with_account("securityhub", "us-east-1", ACCOUNT);
        svc.handle("EnableSecurityHub", json!({}), &ctx)
            .await
            .unwrap();
        (svc, ctx)
    }

    async fn import(svc: &SecurityHubService, ctx: &RequestContext, findings: Vec<Value>) -> Value {
        svc.handle("BatchImportFindings", json!({ "Findings": findings }), ctx)
            .await
            .unwrap()
    }

    async fn get_one(svc: &SecurityHubService, ctx: &RequestContext, id: &str) -> Value {
        let out = svc
            .handle(
                "GetFindings",
                json!({ "Filters": { "Id": [{ "Value": id, "Comparison": "EQUALS" }] } }),
                ctx,
            )
            .await
            .unwrap();
        out["Findings"][0].clone()
    }

    #[tokio::test]
    async fn import_derives_security_hub_fields() {
        let (svc, ctx) = setup().await;
        let out = import(&svc, &ctx, vec![sample(ACCOUNT, "f-1")]).await;
        assert_eq!(out["SuccessCount"], json!(1));
        assert_eq!(out["FailedCount"], json!(0));
        let f = get_one(&svc, &ctx, "f-1").await;
        assert_eq!(f["ProductName"], json!("Default"));
        assert_eq!(f["CompanyName"], json!("Personal"));
        assert_eq!(f["Region"], json!("us-east-1"));
        assert_eq!(f["RecordState"], json!("ACTIVE"));
        assert_eq!(f["Workflow"]["Status"], json!("NEW"));
        assert_eq!(f["Severity"]["Normalized"], json!(70));
        assert_eq!(
            f["FindingProviderFields"]["Severity"]["Label"],
            json!("HIGH")
        );
        assert_eq!(
            f["FindingProviderFields"]["Types"],
            json!(["Software and Configuration Checks/Vulnerabilities/CVE"])
        );
        assert_eq!(
            f["ProductFields"]["aws/securityhub/FindingId"],
            json!(format!("{}/f-1", default_product(ACCOUNT)))
        );
        assert!(f["ProcessedAt"].is_string());
    }

    #[tokio::test]
    async fn aws_owned_security_hub_product_is_allowed() {
        let (svc, ctx) = setup().await;
        let mut f = sample(ACCOUNT, "control-1");
        f["ProductArn"] = json!("arn:aws:securityhub:us-east-1::product/aws/securityhub");
        let out = import(&svc, &ctx, vec![f]).await;
        assert_eq!(out["SuccessCount"], json!(1));
        let f = get_one(&svc, &ctx, "control-1").await;
        assert_eq!(f["ProductName"], json!("Security Hub"));
        assert_eq!(f["CompanyName"], json!("AWS"));
    }

    #[tokio::test]
    async fn import_reports_each_invalid_finding() {
        let (svc, ctx) = setup().await;
        let mut no_title = sample(ACCOUNT, "no-title");
        no_title.as_object_mut().unwrap().remove("Title");
        let mut no_resources = sample(ACCOUNT, "no-resources");
        no_resources["Resources"] = json!([]);
        let mut bad_schema = sample(ACCOUNT, "bad-schema");
        bad_schema["SchemaVersion"] = json!("2020-01-01");
        let mut bad_type = sample(ACCOUNT, "bad-type");
        bad_type["Types"] = json!(["Made Up/Thing"]);
        let mut bad_date = sample(ACCOUNT, "bad-date");
        bad_date["UpdatedAt"] = json!("yesterday");
        let mut no_types = sample(ACCOUNT, "no-types");
        no_types.as_object_mut().unwrap().remove("Types");
        let other_account = sample("222222222222", "other-account");
        let mut other_product = sample(ACCOUNT, "other-product");
        other_product["ProductArn"] = json!("arn:aws:securityhub:us-east-1::product/aws/guardduty");

        let out = import(
            &svc,
            &ctx,
            vec![
                sample(ACCOUNT, "good"),
                no_title,
                no_resources,
                bad_schema,
                bad_type,
                bad_date,
                no_types,
                other_account,
                other_product,
            ],
        )
        .await;
        assert_eq!(out["SuccessCount"], json!(1));
        assert_eq!(out["FailedCount"], json!(8));
        let codes: Vec<(&str, &str)> = out["FailedFindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["Id"].as_str().unwrap(), f["ErrorCode"].as_str().unwrap()))
            .collect();
        assert_eq!(
            codes,
            vec![
                ("no-title", "InvalidInput"),
                ("no-resources", "InvalidInput"),
                ("bad-schema", "InvalidInput"),
                ("bad-type", "InvalidInput"),
                ("bad-date", "InvalidInput"),
                ("no-types", "InvalidInput"),
                ("other-account", "AccessDeniedException"),
                ("other-product", "AccessDeniedException"),
            ]
        );
    }

    #[tokio::test]
    async fn import_batch_size_is_bounded() {
        let (svc, ctx) = setup().await;
        let err = svc
            .handle("BatchImportFindings", json!({ "Findings": [] }), &ctx)
            .await
            .unwrap_err();
        assert_eq!(err.code, "InvalidInputException");
        let many: Vec<Value> = (0..101)
            .map(|i| sample(ACCOUNT, &format!("f-{i}")))
            .collect();
        let err = svc
            .handle("BatchImportFindings", json!({ "Findings": many }), &ctx)
            .await
            .unwrap_err();
        assert_eq!(err.code, "InvalidInputException");
    }

    #[tokio::test]
    async fn reimport_keeps_creation_and_customer_fields() {
        let (svc, ctx) = setup().await;
        let mut first = sample(ACCOUNT, "f-1");
        first["FirstObservedAt"] = json!("2026-01-01T00:00:00Z");
        first["Workflow"] = json!({ "Status": "NOTIFIED" });
        import(&svc, &ctx, vec![first]).await;

        let mut again = sample(ACCOUNT, "f-1");
        again["CreatedAt"] = json!("2026-02-01T00:00:00Z");
        again["UpdatedAt"] = json!("2026-02-01T00:00:00Z");
        again["FirstObservedAt"] = json!("2026-02-01T00:00:00Z");
        again["Title"] = json!("Renamed");
        again["Workflow"] = json!({ "Status": "SUPPRESSED" });
        again["Note"] =
            json!({ "Text": "x", "UpdatedBy": "y", "UpdatedAt": "2026-02-01T00:00:00Z" });
        import(&svc, &ctx, vec![again]).await;

        let f = get_one(&svc, &ctx, "f-1").await;
        assert_eq!(f["Title"], json!("Renamed"));
        assert_eq!(f["UpdatedAt"], json!("2026-02-01T00:00:00Z"));
        assert_eq!(f["CreatedAt"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(f["FirstObservedAt"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(f["Workflow"]["Status"], json!("NOTIFIED"));
        assert!(f.get("Note").is_none());

        let mut stale = sample(ACCOUNT, "f-1");
        stale["Title"] = json!("Stale");
        import(&svc, &ctx, vec![stale]).await;
        assert_eq!(get_one(&svc, &ctx, "f-1").await["Title"], json!("Renamed"));
    }

    #[tokio::test]
    async fn reactivation_resets_resolved_workflow() {
        let (svc, ctx) = setup().await;
        let mut f = sample(ACCOUNT, "f-1");
        f["RecordState"] = json!("ARCHIVED");
        f["Workflow"] = json!({ "Status": "RESOLVED" });
        import(&svc, &ctx, vec![f]).await;
        let mut again = sample(ACCOUNT, "f-1");
        again["UpdatedAt"] = json!("2026-03-01T00:00:00Z");
        import(&svc, &ctx, vec![again]).await;
        let f = get_one(&svc, &ctx, "f-1").await;
        assert_eq!(f["RecordState"], json!("ACTIVE"));
        assert_eq!(f["Workflow"]["Status"], json!("NEW"));
    }

    #[tokio::test]
    async fn paging_sorted_by_id_has_no_gaps_or_repeats() {
        let (svc, ctx) = setup().await;
        for chunk in (0..250).collect::<Vec<_>>().chunks(100) {
            let batch = chunk
                .iter()
                .map(|i| sample(ACCOUNT, &format!("f-{i:03}")))
                .collect();
            import(&svc, &ctx, batch).await;
        }
        let mut seen = Vec::new();
        let mut token: Option<String> = None;
        let mut pages = 0;
        loop {
            let mut req = json!({
                "SortCriteria": [{ "Field": "Id", "SortOrder": "asc" }],
                "MaxResults": 100,
            });
            if let Some(t) = &token {
                req["NextToken"] = json!(t);
            }
            let out = svc.handle("GetFindings", req, &ctx).await.unwrap();
            pages += 1;
            seen.extend(
                out["Findings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| f["Id"].as_str().unwrap().to_string()),
            );
            match out.get("NextToken").and_then(Value::as_str) {
                Some(t) => token = Some(t.to_string()),
                None => break,
            }
        }
        assert_eq!(pages, 3);
        let expected: Vec<String> = (0..250).map(|i| format!("f-{i:03}")).collect();
        assert_eq!(seen, expected);
    }

    #[tokio::test]
    async fn max_results_and_token_are_validated() {
        let (svc, ctx) = setup().await;
        for bad in [json!({ "MaxResults": 0 }), json!({ "MaxResults": 101 })] {
            let err = svc.handle("GetFindings", bad, &ctx).await.unwrap_err();
            assert_eq!(err.code, "InvalidInputException");
        }
        let err = svc
            .handle("GetFindings", json!({ "NextToken": "garbage" }), &ctx)
            .await
            .unwrap_err();
        assert_eq!(err.code, "InvalidInputException");
    }

    #[tokio::test]
    async fn findings_refuse_without_hub() {
        let svc = SecurityHubService::new();
        let ctx = RequestContext::new_with_account("securityhub", "us-east-1", ACCOUNT);
        for (op, input) in [
            ("GetFindings", json!({})),
            (
                "BatchImportFindings",
                json!({ "Findings": [sample(ACCOUNT, "f")] }),
            ),
        ] {
            let err = svc.handle(op, input, &ctx).await.unwrap_err();
            assert_eq!(err.code, "InvalidAccessException", "{op}");
        }
    }

    #[tokio::test]
    async fn snapshot_restores_each_account_separately() {
        let svc = SecurityHubService::new();
        let a = RequestContext::new_with_account("securityhub", "us-east-1", ACCOUNT);
        let b = RequestContext::new_with_account("securityhub", "eu-west-1", "222222222222");
        for ctx in [&a, &b] {
            svc.handle("EnableSecurityHub", json!({}), ctx)
                .await
                .unwrap();
        }
        import(&svc, &a, vec![sample(ACCOUNT, "only-a")]).await;
        let mut fb = sample("222222222222", "only-b");
        fb["ProductArn"] =
            json!("arn:aws:securityhub:eu-west-1:222222222222:product/222222222222/default");
        assert_eq!(import(&svc, &b, vec![fb]).await["SuccessCount"], json!(1));

        let bytes = svc.snapshot().unwrap();
        let restored = SecurityHubService::new();
        restored.restore(&bytes).unwrap();

        let ids = |out: Value| -> Vec<String> {
            out["Findings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["Id"].as_str().unwrap().to_string())
                .collect()
        };
        let got_a = restored.handle("GetFindings", json!({}), &a).await.unwrap();
        let got_b = restored.handle("GetFindings", json!({}), &b).await.unwrap();
        assert_eq!(ids(got_a), vec!["only-a"]);
        assert_eq!(ids(got_b), vec!["only-b"]);
        let hub_b = restored.handle("DescribeHub", json!({}), &b).await.unwrap();
        assert_eq!(
            hub_b["HubArn"],
            json!("arn:aws:securityhub:eu-west-1:222222222222:hub/default")
        );
    }
}
