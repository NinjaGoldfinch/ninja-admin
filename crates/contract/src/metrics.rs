use serde::{Deserialize, Serialize};
use serde_json::Number;

/// The current values of the declared metrics. A response type. The shape was
/// chosen in P0-04.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    /// An RFC 3339 timestamp. The type does not validate it.
    pub at: String,
    pub values: Vec<MetricValue>,
}

/// One value, for the metric with this `id`. A response type. A `Number`
/// keeps `1234` as `1234` on a round trip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricValue {
    pub id: String,
    pub value: Number,
}
