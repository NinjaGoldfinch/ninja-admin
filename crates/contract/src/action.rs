use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ErrorDetail;

/// The body of `POST /actions/{id}`. A request type: a field it does not know
/// is an error, and `request_id` is required. `params` may be left out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionCall {
    #[serde(default)]
    pub params: Map<String, Value>,
    /// An opaque string. A UUID is recommended.
    pub request_id: String,
}

/// The answer to an action call, and to `GET /actions/runs/{run_id}`. A
/// response type. Every result carries a `run_id`, a `200` included. `null` and
/// a missing `result` mean the same.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionResult {
    pub run_id: String,
    pub request_id: String,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorDetail>,
}

/// Where a run is. Closed: an unknown value is a parse error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Succeeded,
    Failed,
}
