//! P2-03: the follower. `Dispatch::pass(now)` is called by hand over a
//! scripted GitHub and a fixed clock, so no test sleeps and none opens a
//! connection.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::T0;
use common::fake_backend::{FakeBackend, Rig, SERVICES, deploy_body, rid};
use hub::dispatch::{ROLLBACK_TITLE, RunState, is_rollback};
use hub::sources::SourceError;
use hub::sources::github_rest::{
    Annotation, RunJob, parse_annotations, parse_pending_deployments, parse_run, parse_run_jobs,
};
use serde_json::{Value, json};

const KEY: &str = "run/riot-proxy/staging";
const RUN: &str =
    include_str!("../../../fixtures/github/repos/NinjaGoldfinch/riot-proxy/actions/runs/7000.json");
const PENDING: &str = include_str!(
    "../../../fixtures/github/repos/NinjaGoldfinch/riot-proxy/actions/runs/7000/pending_deployments.json"
);
const JOBS: &str = include_str!(
    "../../../fixtures/github/repos/NinjaGoldfinch/riot-proxy/actions/runs/7000/jobs.json"
);
const ANNOTATIONS: &str = include_str!(
    "../../../fixtures/github/repos/NinjaGoldfinch/riot-proxy/check-runs/8100/annotations.json"
);

async fn started(r: &Rig, n: u32) {
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", n))
        .await;
    assert_eq!(res.status, 202, "{}", res.text());
}

fn snap(r: &Rig) -> Option<(Value, i64)> {
    let s = r.hub.db.snapshot("runs", KEY).unwrap()?;
    Some((
        serde_json::from_str(&s.body?).unwrap(),
        s.fetched_at_ms.unwrap(),
    ))
}

fn state(r: &Rig, n: u32) -> String {
    r.state_of(&rid(n)).unwrap()
}

fn annotation(title: &str, level: &str) -> Annotation {
    Annotation {
        title: Some(title.into()),
        level: Some(level.into()),
    }
}

fn failed_job() -> Vec<RunJob> {
    vec![RunJob {
        conclusion: Some("failure".into()),
        check_run_id: Some(8100),
    }]
}

// ---- box 2: the states ----

#[tokio::test]
async fn a_run_moves_from_queued_to_live_and_each_change_is_a_snapshot() {
    let r = Rig::new("follow_live").await;
    started(&r, 1).await;
    let mut at = T0;
    let mut step = |r: &Rig, status: &str, conclusion: Option<&str>| {
        r.backend.set_run(status, conclusion);
        at += 5_000;
        at
    };
    // Nothing is published until the follower looks.
    assert!(snap(&r).is_none());
    let t = step(&r, "queued", None);
    r.hub.dispatch.pass(t).await;
    let (body, _) = snap(&r).unwrap();
    assert_eq!(
        body,
        json!({
            "service": "riot-proxy", "env": "staging", "version": "v1.4.0",
            "state": "queued", "run_id": 7000,
            "run_url": "https://github.com/NinjaGoldfinch/riot-proxy/actions/runs/7000",
            "request_id": rid(1),
        })
    );
    for (status, conclusion, want) in [
        ("waiting", None, "waiting"),
        ("in_progress", None, "deploying"),
        ("completed", Some("success"), "live"),
    ] {
        let t = step(&r, status, conclusion);
        r.hub.dispatch.pass(t).await;
        assert_eq!(state(&r, 1), want);
        assert_eq!(snap(&r).unwrap().0["state"], want);
    }
    // A final row is not read again.
    let calls = r.backend.run_calls.load(Ordering::SeqCst);
    r.hub.dispatch.pass(at + 5_000).await;
    assert_eq!(r.backend.run_calls.load(Ordering::SeqCst), calls);
    assert_eq!(RunState::parse("live"), Some(RunState::Live));
}

#[tokio::test]
async fn a_failure_is_failed_and_a_rollback_annotation_makes_it_rolled_back() {
    let r = Rig::new("follow_failed").await;
    started(&r, 1).await;
    r.backend.set_run("completed", Some("failure"));
    *r.backend.jobs.lock().unwrap() = Ok(failed_job());
    *r.backend.annotations.lock().unwrap() = Ok(vec![annotation("deploy failed", "failure")]);
    r.hub.dispatch.pass(T0 + 5_000).await;
    assert_eq!(state(&r, 1), "failed");
    assert_eq!(snap(&r).unwrap().0["state"], "failed");
    // A new dispatch whose failed job carries the fixed title.
    started(&r, 2).await;
    *r.backend.annotations.lock().unwrap() = Ok(vec![
        annotation("other", "failure"),
        annotation(ROLLBACK_TITLE, "failure"),
    ]);
    r.hub.dispatch.pass(T0 + 10_000).await;
    assert_eq!(state(&r, 2), "rolled_back");
    assert_eq!(snap(&r).unwrap().0["state"], "rolled_back");
}

#[tokio::test]
async fn only_the_exact_title_at_failure_level_reads_as_a_rollback() {
    assert!(is_rollback(&[annotation(ROLLBACK_TITLE, "failure")]));
    assert!(!is_rollback(&[annotation(ROLLBACK_TITLE, "warning")]));
    assert!(!is_rollback(&[annotation(
        "ninja-deploy rolled back ",
        "failure"
    )]));
    assert!(!is_rollback(&[annotation(
        "Ninja-deploy rolled back",
        "failure"
    )]));
    assert!(!is_rollback(&[Annotation {
        title: None,
        level: Some("failure".into())
    }]));
    assert!(!is_rollback(&[]));
}

#[tokio::test]
async fn the_recorded_answers_parse_and_a_job_of_another_repository_has_no_check_run() {
    let run = parse_run(RUN.as_bytes()).unwrap();
    assert_eq!(
        (run.status.as_str(), run.conclusion.as_deref()),
        ("completed", Some("failure"))
    );
    assert_eq!(parse_pending_deployments(PENDING.as_bytes()).unwrap(), 1);
    let jobs = parse_run_jobs(JOBS.as_bytes(), "NinjaGoldfinch/riot-proxy").unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1].check_run_id, Some(8100));
    assert_eq!(jobs[1].conclusion.as_deref(), Some("failure"));
    let other = parse_run_jobs(JOBS.as_bytes(), "NinjaGoldfinch/other").unwrap();
    assert!(other.iter().all(|j| j.check_run_id.is_none()));
    assert!(is_rollback(
        &parse_annotations(ANNOTATIONS.as_bytes()).unwrap()
    ));
    assert!(parse_run(b"{}").is_err());
    assert!(parse_annotations(b"{}").is_err());
}

#[tokio::test]
async fn the_reads_made_depend_on_the_state_of_the_run() {
    let r = Rig::new("follow_reads").await;
    // No live row: no call at all.
    r.hub.dispatch.pass(T0).await;
    assert_eq!(r.backend.calls(), 0);
    started(&r, 1).await;
    let after_dispatch = r.backend.calls();
    r.backend.set_run("in_progress", None);
    r.hub.dispatch.pass(T0 + 5_000).await;
    assert_eq!(r.backend.calls(), after_dispatch + 1, "one GET of the run");
    for c in [
        &r.backend.pending_calls,
        &r.backend.jobs_calls,
        &r.backend.annotation_calls,
    ] {
        assert_eq!(c.load(Ordering::SeqCst), 0);
    }
    // Waiting reads the pending deployments and is waiting either way.
    r.backend.set_run("waiting", None);
    *r.backend.pending.lock().unwrap() = Err(SourceError::Unavailable("x".into()));
    r.hub.dispatch.pass(T0 + 10_000).await;
    assert_eq!(state(&r, 1), "waiting");
    *r.backend.pending.lock().unwrap() = Ok(0);
    r.hub.dispatch.pass(T0 + 15_000).await;
    assert_eq!(state(&r, 1), "waiting");
    assert_eq!(r.backend.pending_calls.load(Ordering::SeqCst), 2);
    assert_eq!(r.backend.jobs_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_unknown_status_or_a_read_error_changes_nothing() {
    let r = Rig::new("follow_unknown").await;
    started(&r, 1).await;
    r.backend.set_run("in_progress", None);
    r.hub.dispatch.pass(T0 + 5_000).await;
    assert_eq!(state(&r, 1), "deploying");
    r.backend.set_run("something_new", None);
    r.hub.dispatch.pass(T0 + 10_000).await;
    assert_eq!(state(&r, 1), "deploying");
    r.backend.set_run("completed", Some("a_new_conclusion"));
    *r.backend.jobs.lock().unwrap() = Ok(Vec::new());
    r.hub.dispatch.pass(T0 + 15_000).await;
    assert_eq!(
        state(&r, 1),
        "failed",
        "any other conclusion without success is a failure"
    );
    started(&r, 2).await;
    *r.backend.run.lock().unwrap() = Err(SourceError::Unavailable("x".into()));
    r.hub.dispatch.pass(T0 + 20_000).await;
    *r.backend.run.lock().unwrap() = Err(SourceError::Malformed("x".into()));
    r.hub.dispatch.pass(T0 + 25_000).await;
    assert_eq!(state(&r, 2), "queued");
}

#[tokio::test]
async fn a_rate_limit_pauses_the_follower_for_the_time_github_gave() {
    let r = Rig::new("follow_rate_limit").await;
    started(&r, 1).await;
    *r.backend.run.lock().unwrap() = Err(SourceError::RateLimited {
        retry_after: Some(Duration::from_secs(120)),
    });
    r.hub.dispatch.pass(T0 + 5_000).await;
    let calls = r.backend.run_calls.load(Ordering::SeqCst);
    r.backend.set_run("in_progress", None);
    r.hub.dispatch.pass(T0 + 60_000).await;
    assert_eq!(
        r.backend.run_calls.load(Ordering::SeqCst),
        calls,
        "still paused"
    );
    r.hub.dispatch.pass(T0 + 126_000).await;
    assert_eq!(state(&r, 1), "deploying");
    // With no time given the pause is a minute, and at most an hour.
    r.backend.set_run("completed", Some("success"));
    r.hub.dispatch.pass(T0 + 130_000).await;
    assert_eq!(state(&r, 1), "live");
    started(&r, 2).await;
    *r.backend.run.lock().unwrap() = Err(SourceError::RateLimited { retry_after: None });
    r.hub.dispatch.pass(T0 + 200_000).await;
    let calls = r.backend.run_calls.load(Ordering::SeqCst);
    r.hub.dispatch.pass(T0 + 230_000).await;
    assert_eq!(r.backend.run_calls.load(Ordering::SeqCst), calls);
}

#[tokio::test]
async fn three_refusals_in_a_row_make_a_run_lost_and_one_answer_resets_the_count() {
    let r = Rig::new("follow_refused").await;
    started(&r, 1).await;
    *r.backend.run.lock().unwrap() = Err(SourceError::Refused("x".into()));
    r.hub.dispatch.pass(T0 + 5_000).await;
    r.hub.dispatch.pass(T0 + 10_000).await;
    r.backend.set_run("in_progress", None);
    r.hub.dispatch.pass(T0 + 15_000).await;
    assert_eq!(state(&r, 1), "deploying");
    *r.backend.run.lock().unwrap() = Err(SourceError::Refused("x".into()));
    for i in 4..=6 {
        r.hub.dispatch.pass(T0 + i * 5_000).await;
    }
    assert_eq!(state(&r, 1), "lost");
    assert_eq!(snap(&r).unwrap().0["state"], "lost");
}

#[tokio::test]
async fn failed_is_final_only_after_the_annotations_were_read_or_three_passes_failed() {
    let r = Rig::new("follow_annotations").await;
    started(&r, 1).await;
    r.backend.set_run("completed", Some("failure"));
    *r.backend.jobs.lock().unwrap() = Err(SourceError::Unavailable("x".into()));
    r.hub.dispatch.pass(T0 + 5_000).await;
    r.hub.dispatch.pass(T0 + 10_000).await;
    assert_eq!(state(&r, 1), "queued", "not decided yet");
    r.hub.dispatch.pass(T0 + 15_000).await;
    assert_eq!(state(&r, 1), "failed");
    // An annotations read that fails also counts; one that answers decides.
    started(&r, 2).await;
    *r.backend.jobs.lock().unwrap() = Ok(failed_job());
    *r.backend.annotations.lock().unwrap() = Err(SourceError::Unavailable("x".into()));
    r.hub.dispatch.pass(T0 + 20_000).await;
    assert_eq!(state(&r, 2), "queued");
    *r.backend.annotations.lock().unwrap() = Ok(vec![annotation(ROLLBACK_TITLE, "failure")]);
    r.hub.dispatch.pass(T0 + 25_000).await;
    assert_eq!(state(&r, 2), "rolled_back");
}

// ---- restart, config and age ----

#[tokio::test]
async fn following_survives_a_restart() {
    let r = Rig::new("follow_restart").await;
    started(&r, 1).await;
    r.backend.set_run("in_progress", None);
    r.hub.dispatch.pass(T0 + 5_000).await;
    assert_eq!(state(&r, 1), "deploying");
    let again = FakeBackend::new();
    let r2 = r.reopen(&again, SERVICES);
    assert_eq!(state(&r2, 1), "deploying");
    again.set_run("completed", Some("success"));
    r2.hub.dispatch.pass(T0 + 10_000).await;
    assert_eq!(again.run_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state(&r2, 1), "live");
    assert_eq!(snap(&r2).unwrap().0["state"], "live");
}

#[tokio::test]
async fn a_row_of_a_service_that_left_the_config_or_one_older_than_35_days_is_lost() {
    let r = Rig::new("follow_config").await;
    started(&r, 1).await;
    let only_admin = "\n[[service]]\nname = \"ninja-admin\"\nrepo = \"NinjaGoldfinch/ninja-admin\"\n\
                      deploy = { workflow = \"deploy.yml\", environments = [\"prod\"] }\n";
    let again = FakeBackend::new();
    let r2 = r.reopen(&again, only_admin);
    r2.hub.dispatch.pass(T0 + 5_000).await;
    assert_eq!(state(&r2, 1), "lost");
    assert_eq!(again.run_calls.load(Ordering::SeqCst), 0);
    assert!(
        snap(&r2).is_none(),
        "the snapshot of a service that left is pruned"
    );
    // Age.
    let old = Rig::new("follow_age").await;
    started(&old, 1).await;
    old.hub.dispatch.pass(T0 + 36 * common::DAY).await;
    assert_eq!(state(&old, 1), "lost");
}

#[tokio::test]
async fn the_snapshot_is_put_again_every_minute_even_with_no_live_run() {
    let r = Rig::new("follow_reput").await;
    started(&r, 1).await;
    r.backend.set_run("completed", Some("success"));
    r.hub.dispatch.pass(T0 + 5_000).await;
    let first = snap(&r).unwrap().1;
    r.hub.dispatch.pass(T0 + 30_000).await;
    assert_eq!(snap(&r).unwrap().1, first, "not before a minute");
    r.hub.dispatch.pass(T0 + 70_000).await;
    assert_eq!(snap(&r).unwrap().1, i64::try_from(T0 + 70_000).unwrap());
    // The body has exactly these keys and no text from GitHub.
    let (body, _) = snap(&r).unwrap();
    let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "env",
            "request_id",
            "run_id",
            "run_url",
            "service",
            "state",
            "version"
        ]
    );
    // A refused dispatch is not a run: the earlier one stays the latest.
    *r.backend.dispatch_answer.lock().unwrap() =
        Err(hub::sources::github_rest::DispatchError::Refused(422));
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.1", 2))
        .await;
    assert_eq!(res.status, 502);
    r.hub.dispatch.pass(T0 + 75_000).await;
    assert_eq!(snap(&r).unwrap().0["request_id"], rid(1));
}

#[tokio::test]
async fn the_runs_topic_is_streamed_as_deploys() {
    assert_eq!(hub::stream::topic("runs", KEY), Some("deploys"));
    assert_eq!(hub::stream::topic("runs", "other/x"), None);
    assert!(hub::stream::Intervals::default().get("runs").is_some());
}
