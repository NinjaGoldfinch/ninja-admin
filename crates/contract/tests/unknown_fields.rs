//! A response type ignores a field it does not know. A request type refuses it.
//! Two value sets are open and the rest are closed.

use contract::{
    ActionCall, ActionResult, Capability, ErrorBody, Event, Manifest, MetricKind, Metrics, Status,
};
use serde_json::{Value, json};

fn parses<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap_or_else(|e| panic!("should parse: {e}"))
}

fn manifest_json() -> Value {
    json!({
        "contract": "1", "service": "s", "version": "v1", "commit": "<sha>",
        "built_at": "2026-12-01T00:00:00Z",
        "capabilities": ["status"],
        "metrics": [{ "id": "m", "label": "M", "kind": "gauge", "unit": "count" }],
        "actions": [{ "id": "a", "label": "A", "danger": "none", "params": {} }]
    })
}

fn status_json() -> Value {
    json!({
        "state": "ok", "version": "v1", "started_at": "2026-12-01T00:00:00Z",
        "checks": [{ "id": "db", "state": "ok", "detail": "" }]
    })
}

#[test]
fn manifest_ignores_unknown_fields_at_every_level() {
    let mut v = manifest_json();
    v["future_field"] = json!(1);
    v["metrics"][0]["future_field"] = json!(1);
    v["actions"][0]["future_field"] = json!(1);
    let _: Manifest = parses(v);
}

#[test]
fn status_ignores_unknown_fields_including_in_a_check() {
    let mut v = status_json();
    v["future_field"] = json!(1);
    v["checks"][0]["future_field"] = json!(1);
    let _: Status = parses(v);
}

#[test]
fn metrics_ignores_unknown_fields() {
    let _: Metrics = parses(json!({
        "at": "t", "future_field": 1,
        "values": [{ "id": "m", "value": 1, "future_field": 1 }]
    }));
}

#[test]
fn action_result_ignores_unknown_fields() {
    let r: ActionResult = parses(json!({
        "run_id": "r", "request_id": "q", "state": "running", "future_field": 1
    }));
    assert!(r.result.is_none());
}

#[test]
fn event_ignores_unknown_fields() {
    let _: Event = parses(json!({
        "id": 1, "kind": "k", "at": "t", "data": null, "future_field": 1
    }));
}

#[test]
fn error_body_ignores_unknown_fields() {
    let _: ErrorBody = parses(json!({
        "error": { "code": "c", "message": "m", "future_field": 1 }, "future_field": 1
    }));
}

#[test]
fn action_call_refuses_an_unknown_field_and_names_it() {
    let err = serde_json::from_value::<ActionCall>(json!({
        "params": {}, "request_id": "q", "future_field": 1
    }))
    .unwrap_err();
    assert!(err.to_string().contains("future_field"), "{err}");
}

#[test]
fn action_call_needs_a_request_id() {
    assert!(serde_json::from_value::<ActionCall>(json!({ "params": {} })).is_err());
}

#[test]
fn action_call_params_may_be_left_out() {
    let call: ActionCall = parses(json!({ "request_id": "q" }));
    assert!(call.params.is_empty());
}

#[test]
fn unknown_capability_and_metric_kind_are_kept() {
    let mut v = manifest_json();
    v["capabilities"] = json!(["status", "future_capability"]);
    v["metrics"][0]["kind"] = json!("histogram");
    let m: Manifest = parses(v.clone());
    assert_eq!(
        m.capabilities[1],
        Capability::Other("future_capability".into())
    );
    assert_eq!(m.metrics[0].kind, MetricKind::Other("histogram".into()));
    assert_eq!(serde_json::to_value(&m).unwrap(), v);
}

#[test]
fn unknown_danger_is_refused() {
    let mut v = manifest_json();
    v["actions"][0]["danger"] = json!("future_level");
    assert!(serde_json::from_value::<Manifest>(v).is_err());
}

#[test]
fn unknown_state_is_refused() {
    let mut v = status_json();
    v["state"] = json!("future_state");
    assert!(serde_json::from_value::<Status>(v).is_err());
    let mut v = status_json();
    v["checks"][0]["state"] = json!("future_state");
    assert!(serde_json::from_value::<Status>(v).is_err());
}

#[test]
fn unknown_run_state_is_refused() {
    let v = json!({ "run_id": "r", "request_id": "q", "state": "future_state" });
    assert!(serde_json::from_value::<ActionResult>(v).is_err());
}
