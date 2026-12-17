//! P2-03: `POST /api/deploys`. Every test runs the hub's public router over a
//! scripted GitHub (`tests/common/fake_backend.rs`) and a fixed clock; the
//! transport tests run `HttpsTransport::dispatch` over a recording wire. No
//! network.

mod common;

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use axum::http::{Method, Request, StatusCode};
use common::fake_backend::{FakeBackend, Rig, board_row, deploy_body, rid, statuses_of};
use hub::deploy_checks::Refusal;
use hub::sources::SourceError;
use hub::sources::github::StatusState;
use hub::sources::github_app::{AppKey, GitHubApp};
use hub::sources::github_rest::{
    DispatchError, DispatchInputs, DispatchRequest, DispatchedRun, Transport,
};
use hub::sources::https::{HttpsTransport, RawAnswer, Wire};
use serde_json::{Value, json};

const MIN: u64 = 60_000;
const NO_WORKFLOWS: &str = "the GitHub App cannot start workflows yet";

fn count(r: &Rig, sql: &str) -> i64 {
    r.conn().query_row(sql, [], |row| row.get(0)).unwrap()
}

fn text_of(r: &Rig, sql: &str) -> String {
    r.conn()
        .query_row(sql, [], |row| row.get::<_, Option<String>>(0))
        .unwrap()
        .unwrap_or_default()
}

fn now(r: &Rig) -> u64 {
    r.clock.0.load(Ordering::SeqCst)
}

// ---- box 1: the route, the dispatch and its audit row ----

#[tokio::test]
async fn a_staging_deploy_sends_one_dispatch_and_answers_with_the_run() {
    let r = Rig::new("dispatch_staging").await;
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    assert_eq!(res.status, StatusCode::ACCEPTED);
    assert_eq!(
        res.json(),
        json!({
            "request_id": rid(1), "service": "riot-proxy", "env": "staging",
            "version": "v1.4.0", "run_id": 7000,
            "run_url": "https://github.com/NinjaGoldfinch/riot-proxy/actions/runs/7000",
        })
    );
    let seen = r.backend.dispatches();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert_eq!(s.repo, "NinjaGoldfinch/riot-proxy");
    assert_eq!(s.workflow, "deploy.yml");
    assert_eq!(s.git_ref, "main");
    assert_eq!((s.env.as_str(), s.version.as_str()), ("staging", "v1.4.0"));
    assert_eq!(s.break_glass, None);
    // The live statuses are read for production on a service with staging only.
    assert_eq!(r.backend.status_calls.load(Ordering::SeqCst), 0);
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("queued"));
    assert_eq!(
        r.deploy_rows(),
        vec![(
            "allowed".to_string(),
            None,
            202,
            json!({"service": "riot-proxy", "env": "staging", "version": "v1.4.0",
                   "gate": "no_gate", "run_id": 7000})
        )]
    );
}

#[tokio::test]
async fn get_and_post_share_the_path_and_a_get_is_never_audited() {
    let r = Rig::new("dispatch_one_path").await;
    let before = r.audit().len();
    let got = common::get_as(&r.hub.public, "/api/deploys", Some(&r.cookie)).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(r.audit().len(), before, "a GET writes no row");
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    assert_eq!(res.status, StatusCode::ACCEPTED);
    assert_eq!(r.audit().len(), before + 1, "a POST writes exactly one row");
    let put = common::send(
        &r.hub.public,
        "PUT",
        "/api/deploys",
        &[
            ("host", common::HOST),
            ("origin", common::ORIGIN),
            ("content-type", "application/json"),
            ("cookie", &r.cookie),
        ],
        vec![],
    )
    .await;
    assert_eq!(put.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn prod_goes_through_the_gate_and_break_glass_is_sent_only_for_that_gate() {
    let r = Rig::new("dispatch_gate").await;
    // Passed staging: no break_glass input.
    let res = r
        .post(&deploy_body("riot-proxy", "prod", "v1.4.0", 1))
        .await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.text());
    assert_eq!(r.backend.dispatches()[0].break_glass, None);
    assert_eq!(r.deploy_rows()[0].3["gate"], "passed");
    assert_eq!(r.backend.status_calls.load(Ordering::SeqCst), 1);
    // Not passed, with a reason: break glass, and the reason goes in the row.
    *r.backend.statuses.lock().unwrap() = Ok(statuses_of(Some(StatusState::Failure)));
    r.clock.advance(MIN);
    r.seed(now(&r));
    let mut body = deploy_body("riot-proxy", "prod", "v1.5.0", 2);
    body["break_glass_reason"] = json!("the smoke test is broken, not the build");
    let held = r.post(&body).await;
    assert_eq!(
        held.status,
        StatusCode::CONFLICT,
        "the first one is still live"
    );
    r.conn()
        .execute("UPDATE dispatches SET state = 'live'", [])
        .unwrap();
    let res = r.post(&body).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.text());
    let seen = r.backend.dispatches();
    assert_eq!(
        seen[1].break_glass.as_deref(),
        Some("the smoke test is broken, not the build")
    );
    let row = r.deploy_rows().pop().unwrap();
    assert_eq!(row.3["gate"], "break_glass");
    assert_eq!(row.3["reason"], "the smoke test is broken, not the build");
    assert!(row.3.get("reason_cut").is_none());
    // The reason is in no other place: not the answer, the table or a snapshot.
    let everything = format!(
        "{}{}{}",
        res.text(),
        text_of(
            &r,
            "SELECT group_concat(coalesce(answer_body,''), '') FROM dispatches"
        ),
        text_of(
            &r,
            "SELECT group_concat(coalesce(body,''), '') FROM snapshots WHERE source = 'runs'"
        ),
    );
    assert!(!everything.contains("smoke test is broken"));
}

#[tokio::test]
async fn a_service_with_no_staging_gets_no_break_glass_input_and_no_reason_is_accepted() {
    let r = Rig::new("dispatch_no_staging").await;
    let res = r
        .post(&deploy_body("ninja-admin", "prod", "v0.4.0", 1))
        .await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.text());
    let seen = r.backend.dispatches();
    assert_eq!(seen[0].git_ref, "main");
    assert_eq!(seen[0].break_glass, None);
    assert_eq!(r.deploy_rows()[0].3["gate"], "no_staging");
    assert_eq!(r.backend.status_calls.load(Ordering::SeqCst), 0);
    r.conn()
        .execute("UPDATE dispatches SET state = 'live'", [])
        .unwrap();
    let mut body = deploy_body("ninja-admin", "prod", "v0.4.1", 2);
    body["break_glass_reason"] = json!("a reason that is long enough");
    let res = r.post(&body).await;
    assert_eq!(res.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(res.json()["error"], "no_gate");
    assert_eq!(
        r.backend.dispatches().len(),
        1,
        "never sent to a workflow without the input"
    );
}

#[tokio::test]
async fn production_needs_a_fresh_step_up_and_staging_does_not() {
    let r = Rig::new("dispatch_step_up").await;
    r.clock.advance(11 * MIN);
    r.seed(now(&r));
    let res = r
        .post(&deploy_body("riot-proxy", "prod", "v1.4.0", 1))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.text(), r#"{"error":"step_up_required"}"#);
    let (outcome, reason, status, summary) = r.deploy_rows().pop().unwrap();
    assert_eq!(
        (outcome.as_str(), reason.as_deref(), status),
        ("refused", Some("step_up_required"), 403)
    );
    assert_eq!(summary["service"], "riot-proxy");
    assert_eq!(summary["env"], "prod");
    assert!(r.backend.dispatches().is_empty());
    assert_eq!(
        count(&r, "SELECT count(*) FROM dispatches"),
        0,
        "a refusal stores nothing"
    );
    // Staging needs none.
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 2))
        .await;
    assert_eq!(res.status, StatusCode::ACCEPTED);
}

// ---- validation, before any GitHub call ----

#[tokio::test]
async fn a_bad_body_or_request_id_is_refused_before_anything_else() {
    let r = Rig::new("dispatch_validation").await;
    let good = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
    let mut cases: Vec<Value> = Vec::new();
    for bad_id in [
        "short",
        &"a".repeat(65),
        "has space 0123456789",
        "under_score_0123456789",
    ] {
        let mut b = good.clone();
        b["request_id"] = json!(bad_id);
        cases.push(b);
    }
    let mut extra = good.clone();
    extra["extra"] = json!(1);
    cases.push(extra);
    cases.push(json!({"service": "riot-proxy"}));
    for (i, body) in cases.iter().enumerate() {
        let res = r.post(body).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(res.text(), r#"{"error":"bad_request"}"#);
        assert_eq!(r.deploy_rows().len(), i + 1);
    }
    let h = [
        ("host", common::HOST),
        ("origin", common::ORIGIN),
        ("content-type", "application/json"),
        ("cookie", r.cookie.as_str()),
    ];
    for body in [vec![b'x'; 5000], b"{".to_vec()] {
        let res = common::send(&r.hub.public, "POST", "/api/deploys", &h, body).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }
    let rows = r.deploy_rows();
    assert_eq!(rows.len(), cases.len() + 2);
    assert!(rows.iter().all(|r| r.1.as_deref() == Some("bad_request")));
    assert_eq!(r.backend.calls(), 0);
}

#[tokio::test]
async fn every_refusal_has_a_fixed_status_and_a_check_failed_row() {
    let r = Rig::new("dispatch_refusals").await;
    let mut n = 0;
    let mut ask = |service: &str, env: &str, version: &str, reason: Option<&str>| {
        n += 1;
        let mut b = deploy_body(service, env, version, n);
        if let Some(t) = reason {
            b["break_glass_reason"] = json!(t);
        }
        b
    };
    // (body, status, error name, text that must not reach the row)
    let cases = [
        (
            ask("nobody", "staging", "v1.0.0", None),
            422,
            "unknown_service",
            "nobody",
        ),
        (
            ask("plain", "staging", "v1.0.0", None),
            422,
            "no_deploy",
            "zzz",
        ),
        (
            ask("riot-proxy", "dev", "v1.0.0", None),
            422,
            "environment",
            "dev",
        ),
        (
            ask("ninja-admin", "staging", "v1.0.0", None),
            422,
            "environment",
            "zzz",
        ),
        (
            ask("riot-proxy", "staging", "1.0.0", None),
            422,
            "version",
            "1.0.0",
        ),
        (
            ask(
                "riot-proxy",
                "staging",
                "v1.0.0",
                Some("a long enough reason"),
            ),
            422,
            "no_gate",
            "long enough",
        ),
        (
            ask("riot-proxy", "prod", "v1.0.0", Some("short")),
            422,
            "break_glass_reason",
            "short",
        ),
    ];
    for (body, status, name, hidden) in &cases {
        let res = r.post(body).await;
        assert_eq!(res.status.as_u16(), *status, "{name}");
        assert_eq!(res.json()["error"], *name);
        let (outcome, reason, st, summary) = r.deploy_rows().pop().unwrap();
        assert_eq!(
            (outcome.as_str(), reason.as_deref(), st),
            ("refused", Some("check_failed"), i64::from(*status))
        );
        assert_eq!(summary["check"], *name);
        assert!(!summary.to_string().contains(hidden), "{name}: {summary}");
    }
    // Not passed staging, and a version live already.
    *r.backend.statuses.lock().unwrap() = Ok(statuses_of(Some(StatusState::Failure)));
    let res = r.post(&ask("riot-proxy", "prod", "v1.0.0", None)).await;
    assert_eq!(
        (res.status.as_u16(), res.json()["error"].clone()),
        (409, json!("not_passed_staging"))
    );
    let mut row = board_row("riot-proxy", common::fake_backend::RIOT);
    row["staging"] = json!({"version": "v1.4.0", "sha": "a".repeat(40), "smoke": null});
    r.hub
        .db
        .put_snapshot(
            "board",
            "deploys/riot-proxy",
            &row.to_string(),
            i64::try_from(common::T0).unwrap(),
        )
        .unwrap();
    let res = r.post(&ask("riot-proxy", "staging", "v1.4.0", None)).await;
    assert_eq!(
        (res.status.as_u16(), res.json()["error"].clone()),
        (409, json!("already_live"))
    );
    assert!(r.backend.dispatches().is_empty());
    // Every refusal of the checks has a fixed status.
    for refusal in Refusal::ALL {
        let s = hub::dispatch::refusal_status(refusal).as_u16();
        let want = match refusal {
            Refusal::StepUpRequired => 403,
            Refusal::AlreadyLive
            | Refusal::UnderWay
            | Refusal::NotPassedStaging
            | Refusal::StatusesUnknown => 409,
            Refusal::NoDeploy
            | Refusal::Environment
            | Refusal::Version
            | Refusal::NoGate
            | Refusal::BreakGlassReason => 422,
        };
        assert_eq!(s, want, "{}", refusal.name());
    }
}

// ---- stale or never-read data ----

#[tokio::test]
async fn a_stale_or_never_read_board_refuses_and_dispatches_nothing() {
    let r = Rig::new("dispatch_stale").await;
    let stale = i64::try_from(common::T0).unwrap() - 4 * 60_000;
    let row = board_row("riot-proxy", common::fake_backend::RIOT).to_string();
    let db = &r.hub.db;
    let exec = |sql: &'static str| {
        r.conn().execute(sql, []).unwrap();
    };
    type Spoil<'a> = Box<dyn Fn() + 'a>;
    let cases: Vec<(&str, Spoil)> = vec![
        (
            "an old board row",
            Box::new(|| {
                db.put_snapshot("board", "deploys/riot-proxy", &row, stale)
                    .unwrap();
            }),
        ),
        (
            "no deployments read",
            Box::new(|| exec("DELETE FROM snapshots WHERE key LIKE 'deployments/%'")),
        ),
        (
            "old deployments",
            Box::new(|| {
                db.put_snapshot(
                    "github",
                    "deployments/NinjaGoldfinch/riot-proxy/staging",
                    "[]",
                    stale,
                )
                .unwrap();
            }),
        ),
        (
            "no repositories",
            Box::new(|| exec("DELETE FROM snapshots WHERE key = 'repos'")),
        ),
        (
            "no board row",
            Box::new(|| exec("DELETE FROM snapshots WHERE source = 'board'")),
        ),
    ];
    for (i, (name, spoil)) in cases.iter().enumerate() {
        r.seed(common::T0);
        spoil();
        let n = u32::try_from(i).unwrap() + 1;
        let res = r
            .post(&deploy_body("riot-proxy", "staging", "v1.4.0", n))
            .await;
        assert_eq!(
            (res.status.as_u16(), res.json()["error"].clone()),
            (503, json!("board_stale")),
            "{name}"
        );
        let (_, reason, status, summary) = r.deploy_rows().pop().unwrap();
        assert_eq!((reason.as_deref(), status), (Some("check_failed"), 503));
        assert_eq!(summary["check"], "board_stale");
    }
    assert!(r.backend.dispatches().is_empty());
    assert_eq!(count(&r, "SELECT count(*) FROM dispatches"), 0);
}

#[tokio::test]
async fn the_statuses_of_a_prod_deploy_are_read_now_and_a_failed_read_refuses() {
    let r = Rig::new("dispatch_statuses").await;
    *r.backend.statuses.lock().unwrap() = Err(SourceError::Unavailable("x".into()));
    let res = r
        .post(&deploy_body("riot-proxy", "prod", "v1.4.0", 1))
        .await;
    assert_eq!(
        (res.status.as_u16(), res.json()["error"].clone()),
        (502, json!("statuses_unread"))
    );
    assert_eq!(r.deploy_rows()[0].1.as_deref(), Some("check_failed"));
    assert_eq!(r.deploy_rows()[0].3["check"], "statuses_unread");
    *r.backend.statuses.lock().unwrap() = Err(SourceError::RateLimited { retry_after: None });
    let res = r
        .post(&deploy_body("riot-proxy", "prod", "v1.4.0", 2))
        .await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    // A version that is live nowhere (a rollback target) passes when its
    // statuses are read at that moment.
    *r.backend.statuses.lock().unwrap() = Ok(statuses_of(Some(StatusState::Success)));
    let res = r
        .post(&deploy_body("riot-proxy", "prod", "v1.4.0", 3))
        .await;
    assert_eq!(res.status, StatusCode::ACCEPTED);
    assert_eq!(r.backend.dispatches().len(), 1);
}

// ---- box 3: idempotency ----

#[tokio::test]
async fn a_repeat_of_a_request_id_starts_nothing_and_answers_the_same_even_after_a_restart() {
    let r = Rig::new("dispatch_repeat").await;
    let body = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
    let first = r.post(&body).await;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    let second = r.post(&body).await;
    assert_eq!((second.status, second.text()), (first.status, first.text()));
    assert_eq!(r.backend.dispatches().len(), 1);
    let rows = r.deploy_rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].3["repeat"], true);
    assert_eq!(rows[1].3["run_id"], 7000);
    // After a restart.
    let again = FakeBackend::new();
    let r2 = r.reopen(&again, common::fake_backend::SERVICES);
    let third = r2.post(&body).await;
    assert_eq!((third.status, third.text()), (first.status, first.text()));
    assert!(again.dispatches().is_empty());
    // The same id with another body is refused.
    let other = deploy_body("riot-proxy", "staging", "v1.4.1", 1);
    let res = r2.post(&other).await;
    assert_eq!(
        (res.status.as_u16(), res.json()["error"].clone()),
        (409, json!("request_id_reused"))
    );
}

#[tokio::test]
async fn two_at_once_for_one_service_and_environment_start_one_dispatch() {
    let r = Rig::new("dispatch_concurrent").await;
    *r.backend.hold.lock().unwrap() = true;
    let first = tokio::spawn({
        let (router, cookie) = (r.hub.public.clone(), r.cookie.clone());
        async move {
            let body = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
            common::post_as(&router, "/api/deploys", Some(&cookie), &body).await
        }
    });
    r.backend.entered.notified().await;
    // Another request id for the same service and environment, and the same one.
    let other = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 2))
        .await;
    assert_eq!(
        (other.status.as_u16(), other.json()["error"].clone()),
        (409, json!("under_way"))
    );
    let same = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    assert_eq!(
        (same.status.as_u16(), same.json()["error"].clone()),
        (409, json!("under_way"))
    );
    r.backend.release.notify_one();
    assert_eq!(first.await.unwrap().status, StatusCode::ACCEPTED);
    assert_eq!(r.backend.dispatches().len(), 1);
}

#[tokio::test]
async fn a_dispatch_outlives_a_request_that_goes_away() {
    let r = Rig::new("dispatch_cancel").await;
    *r.backend.hold.lock().unwrap() = true;
    let task = tokio::spawn({
        let (router, cookie) = (r.hub.public.clone(), r.cookie.clone());
        async move {
            let body = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
            common::post_as(&router, "/api/deploys", Some(&cookie), &body).await
        }
    });
    r.backend.entered.notified().await;
    task.abort();
    let _ = task.await;
    r.backend.release.notify_one();
    for _ in 0..300 {
        if r.state_of(&rid(1)).as_deref() == Some("queued") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("queued"));
    assert_eq!(count(&r, "SELECT run_id FROM dispatches"), 7000);
    // The follower picks the run up.
    r.backend.set_run("in_progress", None);
    r.hub.dispatch.pass(common::T0).await;
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("deploying"));
}

/// `n` refused token requests for riot-proxy/staging, filling the window.
async fn fill_window(r: &Rig, n: u32) {
    *r.backend.dispatch_answer.lock().unwrap() = Err(DispatchError::Refused(422));
    for i in 1..=n {
        let res = r
            .post(&deploy_body("riot-proxy", "staging", "v1.4.0", i))
            .await;
        assert_eq!(res.status, StatusCode::BAD_GATEWAY, "{i}");
    }
}

#[tokio::test]
async fn a_live_pair_at_the_insert_gives_the_slot_back() {
    let r = Rig::new("dispatch_live_gives_back").await;
    fill_window(&r, 9).await;
    r.hub
        .db
        .dispatch_insert(&rid(50), "riot-proxy", "staging", "v1.4.0", None, now(&r))
        .unwrap();
    r.hub
        .db
        .dispatch_set_state(&rid(50), hub::dispatch::RunState::Queued, now(&r))
        .unwrap();
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 10))
        .await;
    assert_eq!(
        (res.status.as_u16(), res.text()),
        (409, r#"{"error":"under_way"}"#.to_string())
    );
    assert_eq!(r.backend.dispatches().len(), 9, "no POST for the live pair");
    let last = r.deploy_rows().pop().unwrap();
    assert_eq!(last.0, "refused");
    assert_eq!(last.1.as_deref(), Some("check_failed"));
    assert_eq!(
        last.3,
        json!({"service": "riot-proxy", "env": "staging", "version": "v1.4.0",
               "check": "under_way", "gate": "no_gate"})
    );
    // The slot came back: a free pair still gets a token, not a 429.
    let res = r
        .post(&deploy_body("riot-proxy", "prod", "v1.4.0", 11))
        .await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    assert_eq!(res.json()["error"], "dispatch_refused");
    assert_eq!(r.backend.dispatches().len(), 10);
}

#[tokio::test]
async fn two_requests_with_one_id_start_one_dispatch_and_give_the_slot_back() {
    let r = Rig::new("dispatch_same_id").await;
    fill_window(&r, 8).await;
    *r.backend.hold.lock().unwrap() = true;
    let spawn_post = |n: u32| {
        let (router, cookie) = (r.hub.public.clone(), r.cookie.clone());
        tokio::spawn(async move {
            let body = deploy_body("riot-proxy", "staging", "v1.4.0", n);
            common::post_as(&router, "/api/deploys", Some(&cookie), &body).await
        })
    };
    // Which of the two is held is not fixed: the one that is not answers
    // 409 under_way, at the lookup or at the insert.
    let (mut a, mut b) = (spawn_post(10), spawn_post(10));
    r.backend.entered.notified().await;
    let (loser, winner) = tokio::select! {
        res = &mut a => (res.unwrap(), b),
        res = &mut b => (res.unwrap(), a),
    };
    assert_eq!(
        (loser.status.as_u16(), loser.json()["error"].clone()),
        (409, json!("under_way"))
    );
    r.backend.release.notify_one();
    let winner = winner.await.unwrap();
    assert_eq!(winner.status, StatusCode::BAD_GATEWAY);
    assert_eq!(winner.json()["error"], "dispatch_refused");
    assert_eq!(r.backend.dispatches().len(), 9, "one POST for the pair");
    // The slot of the second request is back: a free pair gets a token.
    *r.backend.hold.lock().unwrap() = false;
    let res = r
        .post(&deploy_body("riot-proxy", "prod", "v1.4.0", 11))
        .await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    assert_eq!(res.json()["error"], "dispatch_refused");
    assert_eq!(r.backend.dispatches().len(), 10);
    let res = r
        .post(&deploy_body("ninja-admin", "prod", "v1.4.0", 12))
        .await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn dispatch_insert_answers_repeat_and_live_at_the_table() {
    use hub::dispatch::Inserted;
    let r = Rig::new("dispatch_insert_table").await;
    let db = &r.hub.db;
    let insert = |n: u32| {
        db.dispatch_insert(&rid(n), "riot-proxy", "staging", "v1.4.0", None, common::T0)
            .unwrap()
    };
    assert!(matches!(insert(1), Inserted::New));
    match insert(1) {
        Inserted::Repeat(row) => {
            assert_eq!(row.request_id, rid(1));
            assert_eq!(row.state, "dispatching");
        }
        other => panic!("expected a repeat, got {other:?}"),
    }
    assert!(matches!(insert(2), Inserted::Live));
}

#[tokio::test]
async fn a_request_dropped_after_the_hand_off_leaves_a_queued_row() {
    let r = Rig::new("dispatch_dropped_hand_off").await;
    *r.backend.hold.lock().unwrap() = true;
    let task = tokio::spawn({
        let (router, cookie) = (r.hub.public.clone(), r.cookie.clone());
        async move {
            let body = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
            common::post_as(&router, "/api/deploys", Some(&cookie), &body).await
        }
    });
    r.backend.entered.notified().await;
    task.abort();
    let _ = task.await;
    r.backend.release.notify_one();
    for _ in 0..300 {
        if r.state_of(&rid(1)).as_deref() == Some("queued") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("queued"));
    assert_eq!(count(&r, "SELECT run_id FROM dispatches"), 7000);
    r.backend.set_run("in_progress", None);
    r.hub.dispatch.pass(common::T0).await;
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("deploying"));
    *r.backend.hold.lock().unwrap() = false;
    let again = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    assert_eq!(again.status, StatusCode::ACCEPTED);
    assert_eq!(again.json()["run_id"], 7000);
    assert_eq!(r.backend.dispatches().len(), 1);
}

#[tokio::test]
async fn a_dispatch_task_that_panics_leaves_the_row_lost() {
    let r = Rig::new("dispatch_panics").await;
    *r.backend.panic.lock().unwrap() = true;
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    let unknown = json!({
        "error": "dispatch_unknown",
        "message": "GitHub did not answer; check Actions before trying again",
    });
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    assert_eq!(res.json(), unknown);
    let last = r.deploy_rows().pop().unwrap();
    assert_eq!(last.0, "refused");
    assert_eq!(last.1.as_deref(), Some("unavailable"));
    assert_eq!(last.2, 502);
    assert_eq!(last.3["maybe_started"], json!(true));
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("lost"));
    assert_eq!(
        count(
            &r,
            "SELECT count(*) FROM dispatches WHERE state = 'dispatching'"
        ),
        0
    );
    assert_eq!(count(&r, "SELECT answer_status FROM dispatches"), 502);
    assert_eq!(
        serde_json::from_str::<Value>(&text_of(&r, "SELECT answer_body FROM dispatches")).unwrap(),
        unknown
    );
    // A repeat answers the stored 502 and sends nothing.
    let again = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    assert_eq!(
        (again.status, again.json()),
        (StatusCode::BAD_GATEWAY, unknown)
    );
    assert_eq!(r.backend.dispatches().len(), 1);
    // The pair is free: a new request id is not under way.
    *r.backend.panic.lock().unwrap() = false;
    let next = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 2))
        .await;
    assert_eq!(next.status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn a_row_left_in_dispatching_is_lost_after_a_restart_and_nothing_is_sent_for_it() {
    let r = Rig::new("dispatch_recover").await;
    r.hub
        .db
        .dispatch_insert(&rid(1), "riot-proxy", "staging", "v1.4.0", None, common::T0)
        .unwrap();
    let again = FakeBackend::new();
    let r2 = r.reopen(&again, common::fake_backend::SERVICES);
    assert_eq!(r2.state_of(&rid(1)).as_deref(), Some("lost"));
    let res = r2
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    assert_eq!(res.json()["error"], "dispatch_unknown");
    assert!(again.dispatches().is_empty());
}

// ---- box 4: what GitHub refuses ----

#[tokio::test]
async fn each_refusal_by_github_has_a_fixed_text_a_row_and_is_never_retried() {
    use DispatchError::*;
    // error, status, error name, audit reason, row state, step
    let cases: Vec<(DispatchError, u16, &str, &str, &str, &str)> = vec![
        (
            AppCannotDispatch(422),
            503,
            "app_cannot_dispatch",
            "github_refused",
            "refused",
            "token",
        ),
        (
            AppCannotDispatch(403),
            503,
            "app_cannot_dispatch",
            "github_refused",
            "refused",
            "token",
        ),
        (
            AppCannotDispatch(404),
            503,
            "app_cannot_dispatch",
            "github_refused",
            "refused",
            "token",
        ),
        (
            TokenTooWide,
            502,
            "token_refused",
            "github_refused",
            "refused",
            "token_scope",
        ),
        (
            TokenUnavailable(Some(401)),
            502,
            "github_unavailable",
            "unavailable",
            "refused",
            "token",
        ),
        (
            TokenUnavailable(None),
            502,
            "github_unavailable",
            "unavailable",
            "refused",
            "token",
        ),
        (
            Refused(404),
            502,
            "dispatch_refused",
            "github_refused",
            "refused",
            "dispatch",
        ),
        (
            Refused(422),
            502,
            "dispatch_refused",
            "github_refused",
            "refused",
            "dispatch",
        ),
        (
            Unknown(Some(204)),
            502,
            "dispatch_unknown",
            "unavailable",
            "lost",
            "dispatch",
        ),
        (
            Unknown(Some(503)),
            502,
            "dispatch_unknown",
            "unavailable",
            "lost",
            "dispatch",
        ),
        (
            Unknown(Some(302)),
            502,
            "dispatch_unknown",
            "unavailable",
            "lost",
            "dispatch",
        ),
        (
            Unknown(None),
            502,
            "dispatch_unknown",
            "unavailable",
            "lost",
            "dispatch",
        ),
    ];
    for (i, (err, status, name, reason, state, step)) in cases.into_iter().enumerate() {
        let r = Rig::new(&format!("dispatch_github_refuses_{i}")).await;
        *r.backend.dispatch_answer.lock().unwrap() = Err(err);
        let body = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
        let res = r.post(&body).await;
        assert_eq!(res.status.as_u16(), status, "{err:?}");
        assert_eq!(res.json()["error"], name, "{err:?}");
        if name == "app_cannot_dispatch" {
            assert_eq!(res.json()["message"], NO_WORKFLOWS);
        }
        let (outcome, why, st, summary) = r.deploy_rows().pop().unwrap();
        assert_eq!(
            (outcome.as_str(), why.as_deref(), st),
            ("refused", Some(reason), i64::from(status)),
            "{err:?}"
        );
        assert_eq!(summary["step"], step, "{err:?}");
        assert_eq!(
            summary.get("maybe_started").is_some(),
            state == "lost",
            "{err:?}"
        );
        assert_eq!(r.state_of(&rid(1)).as_deref(), Some(state), "{err:?}");
        // A repeat gets the same answer and sends nothing.
        let again = r.post(&body).await;
        assert_eq!(
            (again.status, again.text()),
            (res.status, res.text()),
            "{err:?}"
        );
        assert_eq!(
            r.backend.dispatches().len(),
            1,
            "never a second POST: {err:?}"
        );
    }
}

#[tokio::test]
async fn no_more_than_ten_token_requests_a_minute() {
    let r = Rig::new("dispatch_attempt_limit").await;
    *r.backend.dispatch_answer.lock().unwrap() = Err(DispatchError::Refused(422));
    for n in 1..=10 {
        let res = r
            .post(&deploy_body("riot-proxy", "staging", "v1.4.0", n))
            .await;
        assert_eq!(res.status, StatusCode::BAD_GATEWAY, "{n}");
    }
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 11))
        .await;
    assert_eq!(
        (res.status.as_u16(), res.text()),
        (429, r#"{"error":"rate_limited"}"#.to_string())
    );
    assert_eq!(
        r.deploy_rows().pop().unwrap().1.as_deref(),
        Some("rate_limited")
    );
    assert_eq!(r.backend.dispatches().len(), 10);
    assert_eq!(count(&r, "SELECT count(*) FROM dispatches"), 10);
    r.clock.advance(MIN);
    r.seed(now(&r));
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 12))
        .await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn requests_across_pairs_at_the_limit_cannot_pass_it_together() {
    let r = Rig::new("dispatch_attempt_race").await;
    *r.backend.dispatch_answer.lock().unwrap() = Err(DispatchError::Refused(422));
    for n in 1..=9 {
        let res = r
            .post(&deploy_body("riot-proxy", "staging", "v1.4.0", n))
            .await;
        assert_eq!(res.status, StatusCode::BAD_GATEWAY, "{n}");
    }
    *r.backend.hold.lock().unwrap() = true;
    let spawn_post = |env: &'static str, n: u32| {
        let (router, cookie) = (r.hub.public.clone(), r.cookie.clone());
        tokio::spawn(async move {
            let body = deploy_body("riot-proxy", env, "v1.4.0", n);
            common::post_as(&router, "/api/deploys", Some(&cookie), &body).await
        })
    };
    // Two different pairs at once with one slot left: one takes it and is
    // held at GitHub, the other is refused without a call or a row.
    let a = spawn_post("staging", 10);
    let b = spawn_post("prod", 11);
    r.backend.entered.notified().await;
    r.backend.release.notify_one();
    let (a, b) = (a.await.unwrap(), b.await.unwrap());
    let mut statuses = [a.status.as_u16(), b.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [429, 502]);
    assert_eq!(r.backend.dispatches().len(), 10);
    assert_eq!(count(&r, "SELECT count(*) FROM dispatches"), 10);
}

#[tokio::test]
async fn without_the_github_app_the_route_answers_github_not_set_and_is_audited() {
    let r = Rig::new("dispatch_no_app").await;
    let text =
        common::config_text(&r.path) + &common::auth_config_text() + common::fake_backend::SERVICES;
    let config = hub::config::Config::parse(&text, "t").unwrap();
    let h = hub::startup_with_backend(
        &config,
        &common::secrets_with_setup_code(),
        r.clock.clone(),
        common::FakeRandom::new(),
        None,
    )
    .unwrap();
    let body = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
    let res = common::post_as(&h.public, "/api/deploys", Some(&r.cookie), &body).await;
    assert_eq!(
        (res.status.as_u16(), res.text()),
        (503, r#"{"error":"github_not_set"}"#.to_string())
    );
    let row = r.deploy_rows().pop().unwrap();
    assert_eq!(
        (row.1.as_deref(), row.3),
        (Some("unavailable"), json!({"check": "github_not_set"}))
    );
}

// ---- the per-dispatch token, over a recording wire ----

const MARKER: &str = "marker-dispatch-token-0001";
const READ_MARKER: &str = "marker-read-token-0002";
const FIXTURE_TOKEN: &str =
    include_str!("../../../fixtures/github/app/installations/dispatch-token.json");
const FIXTURE_DISPATCH: &str = include_str!(
    "../../../fixtures/github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/deploy.yml/dispatches.json"
);

#[derive(Clone, Debug)]
struct Sent {
    method: Method,
    uri: String,
    auth: String,
    body: String,
}

#[derive(Clone, Default)]
struct Wired {
    answers: Arc<Mutex<VecDeque<Result<RawAnswer, SourceError>>>>,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Wire for Wired {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send {
        self.sent.lock().unwrap().push(Sent {
            method: request.method().clone(),
            uri: request.uri().to_string(),
            auth: request
                .headers()
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_string())
                .unwrap_or_default(),
            body: String::from_utf8(request.body().clone()).unwrap(),
        });
        let a = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("an answer was scripted");
        async move { a }
    }
}

fn raw(status: u16, body: &str) -> Result<RawAnswer, SourceError> {
    Ok(RawAnswer {
        status,
        headers: Default::default(),
        body: body.as_bytes().to_vec(),
    })
}

fn token_answer(permissions: Value, selection: Option<&str>, repos: Value) -> String {
    let mut v = json!({"token": MARKER, "expires_at": "x"});
    if !permissions.is_null() {
        v["permissions"] = permissions;
    }
    if let Some(s) = selection {
        v["repository_selection"] = json!(s);
    }
    if !repos.is_null() {
        v["repositories"] = repos;
    }
    v.to_string()
}

fn one_repo() -> Value {
    json!([{"name": "riot-proxy", "full_name": "NinjaGoldfinch/riot-proxy"}])
}

fn transport(answers: Vec<Result<RawAnswer, SourceError>>) -> (HttpsTransport<Wired>, Wired) {
    let wire = Wired::default();
    *wire.answers.lock().unwrap() = answers.into();
    let app = GitHubApp {
        client_id: "Iv1.planted".into(),
        installation_id: 42,
        key: AppKey::from_pem(common::KEY_PKCS1).unwrap(),
    };
    (
        HttpsTransport::with_wire(app, wire.clone(), Arc::new(|| 1_800_000_000)),
        wire,
    )
}

fn request(break_glass: Option<&str>) -> DispatchRequest<'_> {
    DispatchRequest {
        repo: "NinjaGoldfinch/riot-proxy",
        workflow: "deploy.yml",
        git_ref: "main",
        inputs: DispatchInputs::Deploy {
            env: "prod",
            version: "v1.4.0",
            break_glass,
        },
    }
}

#[tokio::test]
async fn the_dispatch_token_is_narrow_used_once_and_never_on_a_get() {
    let fixture_token = FIXTURE_TOKEN.replace("<TOKEN>", MARKER);
    let (t, wire) = transport(vec![
        raw(201, &fixture_token),
        raw(200, FIXTURE_DISPATCH),
        raw(
            201,
            &format!(r#"{{"token":"{READ_MARKER}","permissions":{{"metadata":"read"}}}}"#),
        ),
        raw(200, "[]"),
    ]);
    let run = t
        .dispatch(&request(Some("a reason that is long enough")))
        .await
        .unwrap();
    assert_eq!(run, DispatchedRun { run_id: 7000 });
    let sent = wire.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (sent[0].method.clone(), sent[0].uri.as_str()),
        (
            Method::POST,
            "https://api.github.com/app/installations/42/access_tokens"
        )
    );
    assert_eq!(
        serde_json::from_str::<Value>(&sent[0].body).unwrap(),
        json!({"repositories": ["riot-proxy"], "permissions": {"actions": "write"}})
    );
    assert!(!sent[0].auth.contains(MARKER));
    assert_eq!(
        sent[1].uri,
        "https://api.github.com/repos/NinjaGoldfinch/riot-proxy/actions/workflows/deploy.yml/dispatches"
    );
    assert_eq!(sent[1].auth, format!("Bearer {MARKER}"));
    assert_eq!(
        serde_json::from_str::<Value>(&sent[1].body).unwrap(),
        json!({"ref": "main",
               "inputs": {"env": "prod", "version": "v1.4.0",
                          "break_glass": "a reason that is long enough"},
               "return_run_details": true})
    );
    // The read path signs in for itself, and no GET carries the dispatch token.
    t.get("/installation/repositories?per_page=100")
        .await
        .unwrap();
    let sent = wire.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 4);
    assert!(sent[2].body.contains("\"contents\":\"read\""));
    assert_eq!(sent[3].method, Method::GET);
    assert_eq!(sent[3].auth, format!("Bearer {READ_MARKER}"));
    assert!(
        sent.iter()
            .filter(|s| s.method == Method::GET)
            .all(|s| !s.auth.contains(MARKER))
    );
    assert!(sent[..2].iter().all(|s| !s.auth.contains(READ_MARKER)));
}

#[tokio::test]
async fn the_dispatch_body_has_no_break_glass_unless_one_was_given() {
    let (t, wire) = transport(vec![
        raw(201, &FIXTURE_TOKEN.replace("<TOKEN>", MARKER)),
        raw(200, FIXTURE_DISPATCH),
    ]);
    t.dispatch(&request(None)).await.unwrap();
    let body: Value = serde_json::from_str(&wire.sent.lock().unwrap()[1].body).unwrap();
    assert_eq!(body["inputs"], json!({"env": "prod", "version": "v1.4.0"}));
    assert_eq!(body.as_object().unwrap().len(), 3);
}

#[tokio::test]
async fn a_token_that_grants_more_or_other_than_asked_is_refused() {
    let write = json!({"actions": "write"});
    let sel = Some("selected");
    let wide: Vec<(&str, String)> = vec![
        (
            "actions read",
            token_answer(json!({"actions": "read"}), sel, one_repo()),
        ),
        (
            "actions admin",
            token_answer(json!({"actions": "admin"}), sel, one_repo()),
        ),
        (
            "contents read",
            token_answer(
                json!({"actions": "write", "contents": "read"}),
                sel,
                one_repo(),
            ),
        ),
        (
            "contents write",
            token_answer(
                json!({"actions": "write", "contents": "write"}),
                sel,
                one_repo(),
            ),
        ),
        (
            "metadata write",
            token_answer(
                json!({"actions": "write", "metadata": "write"}),
                sel,
                one_repo(),
            ),
        ),
        ("no permissions", token_answer(Value::Null, sel, one_repo())),
        (
            "selection all",
            token_answer(write.clone(), Some("all"), one_repo()),
        ),
        (
            "no selection",
            token_answer(write.clone(), None, one_repo()),
        ),
        (
            "no repositories",
            token_answer(write.clone(), sel, Value::Null),
        ),
        (
            "two repositories",
            token_answer(
                write.clone(),
                sel,
                json!([{"full_name": "NinjaGoldfinch/riot-proxy"},
                       {"full_name": "NinjaGoldfinch/ninja-admin"}]),
            ),
        ),
        (
            "another repository",
            token_answer(
                write.clone(),
                sel,
                json!([{"full_name": "NinjaGoldfinch/other"}]),
            ),
        ),
    ];
    for (name, body) in wide {
        let (t, wire) = transport(vec![raw(201, &body)]);
        let err = t.dispatch(&request(None)).await.unwrap_err();
        assert_eq!(err, DispatchError::TokenTooWide, "{name}");
        assert_eq!(wire.sent.lock().unwrap().len(), 1, "{name}: no dispatch");
        assert!(!format!("{err:?}").contains(MARKER));
    }
    // Case differences in the name are fine, and metadata read is allowed.
    let ok = token_answer(
        json!({"actions": "write", "metadata": "read"}),
        sel,
        json!([{"full_name": "ninjagoldfinch/RIOT-PROXY"}]),
    );
    let (t, _) = transport(vec![raw(201, &ok), raw(200, FIXTURE_DISPATCH)]);
    assert!(t.dispatch(&request(None)).await.is_ok());
}

#[tokio::test]
async fn token_and_dispatch_answers_map_to_errors_and_nothing_is_sent_twice() {
    let good = FIXTURE_TOKEN.replace("<TOKEN>", MARKER);
    for (status, want) in [
        (403, DispatchError::AppCannotDispatch(403)),
        (404, DispatchError::AppCannotDispatch(404)),
        (422, DispatchError::AppCannotDispatch(422)),
        (401, DispatchError::TokenUnavailable(Some(401))),
        (429, DispatchError::TokenUnavailable(Some(429))),
        (500, DispatchError::TokenUnavailable(Some(500))),
    ] {
        let (t, wire) = transport(vec![raw(status, "{}")]);
        assert_eq!(t.dispatch(&request(None)).await.unwrap_err(), want);
        assert_eq!(wire.sent.lock().unwrap().len(), 1, "{status}: no retry");
    }
    let (t, wire) = transport(vec![Err(SourceError::Unavailable("x".into()))]);
    assert_eq!(
        t.dispatch(&request(None)).await.unwrap_err(),
        DispatchError::TokenUnavailable(None)
    );
    assert_eq!(wire.sent.lock().unwrap().len(), 1);
    for (answer, want) in [
        (raw(404, "{}"), DispatchError::Refused(404)),
        (raw(422, "{}"), DispatchError::Refused(422)),
        (raw(204, ""), DispatchError::Unknown(Some(204))),
        (raw(200, "{}"), DispatchError::Unknown(Some(200))),
        (
            raw(200, r#"{"workflow_run_id":0}"#),
            DispatchError::Unknown(Some(200)),
        ),
        (
            raw(200, r#"{"workflow_run_id":"7"}"#),
            DispatchError::Unknown(Some(200)),
        ),
        (
            raw(200, r#"{"workflow_run_id":7.5}"#),
            DispatchError::Unknown(Some(200)),
        ),
        (raw(302, ""), DispatchError::Unknown(Some(302))),
        (raw(500, ""), DispatchError::Unknown(Some(500))),
        (
            Err(SourceError::Unavailable("x".into())),
            DispatchError::Unknown(None),
        ),
    ] {
        let (t, wire) = transport(vec![raw(201, &good), answer]);
        assert_eq!(t.dispatch(&request(None)).await.unwrap_err(), want);
        assert_eq!(wire.sent.lock().unwrap().len(), 2, "{want:?}: one POST");
        assert!(!format!("{want:?}").contains(MARKER));
    }
    // A name that cannot go in a path is refused before anything is sent.
    let (t, wire) = transport(vec![]);
    let mut bad = request(None);
    bad.workflow = "../x.yml";
    assert_eq!(t.dispatch(&bad).await.unwrap_err(), DispatchError::BadName);
    assert!(wire.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_follower_leaves_a_dispatch_in_flight_alone() {
    let r = Rig::new("dispatch_follow_in_flight").await;
    *r.backend.hold.lock().unwrap() = true;
    let body = deploy_body("riot-proxy", "staging", "v1.4.0", 1);
    let first = tokio::spawn({
        let (router, cookie, body) = (r.hub.public.clone(), r.cookie.clone(), body.clone());
        async move { common::post_as(&router, "/api/deploys", Some(&cookie), &body).await }
    });
    r.backend.entered.notified().await;
    r.hub.dispatch.pass(now(&r) + 5_000).await;
    r.hub.dispatch.pass(now(&r) + 10_000).await;
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("dispatching"));
    r.backend.release.notify_one();
    let first = first.await.unwrap();
    assert_eq!(first.status, StatusCode::ACCEPTED);
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("queued"));
    assert_eq!(count(&r, "SELECT run_id FROM dispatches"), 7000);
    let again = r.post(&body).await;
    assert_eq!((again.status, again.text()), (first.status, first.text()));
    assert_eq!(r.backend.dispatches().len(), 1);
}

// ---- the flag form of the inputs (alpha builds) ----

#[test]
fn the_deploy_body_is_exactly_this_text() {
    let body = hub::sources::github_rest::dispatch_body(&request(None)).unwrap();
    assert_eq!(
        body,
        r#"{"inputs":{"env":"prod","version":"v1.4.0"},"ref":"main","return_run_details":true}"#
    );
    let body = hub::sources::github_rest::dispatch_body(&request(Some("a reason"))).unwrap();
    assert_eq!(
        body,
        r#"{"inputs":{"break_glass":"a reason","env":"prod","version":"v1.4.0"},"ref":"main","return_run_details":true}"#
    );
}

fn flag(name: &str) -> DispatchRequest<'_> {
    DispatchRequest {
        repo: "NinjaGoldfinch/kage-recorder",
        workflow: "ci.yml",
        git_ref: "main",
        inputs: DispatchInputs::Flag { name },
    }
}

#[test]
fn the_flag_body_is_the_ref_the_one_input_as_a_string_and_the_run_details() {
    let body = hub::sources::github_rest::dispatch_body(&flag("publish_release")).unwrap();
    assert_eq!(
        body,
        r#"{"inputs":{"publish_release":"true"},"ref":"main","return_run_details":true}"#
    );
    for bad in ["", "1x", "a b", "a\"b", "a/b", &"x".repeat(101)] {
        assert!(
            hub::sources::github_rest::dispatch_body(&flag(bad)).is_err(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn a_flag_dispatch_asks_for_actions_write_on_the_one_repository() {
    let one = token_answer(
        json!({"actions": "write"}),
        Some("selected"),
        json!([{"name": "kage-recorder", "full_name": "NinjaGoldfinch/kage-recorder"}]),
    );
    let (t, wire) = transport(vec![raw(201, &one), raw(200, FIXTURE_DISPATCH)]);
    let run = t.dispatch(&flag("publish_release")).await.unwrap();
    assert_eq!(run, DispatchedRun { run_id: 7000 });
    let sent = wire.sent.lock().unwrap().clone();
    assert_eq!(
        serde_json::from_str::<Value>(&sent[0].body).unwrap(),
        json!({"repositories": ["kage-recorder"], "permissions": {"actions": "write"}})
    );
    assert_eq!(
        sent[1].uri,
        "https://api.github.com/repos/NinjaGoldfinch/kage-recorder/actions/workflows/ci.yml/dispatches"
    );
    assert_eq!(sent[1].auth, format!("Bearer {MARKER}"));
    assert_eq!(
        serde_json::from_str::<Value>(&sent[1].body).unwrap(),
        json!({"ref": "main", "inputs": {"publish_release": "true"}, "return_run_details": true})
    );
}

#[tokio::test]
async fn a_flag_dispatch_refuses_a_token_for_other_repositories() {
    let wide = token_answer(
        json!({"actions": "write"}),
        Some("selected"),
        json!([{"name": "kage-recorder", "full_name": "NinjaGoldfinch/kage-recorder"}, {"name": "other", "full_name": "NinjaGoldfinch/other"}]),
    );
    let (t, wire) = transport(vec![raw(201, &wide)]);
    assert_eq!(
        t.dispatch(&flag("publish_release")).await.unwrap_err(),
        DispatchError::TokenTooWide
    );
    assert_eq!(wire.sent.lock().unwrap().len(), 1);
}
