use std::collections::BTreeMap;
use std::sync::OnceLock;

use awsim_core::{AwsError, RequestContext};
use serde::Deserialize;

use crate::errors;

/// A standard in the built-in sample catalog.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Standard {
    /// Short key the controls use to name the standard.
    pub key: String,
    /// ARN path, such as `nist-800-53/v/5.0.0`.
    pub path: String,
    pub name: String,
    pub description: String,
    pub enabled_by_default: bool,
}

/// A security control in the built-in sample catalog.
#[derive(Debug, Deserialize)]
pub struct Control {
    /// Security control id, such as `IAM.4`.
    pub id: String,
    pub title: String,
    pub description: String,
    pub severity: String,
    /// Standard key to the related requirements the control maps to in it.
    pub standards: BTreeMap<String, Vec<String>>,
}

/// The sample catalog: three standards and a few dozen real controls.
#[derive(Debug, Deserialize)]
pub struct Catalog {
    pub standards: Vec<Standard>,
    pub controls: Vec<Control>,
}

impl Catalog {
    /// Look a standard up by its ARN path.
    pub fn standard_by_path(&self, path: &str) -> Option<&Standard> {
        self.standards.iter().find(|s| s.path == path)
    }

    /// Controls of one standard, in catalog order.
    pub fn controls_of<'a>(&'a self, standard: &'a Standard) -> impl Iterator<Item = &'a Control> {
        self.controls
            .iter()
            .filter(move |c| c.standards.contains_key(&standard.key))
    }
}

static CATALOG: OnceLock<Result<Catalog, String>> = OnceLock::new();

/// The parsed catalog shipped in `catalog.json`.
pub fn catalog() -> Result<&'static Catalog, AwsError> {
    CATALOG
        .get_or_init(|| {
            serde_json::from_str(include_str!("catalog.json")).map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| errors::internal(format!("The control catalog is invalid: {e}")))
}

/// `arn:<partition>:securityhub:<region>::standards/<path>`.
pub fn standards_arn(ctx: &RequestContext, path: &str) -> String {
    format!(
        "arn:{}:securityhub:{}::standards/{path}",
        ctx.partition, ctx.region
    )
}

/// `arn:<partition>:securityhub:<region>:<account>:subscription/<path>`.
pub fn subscription_arn(ctx: &RequestContext, path: &str) -> String {
    format!(
        "arn:{}:securityhub:{}:{}:subscription/{path}",
        ctx.partition, ctx.region, ctx.account_id
    )
}

/// `arn:<partition>:securityhub:<region>:<account>:control/<path>/<id>`.
pub fn control_arn(ctx: &RequestContext, path: &str, control_id: &str) -> String {
    format!(
        "arn:{}:securityhub:{}:{}:control/{path}/{control_id}",
        ctx.partition, ctx.region, ctx.account_id
    )
}

/// The remediation page AWS links every security control to.
pub fn remediation_url(control_id: &str) -> String {
    format!("https://docs.aws.amazon.com/console/securityhub/{control_id}/remediation")
}

/// The catalog path of a standards ARN in the caller's partition and Region.
pub fn path_of_standards_arn<'a>(ctx: &RequestContext, arn: &'a str) -> Option<&'a str> {
    let prefix = format!(
        "arn:{}:securityhub:{}::standards/",
        ctx.partition, ctx.region
    );
    arn.strip_prefix(prefix.as_str())
}

/// The catalog path of a subscription ARN owned by the caller.
pub fn path_of_subscription_arn<'a>(ctx: &RequestContext, arn: &'a str) -> Option<&'a str> {
    let prefix = format!(
        "arn:{}:securityhub:{}:{}:subscription/",
        ctx.partition, ctx.region, ctx.account_id
    );
    arn.strip_prefix(prefix.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_parses_and_every_control_names_a_known_standard() {
        let catalog = catalog().expect("catalog parses");
        assert_eq!(catalog.standards.len(), 3);
        for control in &catalog.controls {
            assert!(
                !control.standards.is_empty(),
                "{} has no standard",
                control.id
            );
            for key in control.standards.keys() {
                assert!(
                    catalog.standards.iter().any(|s| &s.key == key),
                    "{} names unknown standard {key}",
                    control.id
                );
            }
            assert!(
                matches!(
                    control.severity.as_str(),
                    "LOW" | "MEDIUM" | "HIGH" | "CRITICAL"
                ),
                "{} has severity {}",
                control.id,
                control.severity
            );
        }
        for standard in &catalog.standards {
            let n = catalog.controls_of(standard).count();
            assert!((20..=30).contains(&n), "{} has {n} controls", standard.path);
        }
    }

    #[test]
    fn nist_controls_carry_nist_requirements() {
        let catalog = catalog().expect("catalog parses");
        let nist = catalog
            .standard_by_path("nist-800-53/v/5.0.0")
            .expect("nist standard");
        for control in catalog.controls_of(nist) {
            let reqs = &control.standards[&nist.key];
            assert!(!reqs.is_empty(), "{} has no NIST requirements", control.id);
            assert!(reqs.iter().all(|r| r.starts_with("NIST.800-53.r5 ")));
        }
    }
}
