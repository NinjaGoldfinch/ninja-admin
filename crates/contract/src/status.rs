use serde::{Deserialize, Serialize};

/// Health, version and dependency checks. A response type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    pub version: String,
    /// An RFC 3339 timestamp. The type does not validate it.
    pub started_at: String,
    pub checks: Vec<Check>,
}

/// One dependency check. A response type. `detail` may be empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    pub state: State,
    #[serde(default)]
    pub detail: String,
}

/// Health. Closed: an unknown value is a parse error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ok,
    Degraded,
    Down,
}
