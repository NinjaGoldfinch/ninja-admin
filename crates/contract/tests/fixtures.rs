//! Each fixture under `fixtures/contract/` is read into its type and written
//! back. The text must be byte for byte the same.

use std::fs;
use std::path::PathBuf;

use contract::{ActionCall, ActionResult, ErrorBody, Event, Manifest, Metrics, RunState, Status};
use serde::Serialize;
use serde::de::DeserializeOwned;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/contract")
}

fn round_trip<T: Serialize + DeserializeOwned>(name: &str) -> T {
    let path = dir().join(format!("{name}.json"));
    let text =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let value: T =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}.json does not parse: {e}"));
    let written = serde_json::to_string_pretty(&value).expect("serialises") + "\n";
    assert_eq!(written, text, "{name}.json is not written back unchanged");
    value
}

#[test]
fn manifest_round_trips() {
    let m: Manifest = round_trip("manifest");
    assert_eq!(m.contract, contract::CONTRACT_VERSION);
}

#[test]
fn status_round_trips() {
    let _: Status = round_trip("status");
}

#[test]
fn metrics_round_trips() {
    let _: Metrics = round_trip("metrics");
}

#[test]
fn action_call_round_trips() {
    let _: ActionCall = round_trip("action_call");
}

#[test]
fn action_result_round_trips() {
    let r: ActionResult = round_trip("action_result");
    assert_eq!(r.state, RunState::Succeeded);
    assert!(r.result.is_some() && r.error.is_none());
}

#[test]
fn failed_action_result_round_trips() {
    let r: ActionResult = round_trip("action_result_failed");
    assert_eq!(r.state, RunState::Failed);
    assert!(r.result.is_none() && r.error.is_some());
}

#[test]
fn running_action_result_round_trips() {
    let r: ActionResult = round_trip("action_result_running");
    assert_eq!(r.state, RunState::Running);
    assert!(r.result.is_none() && r.error.is_none());
}

#[test]
fn event_round_trips() {
    let _: Event = round_trip("event");
}

#[test]
fn error_body_round_trips() {
    let _: ErrorBody = round_trip("error");
}

#[test]
fn every_fixture_has_a_round_trip_test() {
    let mut names: Vec<String> = fs::read_dir(dir())
        .expect("fixtures/contract exists")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "action_call.json",
            "action_result.json",
            "action_result_failed.json",
            "action_result_running.json",
            "error.json",
            "event.json",
            "manifest.json",
            "metrics.json",
            "status.json",
        ]
    );
}
