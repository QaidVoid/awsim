//! `AwsSecurityFindingFilters` and `SortCriteria` for `GetFindings`.

use std::cmp::Ordering;

use awsim_core::AwsError;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::errors;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    String,
    Number,
    Date,
    Map,
    Boolean,
}

/// Filter field name, value kind, and the path to its values in ASFF.
///
/// A path segment ending in `[]` walks every element of that list, so a
/// field can hold several values (one per resource, type, and so on).
const FIELDS: &[(&str, Kind, &str)] = &[
    ("ProductArn", Kind::String, "ProductArn"),
    ("AwsAccountId", Kind::String, "AwsAccountId"),
    ("AwsAccountName", Kind::String, "AwsAccountName"),
    ("Id", Kind::String, "Id"),
    ("GeneratorId", Kind::String, "GeneratorId"),
    ("Region", Kind::String, "Region"),
    ("Type", Kind::String, "Types[]"),
    ("FirstObservedAt", Kind::Date, "FirstObservedAt"),
    ("LastObservedAt", Kind::Date, "LastObservedAt"),
    ("CreatedAt", Kind::Date, "CreatedAt"),
    ("UpdatedAt", Kind::Date, "UpdatedAt"),
    ("SeverityProduct", Kind::Number, "Severity.Product"),
    ("SeverityNormalized", Kind::Number, "Severity.Normalized"),
    ("SeverityLabel", Kind::String, "Severity.Label"),
    ("Confidence", Kind::Number, "Confidence"),
    ("Criticality", Kind::Number, "Criticality"),
    ("Title", Kind::String, "Title"),
    ("Description", Kind::String, "Description"),
    (
        "RecommendationText",
        Kind::String,
        "Remediation.Recommendation.Text",
    ),
    ("SourceUrl", Kind::String, "SourceUrl"),
    ("ProductFields", Kind::Map, "ProductFields"),
    ("ProductName", Kind::String, "ProductName"),
    ("CompanyName", Kind::String, "CompanyName"),
    ("UserDefinedFields", Kind::Map, "UserDefinedFields"),
    ("MalwareName", Kind::String, "Malware[].Name"),
    ("MalwareType", Kind::String, "Malware[].Type"),
    ("MalwarePath", Kind::String, "Malware[].Path"),
    ("MalwareState", Kind::String, "Malware[].State"),
    ("NetworkDirection", Kind::String, "Network.Direction"),
    ("NetworkProtocol", Kind::String, "Network.Protocol"),
    ("NetworkSourcePort", Kind::Number, "Network.SourcePort"),
    ("NetworkSourceDomain", Kind::String, "Network.SourceDomain"),
    ("NetworkSourceMac", Kind::String, "Network.SourceMac"),
    (
        "NetworkDestinationPort",
        Kind::Number,
        "Network.DestinationPort",
    ),
    (
        "NetworkDestinationDomain",
        Kind::String,
        "Network.DestinationDomain",
    ),
    ("ProcessName", Kind::String, "Process.Name"),
    ("ProcessPath", Kind::String, "Process.Path"),
    ("ProcessPid", Kind::Number, "Process.Pid"),
    ("ProcessParentPid", Kind::Number, "Process.ParentPid"),
    ("ProcessLaunchedAt", Kind::Date, "Process.LaunchedAt"),
    ("ProcessTerminatedAt", Kind::Date, "Process.TerminatedAt"),
    (
        "ThreatIntelIndicatorType",
        Kind::String,
        "ThreatIntelIndicators[].Type",
    ),
    (
        "ThreatIntelIndicatorValue",
        Kind::String,
        "ThreatIntelIndicators[].Value",
    ),
    (
        "ThreatIntelIndicatorCategory",
        Kind::String,
        "ThreatIntelIndicators[].Category",
    ),
    (
        "ThreatIntelIndicatorLastObservedAt",
        Kind::Date,
        "ThreatIntelIndicators[].LastObservedAt",
    ),
    (
        "ThreatIntelIndicatorSource",
        Kind::String,
        "ThreatIntelIndicators[].Source",
    ),
    (
        "ThreatIntelIndicatorSourceUrl",
        Kind::String,
        "ThreatIntelIndicators[].SourceUrl",
    ),
    ("ResourceType", Kind::String, "Resources[].Type"),
    ("ResourceId", Kind::String, "Resources[].Id"),
    ("ResourcePartition", Kind::String, "Resources[].Partition"),
    ("ResourceRegion", Kind::String, "Resources[].Region"),
    ("ResourceTags", Kind::Map, "Resources[].Tags"),
    (
        "ResourceApplicationName",
        Kind::String,
        "Resources[].ApplicationName",
    ),
    (
        "ResourceApplicationArn",
        Kind::String,
        "Resources[].ApplicationArn",
    ),
    (
        "ResourceAwsEc2InstanceType",
        Kind::String,
        "Resources[].Details.AwsEc2Instance.Type",
    ),
    (
        "ResourceAwsEc2InstanceImageId",
        Kind::String,
        "Resources[].Details.AwsEc2Instance.ImageId",
    ),
    (
        "ResourceAwsEc2InstanceKeyName",
        Kind::String,
        "Resources[].Details.AwsEc2Instance.KeyName",
    ),
    (
        "ResourceAwsEc2InstanceIamInstanceProfileArn",
        Kind::String,
        "Resources[].Details.AwsEc2Instance.IamInstanceProfileArn",
    ),
    (
        "ResourceAwsEc2InstanceVpcId",
        Kind::String,
        "Resources[].Details.AwsEc2Instance.VpcId",
    ),
    (
        "ResourceAwsEc2InstanceSubnetId",
        Kind::String,
        "Resources[].Details.AwsEc2Instance.SubnetId",
    ),
    (
        "ResourceAwsEc2InstanceLaunchedAt",
        Kind::Date,
        "Resources[].Details.AwsEc2Instance.LaunchedAt",
    ),
    (
        "ResourceAwsS3BucketOwnerId",
        Kind::String,
        "Resources[].Details.AwsS3Bucket.OwnerId",
    ),
    (
        "ResourceAwsS3BucketOwnerName",
        Kind::String,
        "Resources[].Details.AwsS3Bucket.OwnerName",
    ),
    (
        "ResourceAwsIamAccessKeyUserName",
        Kind::String,
        "Resources[].Details.AwsIamAccessKey.UserName",
    ),
    (
        "ResourceAwsIamAccessKeyPrincipalName",
        Kind::String,
        "Resources[].Details.AwsIamAccessKey.PrincipalName",
    ),
    (
        "ResourceAwsIamAccessKeyStatus",
        Kind::String,
        "Resources[].Details.AwsIamAccessKey.Status",
    ),
    (
        "ResourceAwsIamAccessKeyCreatedAt",
        Kind::Date,
        "Resources[].Details.AwsIamAccessKey.CreatedAt",
    ),
    (
        "ResourceAwsIamUserUserName",
        Kind::String,
        "Resources[].Details.AwsIamUser.UserName",
    ),
    (
        "ResourceContainerName",
        Kind::String,
        "Resources[].Details.Container.Name",
    ),
    (
        "ResourceContainerImageId",
        Kind::String,
        "Resources[].Details.Container.ImageId",
    ),
    (
        "ResourceContainerImageName",
        Kind::String,
        "Resources[].Details.Container.ImageName",
    ),
    (
        "ResourceContainerLaunchedAt",
        Kind::Date,
        "Resources[].Details.Container.LaunchedAt",
    ),
    (
        "ResourceDetailsOther",
        Kind::Map,
        "Resources[].Details.Other",
    ),
    ("ComplianceStatus", Kind::String, "Compliance.Status"),
    (
        "ComplianceSecurityControlId",
        Kind::String,
        "Compliance.SecurityControlId",
    ),
    (
        "ComplianceAssociatedStandardsId",
        Kind::String,
        "Compliance.AssociatedStandards[].StandardsId",
    ),
    (
        "ComplianceSecurityControlParametersName",
        Kind::String,
        "Compliance.SecurityControlParameters[].Name",
    ),
    (
        "ComplianceSecurityControlParametersValue",
        Kind::String,
        "Compliance.SecurityControlParameters[].Value[]",
    ),
    ("VerificationState", Kind::String, "VerificationState"),
    ("WorkflowState", Kind::String, "WorkflowState"),
    ("WorkflowStatus", Kind::String, "Workflow.Status"),
    ("RecordState", Kind::String, "RecordState"),
    (
        "RelatedFindingsProductArn",
        Kind::String,
        "RelatedFindings[].ProductArn",
    ),
    ("RelatedFindingsId", Kind::String, "RelatedFindings[].Id"),
    ("NoteText", Kind::String, "Note.Text"),
    ("NoteUpdatedAt", Kind::Date, "Note.UpdatedAt"),
    ("NoteUpdatedBy", Kind::String, "Note.UpdatedBy"),
    (
        "FindingProviderFieldsConfidence",
        Kind::Number,
        "FindingProviderFields.Confidence",
    ),
    (
        "FindingProviderFieldsCriticality",
        Kind::Number,
        "FindingProviderFields.Criticality",
    ),
    (
        "FindingProviderFieldsRelatedFindingsId",
        Kind::String,
        "FindingProviderFields.RelatedFindings[].Id",
    ),
    (
        "FindingProviderFieldsRelatedFindingsProductArn",
        Kind::String,
        "FindingProviderFields.RelatedFindings[].ProductArn",
    ),
    (
        "FindingProviderFieldsSeverityLabel",
        Kind::String,
        "FindingProviderFields.Severity.Label",
    ),
    (
        "FindingProviderFieldsSeverityOriginal",
        Kind::String,
        "FindingProviderFields.Severity.Original",
    ),
    (
        "FindingProviderFieldsTypes",
        Kind::String,
        "FindingProviderFields.Types[]",
    ),
    ("Sample", Kind::Boolean, "Sample"),
    (
        "VulnerabilitiesExploitAvailable",
        Kind::String,
        "Vulnerabilities[].ExploitAvailable",
    ),
    (
        "VulnerabilitiesFixAvailable",
        Kind::String,
        "Vulnerabilities[].FixAvailable",
    ),
];

/// Model fields this emulator does not evaluate. They are refused
/// rather than ignored, so a query never silently matches everything.
const UNSUPPORTED: &[&str] = &[
    "NetworkSourceIpV4",
    "NetworkSourceIpV6",
    "NetworkDestinationIpV4",
    "NetworkDestinationIpV6",
    "ResourceAwsEc2InstanceIpV4Addresses",
    "ResourceAwsEc2InstanceIpV6Addresses",
    "Keyword",
];

/// AWS limits a query to this many fields.
const MAX_FIELDS: usize = 10;
/// AWS limits each field to this many filter values.
const MAX_VALUES_PER_FIELD: usize = 20;

fn field(name: &str) -> Option<(&'static str, Kind, &'static str)> {
    FIELDS.iter().find(|(n, _, _)| *n == name).copied()
}

/// Every value at `path` in `finding`.
fn values_at<'a>(finding: &'a Map<String, Value>, path: &str) -> Vec<&'a Value> {
    let mut current: Vec<&'a Value> = Vec::new();
    let mut first = true;
    for segment in path.split('.') {
        let (name, many) = match segment.strip_suffix("[]") {
            Some(n) => (n, true),
            None => (segment, false),
        };
        let next: Vec<&'a Value> = if first {
            finding.get(name).into_iter().collect()
        } else {
            current.iter().filter_map(|v| v.get(name)).collect()
        };
        first = false;
        current = if many {
            next.into_iter()
                .flat_map(|v| {
                    v.as_array()
                        .map(|a| a.iter().collect())
                        .unwrap_or_else(Vec::new)
                })
                .collect()
        } else {
            next
        };
    }
    current.into_iter().filter(|v| !v.is_null()).collect()
}

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Parse an ASFF timestamp.
pub fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StrOp {
    Equals,
    Prefix,
    Contains,
    NotEquals,
    PrefixNotEquals,
    NotContains,
}

impl StrOp {
    fn parse(s: &str, allow_prefix: bool) -> Result<Self, AwsError> {
        Ok(match s {
            "EQUALS" => Self::Equals,
            "CONTAINS" => Self::Contains,
            "NOT_EQUALS" => Self::NotEquals,
            "NOT_CONTAINS" => Self::NotContains,
            "PREFIX" if allow_prefix => Self::Prefix,
            "PREFIX_NOT_EQUALS" if allow_prefix => Self::PrefixNotEquals,
            other => {
                return Err(errors::invalid_input(format!(
                    "Comparison {other} is not supported for this filter."
                )));
            }
        })
    }

    fn is_negative(self) -> bool {
        matches!(
            self,
            Self::NotEquals | Self::PrefixNotEquals | Self::NotContains
        )
    }

    /// Whether `value` satisfies the comparison, read positively: for a
    /// negative operator this answers whether the excluded form holds.
    fn hits(self, value: &str, wanted: &str) -> bool {
        match self {
            Self::Equals | Self::NotEquals => value == wanted,
            Self::Prefix | Self::PrefixNotEquals => value.starts_with(wanted),
            Self::Contains | Self::NotContains => value.contains(wanted),
        }
    }
}

/// Reject operator mixes AWS refuses on one field.
fn check_mix(name: &str, ops: &[StrOp]) -> Result<(), AwsError> {
    let has = |op: StrOp| ops.contains(&op);
    let only = |op: StrOp| ops.iter().all(|o| *o == op);
    let bad = (has(StrOp::Contains) && !only(StrOp::Contains))
        || (has(StrOp::NotContains) && !only(StrOp::NotContains))
        || (has(StrOp::Equals) && (has(StrOp::NotEquals) || has(StrOp::PrefixNotEquals)));
    if bad {
        return Err(errors::invalid_input(format!(
            "The comparison operators used for filter {name} cannot be combined."
        )));
    }
    Ok(())
}

#[derive(Debug)]
struct StringCond {
    op: StrOp,
    value: String,
}

#[derive(Debug)]
struct MapCond {
    op: StrOp,
    key: String,
    value: String,
}

#[derive(Debug, Default)]
struct NumberCond {
    gte: Option<f64>,
    lte: Option<f64>,
    gt: Option<f64>,
    lt: Option<f64>,
    eq: Option<f64>,
}

impl NumberCond {
    fn matches(&self, n: f64) -> bool {
        self.gte.is_none_or(|b| n >= b)
            && self.lte.is_none_or(|b| n <= b)
            && self.gt.is_none_or(|b| n > b)
            && self.lt.is_none_or(|b| n < b)
            && self.eq.is_none_or(|b| n == b)
    }
}

#[derive(Debug)]
struct DateCond {
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
}

#[derive(Debug)]
enum Conditions {
    String(Vec<StringCond>),
    Number(Vec<NumberCond>),
    Date(Vec<DateCond>),
    Map(Vec<MapCond>),
    Boolean(Vec<bool>),
}

/// A parsed, validated `Filters` object.
#[derive(Debug, Default)]
pub struct FindingFilter {
    fields: Vec<(&'static str, Conditions)>,
}

fn filter_list<'a>(name: &str, value: &'a Value) -> Result<&'a Vec<Value>, AwsError> {
    let list = value
        .as_array()
        .ok_or_else(|| errors::invalid_input(format!("Filter {name} must be a list.")))?;
    if list.len() > MAX_VALUES_PER_FIELD {
        return Err(errors::invalid_input(format!(
            "Filter {name} has {} values; at most {MAX_VALUES_PER_FIELD} are allowed.",
            list.len()
        )));
    }
    Ok(list)
}

fn req_str<'a>(name: &str, v: &'a Value, member: &str) -> Result<&'a str, AwsError> {
    v.get(member)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| errors::invalid_input(format!("Filter {name} needs a {member}.")))
}

fn opt_f64(name: &str, v: &Value, member: &str) -> Result<Option<f64>, AwsError> {
    match v.get(member) {
        None | Some(Value::Null) => Ok(None),
        Some(n) => n.as_f64().map(Some).ok_or_else(|| {
            errors::invalid_input(format!("Filter {name} {member} must be a number."))
        }),
    }
}

fn parse_date_cond(name: &str, v: &Value, now: DateTime<Utc>) -> Result<DateCond, AwsError> {
    let time = |member: &str| -> Result<Option<DateTime<Utc>>, AwsError> {
        match v.get(member).and_then(Value::as_str) {
            None => Ok(None),
            Some(s) => parse_time(s).map(Some).ok_or_else(|| {
                errors::invalid_input(format!("Filter {name} {member} is not a valid timestamp."))
            }),
        }
    };
    if let Some(range) = v.get("DateRange").filter(|r| !r.is_null()) {
        let days = range.get("Value").and_then(Value::as_i64).ok_or_else(|| {
            errors::invalid_input(format!("Filter {name} DateRange needs a Value."))
        })?;
        let unit = range.get("Unit").and_then(Value::as_str).unwrap_or("DAYS");
        if unit != "DAYS" {
            return Err(errors::invalid_input(format!(
                "Filter {name} DateRange Unit must be DAYS."
            )));
        }
        let edge = now - Duration::days(days);
        return match range.get("Comparison").and_then(Value::as_str) {
            None | Some("WITHIN") => Ok(DateCond {
                start: Some(edge),
                end: Some(now),
            }),
            Some("OLDER_THAN") => Ok(DateCond {
                start: None,
                end: Some(edge),
            }),
            Some(other) => Err(errors::invalid_input(format!(
                "Filter {name} DateRange Comparison {other} is not valid."
            ))),
        };
    }
    let (start, end) = (time("Start")?, time("End")?);
    if start.is_none() && end.is_none() {
        return Err(errors::invalid_input(format!(
            "Filter {name} needs Start, End, or DateRange."
        )));
    }
    Ok(DateCond { start, end })
}

impl FindingFilter {
    /// Parse and validate the `Filters` member of a request.
    pub fn parse(filters: Option<&Value>) -> Result<Self, AwsError> {
        let Some(filters) = filters.filter(|v| !v.is_null()) else {
            return Ok(Self::default());
        };
        let obj = filters
            .as_object()
            .ok_or_else(|| errors::invalid_input("Filters must be an object."))?;
        let now = Utc::now();
        let mut fields = Vec::new();
        for (name, list) in obj {
            if list.is_null() || list.as_array().is_some_and(Vec::is_empty) {
                continue;
            }
            let Some((key, kind, _)) = field(name) else {
                let reason = if UNSUPPORTED.contains(&name.as_str()) {
                    "is not supported by this emulator"
                } else {
                    "is not a valid filter field"
                };
                return Err(errors::invalid_input(format!("Filter {name} {reason}.")));
            };
            let list = filter_list(name, list)?;
            let conds = match kind {
                Kind::String => {
                    let conds = list
                        .iter()
                        .map(|v| {
                            Ok(StringCond {
                                op: StrOp::parse(req_str(name, v, "Comparison")?, true)?,
                                value: req_str(name, v, "Value")?.to_string(),
                            })
                        })
                        .collect::<Result<Vec<_>, AwsError>>()?;
                    check_mix(name, &conds.iter().map(|c| c.op).collect::<Vec<_>>())?;
                    Conditions::String(conds)
                }
                Kind::Map => {
                    let conds = list
                        .iter()
                        .map(|v| {
                            Ok(MapCond {
                                op: StrOp::parse(req_str(name, v, "Comparison")?, false)?,
                                key: req_str(name, v, "Key")?.to_string(),
                                value: req_str(name, v, "Value")?.to_string(),
                            })
                        })
                        .collect::<Result<Vec<_>, AwsError>>()?;
                    check_mix(name, &conds.iter().map(|c| c.op).collect::<Vec<_>>())?;
                    Conditions::Map(conds)
                }
                Kind::Number => Conditions::Number(
                    list.iter()
                        .map(|v| {
                            let cond = NumberCond {
                                gte: opt_f64(name, v, "Gte")?,
                                lte: opt_f64(name, v, "Lte")?,
                                gt: opt_f64(name, v, "Gt")?,
                                lt: opt_f64(name, v, "Lt")?,
                                eq: opt_f64(name, v, "Eq")?,
                            };
                            Ok(cond)
                        })
                        .collect::<Result<Vec<_>, AwsError>>()?,
                ),
                Kind::Date => Conditions::Date(
                    list.iter()
                        .map(|v| parse_date_cond(name, v, now))
                        .collect::<Result<Vec<_>, AwsError>>()?,
                ),
                Kind::Boolean => Conditions::Boolean(
                    list.iter()
                        .map(|v| {
                            v.get("Value").and_then(Value::as_bool).ok_or_else(|| {
                                errors::invalid_input(format!("Filter {name} needs a Value."))
                            })
                        })
                        .collect::<Result<Vec<_>, AwsError>>()?,
                ),
            };
            fields.push((key, conds));
        }
        if fields.len() > MAX_FIELDS {
            return Err(errors::invalid_input(format!(
                "Filters use {} fields; at most {MAX_FIELDS} are allowed.",
                fields.len()
            )));
        }
        Ok(Self { fields })
    }

    /// Whether a finding passes every field's conditions.
    pub fn matches(&self, finding: &Map<String, Value>) -> bool {
        self.fields.iter().all(|(name, conds)| {
            let Some((_, _, path)) = field(name) else {
                return false;
            };
            let values = values_at(finding, path);
            match conds {
                Conditions::String(conds) => {
                    let texts: Vec<String> = values.iter().filter_map(|v| as_text(v)).collect();
                    string_matches(
                        conds,
                        |c| c.op,
                        |c| texts.iter().any(|t| c.op.hits(t, &c.value)),
                    )
                }
                Conditions::Map(conds) => string_matches(
                    conds,
                    |c| c.op,
                    |c| {
                        values.iter().any(|m| {
                            m.get(&c.key)
                                .and_then(as_text)
                                .is_some_and(|t| c.op.hits(&t, &c.value))
                        })
                    },
                ),
                Conditions::Number(conds) => {
                    let nums: Vec<f64> = values.iter().filter_map(|v| v.as_f64()).collect();
                    conds.iter().any(|c| nums.iter().any(|n| c.matches(*n)))
                }
                Conditions::Date(conds) => {
                    let times: Vec<DateTime<Utc>> = values
                        .iter()
                        .filter_map(|v| v.as_str().and_then(parse_time))
                        .collect();
                    conds.iter().any(|c| {
                        times.iter().any(|t| {
                            c.start.is_none_or(|s| *t >= s) && c.end.is_none_or(|e| *t <= e)
                        })
                    })
                }
                Conditions::Boolean(wanted) => values
                    .iter()
                    .filter_map(|v| v.as_bool())
                    .any(|b| wanted.contains(&b)),
            }
        })
    }
}

/// AWS semantics for one field: positive comparisons are ORed, negative
/// ones are ANDed, and a field with both must pass both groups.
fn string_matches<T>(conds: &[T], op: impl Fn(&T) -> StrOp, hit: impl Fn(&T) -> bool) -> bool {
    let mut any_positive = false;
    let mut positive_hit = false;
    for cond in conds {
        if op(cond).is_negative() {
            if hit(cond) {
                return false;
            }
        } else {
            any_positive = true;
            positive_hit = positive_hit || hit(cond);
        }
    }
    !any_positive || positive_hit
}

/// One sort key component. Serialised into `NextToken`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SortValue {
    Missing,
    Text(String),
    /// `f64::to_bits`, so the value survives a JSON round trip exactly.
    Number(u64),
    Time(i64),
}

impl SortValue {
    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Number(a), Self::Number(b)) => f64::from_bits(*a).total_cmp(&f64::from_bits(*b)),
            (Self::Time(a), Self::Time(b)) => a.cmp(b),
            (Self::Missing, Self::Missing) => Ordering::Equal,
            (Self::Missing, _) => Ordering::Greater,
            (_, Self::Missing) => Ordering::Less,
            _ => Ordering::Equal,
        }
    }
}

/// Parsed `SortCriteria`.
#[derive(Debug)]
pub struct Sort {
    criteria: Vec<(Kind, &'static str, bool)>,
}

impl Sort {
    /// Parse `SortCriteria`. Without criteria the newest `UpdatedAt`
    /// comes first. A criterion without `SortOrder` sorts descending.
    pub fn parse(criteria: Option<&Value>) -> Result<Self, AwsError> {
        let list = match criteria {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a.clone(),
            Some(_) => return Err(errors::invalid_input("SortCriteria must be a list.")),
        };
        let mut out = Vec::with_capacity(list.len());
        for c in &list {
            let name = c
                .get("Field")
                .and_then(Value::as_str)
                .ok_or_else(|| errors::invalid_input("SortCriteria needs a Field."))?;
            let (_, kind, path) = field(name)
                .filter(|(_, k, _)| !matches!(k, Kind::Map | Kind::Boolean))
                .ok_or_else(|| {
                    errors::invalid_input(format!("{name} is not a valid sort field."))
                })?;
            let descending = match c.get("SortOrder").and_then(Value::as_str) {
                None | Some("desc") => true,
                Some("asc") => false,
                Some(other) => {
                    return Err(errors::invalid_input(format!(
                        "SortOrder {other} is not valid; use asc or desc."
                    )));
                }
            };
            out.push((kind, path, descending));
        }
        if out.is_empty() {
            out.push((Kind::Date, "UpdatedAt", true));
        }
        Ok(Self { criteria: out })
    }

    /// The sort key of a finding: the criteria values, then `ProductArn`
    /// and `Id` so the order is total.
    pub fn key(&self, finding: &Map<String, Value>) -> Vec<SortValue> {
        let mut key: Vec<SortValue> = self
            .criteria
            .iter()
            .map(|(kind, path, _)| {
                let first = values_at(finding, path).into_iter().next();
                match (kind, first) {
                    (_, None) => SortValue::Missing,
                    (Kind::Number, Some(v)) => v
                        .as_f64()
                        .map_or(SortValue::Missing, |n| SortValue::Number(n.to_bits())),
                    (Kind::Date, Some(v)) => v
                        .as_str()
                        .and_then(parse_time)
                        .map_or(SortValue::Missing, |t| {
                            SortValue::Time(t.timestamp_nanos_opt().unwrap_or_default())
                        }),
                    (_, Some(v)) => as_text(v).map_or(SortValue::Missing, SortValue::Text),
                }
            })
            .collect();
        for member in ["ProductArn", "Id"] {
            key.push(
                finding
                    .get(member)
                    .and_then(as_text)
                    .map_or(SortValue::Missing, SortValue::Text),
            );
        }
        key
    }

    /// Compare two keys built by [`Self::key`].
    pub fn compare(&self, a: &[SortValue], b: &[SortValue]) -> Ordering {
        for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            let descending = self.criteria.get(i).is_some_and(|c| c.2);
            let mut ord = x.compare(y);
            let either_missing = matches!(x, SortValue::Missing) || matches!(y, SortValue::Missing);
            if descending && !either_missing {
                ord = ord.reverse();
            }
            if ord != Ordering::Equal {
                return ord;
            }
        }
        a.len().cmp(&b.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn finding(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    fn passes(filters: Value, f: &Map<String, Value>) -> bool {
        FindingFilter::parse(Some(&filters)).unwrap().matches(f)
    }

    #[test]
    fn positive_comparisons_on_one_field_are_ored() {
        let failed = finding(json!({ "Compliance": { "Status": "FAILED" } }));
        let warning = finding(json!({ "Compliance": { "Status": "WARNING" } }));
        let passed = finding(json!({ "Compliance": { "Status": "PASSED" } }));
        let f = json!({ "ComplianceStatus": [
            { "Value": "FAILED", "Comparison": "EQUALS" },
            { "Value": "WARNING", "Comparison": "EQUALS" },
        ]});
        assert!(passes(f.clone(), &failed));
        assert!(passes(f.clone(), &warning));
        assert!(!passes(f, &passed));
    }

    #[test]
    fn negative_comparisons_are_anded_and_fields_are_anded() {
        let f = json!({
            "Title": [
                { "Value": "CloudFront", "Comparison": "NOT_CONTAINS" },
                { "Value": "CloudWatch", "Comparison": "NOT_CONTAINS" },
            ],
            "RecordState": [{ "Value": "ACTIVE", "Comparison": "EQUALS" }],
        });
        let ok = finding(json!({ "Title": "S3 bucket open", "RecordState": "ACTIVE" }));
        let cf = finding(json!({ "Title": "CloudFront logging", "RecordState": "ACTIVE" }));
        let archived = finding(json!({ "Title": "S3 bucket open", "RecordState": "ARCHIVED" }));
        assert!(passes(f.clone(), &ok));
        assert!(!passes(f.clone(), &cf));
        assert!(!passes(f, &archived));
    }

    #[test]
    fn prefix_then_not_equals_on_multi_valued_field() {
        let f = json!({ "ResourceType": [
            { "Value": "AwsIam", "Comparison": "PREFIX" },
            { "Value": "AwsEc2", "Comparison": "PREFIX" },
            { "Value": "AwsIamPolicy", "Comparison": "NOT_EQUALS" },
        ]});
        let role = finding(json!({ "Resources": [{ "Type": "AwsIamRole", "Id": "r" }] }));
        let policy = finding(json!({ "Resources": [{ "Type": "AwsIamPolicy", "Id": "p" }] }));
        let bucket = finding(json!({ "Resources": [{ "Type": "AwsS3Bucket", "Id": "b" }] }));
        assert!(passes(f.clone(), &role));
        assert!(!passes(f.clone(), &policy));
        assert!(!passes(f, &bucket));
    }

    #[test]
    fn prefix_not_equals_and_contains() {
        let f = json!({ "Region": [{ "Value": "us-", "Comparison": "PREFIX_NOT_EQUALS" }] });
        assert!(!passes(
            f.clone(),
            &finding(json!({ "Region": "us-east-1" }))
        ));
        assert!(passes(f, &finding(json!({ "Region": "eu-west-1" }))));
        let f = json!({ "Title": [{ "Value": "root", "Comparison": "CONTAINS" }] });
        assert!(passes(f, &finding(json!({ "Title": "No root keys" }))));
    }

    #[test]
    fn invalid_mixes_and_unknown_fields_are_refused() {
        for bad in [
            json!({ "Title": [
                { "Value": "a", "Comparison": "CONTAINS" },
                { "Value": "b", "Comparison": "EQUALS" },
            ]}),
            json!({ "Title": [
                { "Value": "a", "Comparison": "EQUALS" },
                { "Value": "b", "Comparison": "NOT_EQUALS" },
            ]}),
            json!({ "NotAField": [{ "Value": "a", "Comparison": "EQUALS" }] }),
            json!({ "Keyword": [{ "Value": "a" }] }),
            json!({ "Title": [{ "Value": "a", "Comparison": "CONTAINS_WORD" }] }),
        ] {
            let err = FindingFilter::parse(Some(&bad)).unwrap_err();
            assert_eq!(err.code, "InvalidInputException", "{bad}");
        }
    }

    #[test]
    fn date_number_and_map_filters() {
        let f = finding(json!({
            "UpdatedAt": "2026-01-15T00:00:00Z",
            "Severity": { "Normalized": 70 },
            "UserDefinedFields": { "owner": "app-team" },
        }));
        assert!(passes(
            json!({ "UpdatedAt": [{ "Start": "2026-01-01T00:00:00Z", "End": "2026-02-01T00:00:00Z" }] }),
            &f
        ));
        assert!(!passes(
            json!({ "UpdatedAt": [{ "Start": "2026-02-01T00:00:00Z" }] }),
            &f
        ));
        assert!(passes(
            json!({ "UpdatedAt": [{ "DateRange": { "Value": 1, "Unit": "DAYS", "Comparison": "OLDER_THAN" } }] }),
            &f
        ));
        assert!(passes(json!({ "SeverityNormalized": [{ "Gte": 70 }] }), &f));
        assert!(!passes(json!({ "SeverityNormalized": [{ "Gt": 70 }] }), &f));
        assert!(passes(
            json!({ "UserDefinedFields": [{ "Key": "owner", "Value": "app", "Comparison": "CONTAINS" }] }),
            &f
        ));
        assert!(!passes(
            json!({ "UserDefinedFields": [{ "Key": "owner", "Value": "app-team", "Comparison": "NOT_EQUALS" }] }),
            &f
        ));
    }

    #[test]
    fn sort_orders_with_missing_values_last() {
        let sort = Sort::parse(Some(&json!([{ "Field": "Title", "SortOrder": "asc" }]))).unwrap();
        let a = finding(json!({ "Title": "a", "ProductArn": "p", "Id": "1" }));
        let b = finding(json!({ "Title": "b", "ProductArn": "p", "Id": "2" }));
        let none = finding(json!({ "ProductArn": "p", "Id": "3" }));
        assert_eq!(sort.compare(&sort.key(&a), &sort.key(&b)), Ordering::Less);
        assert_eq!(
            sort.compare(&sort.key(&b), &sort.key(&none)),
            Ordering::Less
        );

        let desc = Sort::parse(Some(&json!([{ "Field": "Title", "SortOrder": "desc" }]))).unwrap();
        assert_eq!(
            desc.compare(&desc.key(&a), &desc.key(&b)),
            Ordering::Greater
        );
        assert_eq!(
            desc.compare(&desc.key(&b), &desc.key(&none)),
            Ordering::Less
        );

        assert!(Sort::parse(Some(&json!([{ "Field": "Nope" }]))).is_err());
        assert!(Sort::parse(Some(&json!([{ "Field": "Title", "SortOrder": "up" }]))).is_err());
    }
}
