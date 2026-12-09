use std::collections::{BTreeMap, BTreeSet};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The Security Hub subscription of one account in one Region.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hub {
    /// `arn:<partition>:securityhub:<region>:<account>:hub/default`.
    pub arn: String,
    /// ISO 8601 time the account enabled Security Hub.
    pub subscribed_at: String,
    /// Whether new controls of enabled standards are enabled automatically.
    pub auto_enable_controls: bool,
    /// `SECURITY_CONTROL` or `STANDARD_CONTROL`.
    pub control_finding_generator: String,
    /// Tags on the hub resource.
    pub tags: BTreeMap<String, String>,
}

/// An imported finding with the bookkeeping Security Hub keeps beside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredFinding {
    /// The finding in ASFF, as `GetFindings` returns it.
    pub finding: Map<String, Value>,
    /// Top-level fields a `BatchUpdateFindings` call has set. A later
    /// import no longer copies these from `FindingProviderFields`.
    #[serde(default)]
    pub customer_updated: BTreeSet<String>,
}

/// An enabled standard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscription {
    /// Catalog path of the standard, such as `nist-800-53/v/5.0.0`.
    pub path: String,
    /// `StandardsInput` given when the standard was enabled.
    #[serde(default)]
    pub standards_input: BTreeMap<String, String>,
}

/// Everything Security Hub holds for one account and Region.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AccountState {
    /// `None` while Security Hub is not enabled.
    pub hub: Option<Hub>,
    /// Findings keyed by [`finding_key`].
    #[serde(default)]
    pub findings: BTreeMap<String, StoredFinding>,
    /// Enabled standards keyed by catalog path.
    #[serde(default)]
    pub subscriptions: BTreeMap<String, Subscription>,
}

/// Lock-guarded [`AccountState`], one per account and Region.
///
/// The lock is only held inside synchronous handler code and never
/// across an `.await`, so a plain `RwLock` is safe here.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecurityHubState {
    inner: RwLock<AccountState>,
}

impl SecurityHubState {
    /// Read access. A poisoned lock still yields the data: every write
    /// leaves the state consistent before it can panic.
    pub fn read(&self) -> RwLockReadGuard<'_, AccountState> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Write access.
    pub fn write(&self) -> RwLockWriteGuard<'_, AccountState> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A finding's identity is its `ProductArn` together with its `Id`.
pub fn finding_key(product_arn: &str, id: &str) -> String {
    format!("{product_arn}\u{0}{id}")
}
