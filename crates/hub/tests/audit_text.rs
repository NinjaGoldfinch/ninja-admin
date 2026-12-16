//! P2-03: checked text in audit summaries, the `github_refused` reason and the
//! budget of refused rows with no session.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::{T0, TestClock};
use hub::audit::{Audit, Checked, NewRow, Outcome, REASON_MAX, Reason, SUMMARY_MAX, Summary};
use hub::board::{DeployRow, PROD};
use hub::collectors::github::ReleaseStatuses;
use hub::db::Db;
use hub::deploy_checks::{self, BreakGlassReason, Gate};
use hub::registry::{Deploy, Service};
use hub::sources::github::{CommitStatus, StatusState};

fn service(name: &str) -> Service {
    Service {
        name: name.into(),
        repo: "O/r".into(),
        ingest_host: None,
        admin_url: None,
        release: None,
        deploy: Some(Deploy {
            workflow: "deploy.yml".into(),
            environments: vec!["staging".into(), "prod".into()],
        }),
    }
}

/// A reason that went through the validator, by way of `check`.
fn reason(text: &str) -> BreakGlassReason {
    let svc = service("svc");
    let row = DeployRow {
        service: "svc".into(),
        repo: "O/r".into(),
        latest_release: None,
        staging: None,
        production: None,
        in_progress: vec![],
        contract_version: None,
        behind: false,
        mismatch: false,
    };
    let statuses = vec![ReleaseStatuses {
        tag: "v1.0.0".into(),
        sha: "a".repeat(40),
        staging_smoke: Some(CommitStatus {
            context: "staging/smoke".into(),
            state: StatusState::Failure,
            updated_at: "2026-12-15T10:00:00Z".into(),
        }),
        prod_deployed: None,
    }];
    let req = deploy_checks::Request {
        environment: "prod",
        version: "v1.0.0",
        step_up_fresh: true,
        break_glass: Some(text),
    };
    match deploy_checks::check(&svc, &row, &statuses, &req)
        .unwrap()
        .gate
    {
        Gate::BreakGlass(r) => r,
        other => panic!("{other:?}"),
    }
}

fn db(name: &str) -> (Db, std::path::PathBuf) {
    let path = common::test_dir(name).join("hub.sqlite3");
    (Db::open(&path).unwrap(), path)
}

/// The largest summary a row can have. A row with a run id (an answer or a
/// repeat) has no step; a refused one has no run id.
fn summary_for(r: &BreakGlassReason, with_run: bool) -> (Summary, bool) {
    let (text, cut) = Checked::break_glass(r);
    let longest_service = service(&"s".repeat(63));
    let version = format!("v1.2.3-{}", "a".repeat(57));
    let mut s = Summary::new()
        .checked("service", Checked::service(&longest_service).unwrap())
        .text("env", PROD)
        .checked("version", Checked::version(&version).unwrap())
        .text("gate", "break_glass")
        .checked("reason", text);
    s = if with_run {
        s.int("run_id", i64::MAX).flag("repeat", true)
    } else {
        s.text("step", "token_scope")
            .int("github_status", 599)
            .flag("maybe_started", true)
    };
    if cut {
        s = s.flag("reason_cut", true);
    }
    (s, cut)
}

#[tokio::test]
async fn the_largest_summary_fits_whatever_the_reason_holds() {
    let four_byte = "\u{1D11E}".repeat(300);
    let quotes = "\"".repeat(300);
    let slashes = "\\".repeat(300);
    let mixed = "a\"\\\u{1D11E}".repeat(75);
    let (db, path) = db("audit_text_largest");
    let audit = Arc::new(Audit::new(db, TestClock::new(T0)));
    let cases = [&four_byte, &quotes, &slashes, &mixed]
        .into_iter()
        .flat_map(|t| [(t, true), (t, false)]);
    for (text, with_run) in cases {
        let r = reason(text);
        let (s, cut) = summary_for(&r, with_run);
        assert!(cut, "300 characters of these are over the cap");
        let json = s.to_json();
        assert!(json.len() <= SUMMARY_MAX, "{} bytes", json.len());
        assert!(json.chars().count() <= SUMMARY_MAX);
        assert_ne!(json, r#"{"truncated":true}"#);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["reason_cut"], true);
        let shown = serde_json::to_string(parsed["reason"].as_str().unwrap()).unwrap();
        assert!(
            shown.len() - 2 <= REASON_MAX,
            "escaped form is {}",
            shown.len() - 2
        );
        let id = audit
            .record(NewRow {
                who: Some(1),
                route: "/api/deploys",
                action: "deploy",
                outcome: Outcome::Allowed,
                reason: None,
                status: Some(202),
                summary: s,
            })
            .await
            .expect("the real table takes it");
        let stored: String = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT summary FROM audit WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(stored, json);
    }
}

#[test]
fn a_short_reason_is_kept_whole_and_a_cut_falls_on_a_character() {
    let (text, cut) = Checked::break_glass(&reason("the smoke test is flaky today"));
    assert!(!cut);
    let json = Summary::new().checked("reason", text).to_json();
    assert_eq!(json, r#"{"reason":"the smoke test is flaky today"}"#);
    // 51 four-byte characters are 204 bytes: 50 fit.
    let (text, cut) = Checked::break_glass(&reason(&"\u{1D11E}".repeat(51)));
    assert!(cut);
    let json = Summary::new().checked("reason", text).to_json();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["reason"].as_str().unwrap().chars().count(), 50);
}

#[test]
fn checked_text_has_only_its_three_sources_and_prints_no_text() {
    assert!(Checked::version("v1.2.3").is_some());
    assert!(Checked::version("main").is_none());
    assert!(Checked::version("v1.2.3\n").is_none());
    assert!(Checked::version(&format!("v1.2.3-{}", "a".repeat(80))).is_none());
    assert!(Checked::service(&service(&"s".repeat(65))).is_none());
    assert!(Checked::service(&service("")).is_none());
    let marker = "a reason with a marker 0451";
    let (c, _) = Checked::break_glass(&reason(marker));
    let s = Summary::new().checked("reason", c.clone());
    for shown in [format!("{c:?}"), format!("{s:?}")] {
        assert!(!shown.contains("marker"), "{shown}");
    }
    let note = hub::audit::Note::allowed(None, s);
    assert!(!format!("{note:?}").contains("marker"));
}

#[test]
fn github_refused_is_a_reason_in_the_table_rules() {
    let t = Reason::GithubRefused.as_str();
    assert_eq!(t, "github_refused");
    assert!(t.len() <= 32 && t.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
}

// ---- the budget ----

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn row(who: Option<i64>, outcome: Outcome) -> NewRow {
    NewRow {
        who,
        route: "/api/deploys",
        action: "deploy",
        outcome,
        reason: (outcome == Outcome::Refused).then_some(Reason::NoSession),
        status: (outcome != Outcome::Unfinished).then_some(401),
        summary: Summary::new(),
    }
}

fn rows(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT count(*) FROM audit", [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn refused_rows_with_no_session_stop_at_the_budget_and_one_line_says_how_many() {
    let buf = Buf::default();
    let sub = tracing_subscriber::fmt()
        .with_writer({
            let b = buf.clone();
            move || b.clone()
        })
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(sub);
    let (db, path) = db("audit_text_budget");
    let clock = TestClock::new(T0);
    let audit = Arc::new(Audit::new(db, clock.clone()).with_anon_budget(3));
    let mut written = Vec::new();
    for _ in 0..5 {
        written.push(
            audit
                .record_refusal(row(None, Outcome::Refused))
                .await
                .unwrap(),
        );
    }
    assert_eq!(written, [true, true, true, false, false]);
    assert_eq!(rows(&path), 3);
    // A refusal with a session, a row that is not a refusal and a reserved
    // row with no session are never dropped.
    for _ in 0..5 {
        assert!(
            audit
                .record_refusal(row(Some(1), Outcome::Refused))
                .await
                .unwrap()
        );
    }
    assert!(
        audit
            .record_refusal(row(None, Outcome::Allowed))
            .await
            .unwrap()
    );
    let id = audit.record(row(None, Outcome::Unfinished)).await.unwrap();
    audit
        .finish(
            id,
            Outcome::Refused,
            Some(Reason::Other),
            403,
            None,
            Summary::new(),
        )
        .await
        .unwrap();
    assert_eq!(rows(&path), 3 + 5 + 1 + 1);
    assert!(!String::from_utf8_lossy(&buf.0.lock().unwrap()).contains("budget"));
    // The next minute starts a new count and logs one line.
    clock.advance(60_000);
    assert!(
        audit
            .record_refusal(row(None, Outcome::Refused))
            .await
            .unwrap()
    );
    let log = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
    let lines: Vec<_> = log.lines().filter(|l| l.contains("budget")).collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("dropped=2"), "{}", lines[0]);
    for _ in 0..3 {
        audit
            .record_refusal(row(None, Outcome::Refused))
            .await
            .unwrap();
    }
    let log = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
    assert_eq!(log.lines().filter(|l| l.contains("budget")).count(), 1);
}

#[tokio::test]
async fn the_default_budget_is_thirty_a_minute() {
    assert_eq!(hub::audit::ANON_REFUSED_PER_MINUTE, 30);
    let (db, path) = db("audit_text_default_budget");
    let audit = Arc::new(Audit::new(db, TestClock::new(T0)));
    for _ in 0..40 {
        audit
            .record_refusal(row(None, Outcome::Refused))
            .await
            .unwrap();
    }
    assert_eq!(rows(&path), 30);
}
