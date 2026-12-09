use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The JSON in the `data:` line of one SSE event. A response type. `id` is
/// also sent in the SSE `id:` field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: u64,
    pub kind: String,
    /// An RFC 3339 timestamp. The type does not validate it.
    pub at: String,
    pub data: Value,
}
