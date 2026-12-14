use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a service is and what it offers. A response type: a field it does not
/// know is ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub contract: String,
    pub service: String,
    pub version: String,
    pub commit: String,
    /// An RFC 3339 timestamp. The type does not validate it.
    pub built_at: String,
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub metrics: Vec<MetricDecl>,
    #[serde(default)]
    pub actions: Vec<ActionDecl>,
}

/// Something a service announces it can do. This set is open: a value this
/// version does not know is kept as `Other` and written back unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Status,
    Metrics,
    Events,
    Actions,
    Config,
    /// Must not be built with a name the enum already has: `Other("status")`
    /// writes `"status"` and reads back as `Status`.
    #[serde(untagged)]
    Other(String),
}

/// One metric a service declares. A response type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricDecl {
    pub id: String,
    pub label: String,
    pub kind: MetricKind,
    pub unit: String,
}

/// The kind of a metric. Open, like [`Capability`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricKind {
    Gauge,
    Counter,
    /// Must not be built with a name the enum already has: `Other("gauge")`
    /// writes `"gauge"` and reads back as `Gauge`.
    #[serde(untagged)]
    Other(String),
}

/// One action a service declares. A response type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionDecl {
    pub id: String,
    pub label: String,
    pub danger: Danger,
    /// A JSON schema for the call's `params`.
    pub params: Value,
}

/// How careful the hub must be before it calls an action. Closed: an unknown
/// level is a parse error, so it is never read as `none`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Danger {
    None,
    Confirm,
    StepUp,
}
