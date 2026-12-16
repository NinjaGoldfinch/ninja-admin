//! P2-05: Discord lines. Box 1: a line is queued once for each final state of
//! a dispatch the panel started. Box 2: the sender, over a fake wire and a
//! clock moved by hand, retries with a pause and never blocks a deploy. Box 3:
//! the webhook URL is a secret and appears nowhere. No test starts the real
//! sender or opens a connection.

mod common;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, Method, Request};
use common::fake_backend::{Rig, deploy_body, rid};
use common::{T0, TestClock};
use hub::db::Db;
use hub::dispatch::RunState;
use hub::notify::{self, OutboxRow, Sender};
use hub::secrets::{DISCORD_WEBHOOK_VAR, DiscordWebhook, SETUP_CODE_VAR, Secrets, SecretsReason};
use hub::sources::SourceError;
use hub::sources::github_rest::{Annotation, RunJob};
use hub::sources::https::{DiscordWire, RawAnswer, Wire, check_discord_request};
use serde_json::json;
use tokio::sync::Notify;

// ---- the log ----

thread_local! {
    static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

struct Buf;

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        LOG.with_borrow_mut(|l| l.extend_from_slice(b));
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One global TRACE subscriber whose writer appends to a thread-local buffer
/// (see tests/secrets.rs). Every test that can reach a tracing call installs it
/// first.
fn capture() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(|| Buf)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
    });
    LOG.with_borrow_mut(Vec::clear);
}

fn captured() -> String {
    LOG.with_borrow(|l| String::from_utf8(l.clone()).unwrap())
}

// ---- the marker ----

/// A made-up id and token, put together at run time so that no whole webhook
/// URL stands in a file of the repository.
const ID: &str = "424242424242";

fn token() -> String {
    ["Zq9", "MARK", "ERtok", "Aa1_-", "0123456789abcdefghij"].concat()
}

fn marker_url(host: &str) -> String {
    format!("{}://{host}/api/{}/{ID}/{}", "https", "webhooks", token())
}

fn expected_url() -> String {
    format!(
        "https://discord.com/api/webhooks/{ID}/{}?wait=true",
        token()
    )
}

fn webhook(host: &str) -> DiscordWebhook {
    DiscordWebhook::parse(&marker_url(host)).unwrap()
}

fn assert_clean(text: &str, what: &str) {
    for needle in [token(), ID.to_string(), marker_url("discord.com")] {
        assert!(!text.contains(&needle), "{what} holds the marker: {needle}");
    }
}

fn secrets_with(url: Option<&str>) -> Secrets {
    Secrets::from_lookup(|k| match k {
        SETUP_CODE_VAR => Some(common::sha256_hex(common::SETUP_CODE)),
        DISCORD_WEBHOOK_VAR => url.map(str::to_string),
        _ => None,
    })
    .unwrap()
}

// ---- a fake wire ----

enum Next {
    Answer(u16, Option<(&'static str, String)>, String),
    Fail,
}

#[derive(Clone, Debug)]
struct Sent {
    method: Method,
    uri: String,
    headers: Vec<(String, String)>,
    body: String,
}

struct Inner {
    script: Mutex<VecDeque<Next>>,
    fallback: AtomicU16,
    seen: Mutex<Vec<Sent>>,
    stuck: AtomicBool,
}

#[derive(Clone)]
struct Shared(Arc<Inner>);

impl Shared {
    fn new() -> Shared {
        Shared(Arc::new(Inner {
            script: Mutex::new(VecDeque::new()),
            fallback: AtomicU16::new(204),
            seen: Mutex::new(Vec::new()),
            stuck: AtomicBool::new(false),
        }))
    }
    fn fallback(&self, status: u16) {
        self.0.fallback.store(status, Ordering::SeqCst);
    }
    fn push(&self, n: Next) {
        self.0.script.lock().unwrap().push_back(n);
    }
    fn sent(&self) -> Vec<Sent> {
        self.0.seen.lock().unwrap().clone()
    }
    fn count(&self) -> usize {
        self.0.seen.lock().unwrap().len()
    }
}

fn raw(status: u16, header: Option<(&'static str, String)>, body: &str) -> RawAnswer {
    let mut headers = HeaderMap::new();
    if let Some((k, v)) = header {
        headers.insert(k, HeaderValue::from_str(&v).unwrap());
    }
    RawAnswer {
        status,
        headers,
        body: body.as_bytes().to_vec(),
    }
}

impl Wire for Shared {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send {
        let w = self.0.clone();
        async move {
            let (parts, body) = request.into_parts();
            w.seen.lock().unwrap().push(Sent {
                method: parts.method.clone(),
                uri: parts.uri.to_string(),
                headers: parts
                    .headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
                    .collect(),
                body: String::from_utf8(body).unwrap(),
            });
            if w.stuck.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            let next = w.script.lock().unwrap().pop_front();
            match next {
                Some(Next::Fail) => Err(SourceError::Unavailable("cannot reach Discord".into())),
                Some(Next::Answer(s, h, b)) => Ok(raw(s, h, &b)),
                None => Ok(raw(w.fallback.load(Ordering::SeqCst), None, "")),
            }
        }
    }
}

// ---- a database with lines in it ----

fn fresh_db(name: &str) -> (Db, PathBuf) {
    let path = common::test_dir(name).join("hub.sqlite3");
    (Db::open(&path).unwrap(), path)
}

fn put(path: &Path, n: u32, state: &str, queued_at: u64) {
    rusqlite::Connection::open(path)
        .unwrap()
        .execute(
            "INSERT INTO discord_outbox (request_id, state, body, queued_at_ms, next_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params![
                rid(n),
                state,
                format!("Deploy: line {n}"),
                i64::try_from(queued_at).unwrap()
            ],
        )
        .unwrap();
}

fn sender(db: &Db, wire: &Shared, clock: &Arc<TestClock>) -> Sender<Shared> {
    Sender::with_wire(
        db.clone(),
        webhook("discord.com"),
        wire.clone(),
        clock.clone(),
        Arc::new(Notify::new()),
    )
}

fn rows(db: &Db) -> Vec<OutboxRow> {
    db.outbox_rows().unwrap()
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap()
}

// ---- a rig that follows runs ----

const RUN: &str = "https://github.com/NinjaGoldfinch/riot-proxy/actions/runs/7000";

/// Starts a dispatch and returns its answer's `run_url`.
async fn start(r: &Rig, n: u32) -> String {
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", n))
        .await;
    assert_eq!(res.status, 202, "{}", res.text());
    res.json()["run_url"].as_str().unwrap().to_string()
}

async fn finish(r: &Rig, n: u32, how: &str, at: u64) -> String {
    let url = start(r, n).await;
    match how {
        "live" => r.backend.set_run("completed", Some("success")),
        _ => {
            r.backend.set_run("completed", Some("failure"));
            *r.backend.jobs.lock().unwrap() = Ok(vec![RunJob {
                conclusion: Some("failure".into()),
                check_run_id: Some(8100),
            }]);
            let title = if how == "rolled_back" {
                hub::dispatch::ROLLBACK_TITLE
            } else {
                "deploy failed"
            };
            *r.backend.annotations.lock().unwrap() = Ok(vec![Annotation {
                title: Some(title.into()),
                level: Some("failure".into()),
            }]);
        }
    }
    r.hub.dispatch.pass(at).await;
    assert_eq!(r.state_of(&rid(n)).as_deref(), Some(how));
    url
}

// ======== box 1: the line is queued once ========

#[test]
fn the_line_is_fixed_text_for_the_three_final_states_only() {
    let url = "https://github.com/o/r/actions/runs/9";
    let l = |env, ver, state| notify::line("svc", env, ver, state, url);
    assert_eq!(
        l("staging", "v1.2.3", RunState::Live).unwrap(),
        "Deploy: svc v1.2.3 is live on staging. <https://github.com/o/r/actions/runs/9>"
    );
    assert_eq!(
        l("prod", "v1.2.3", RunState::Failed).unwrap(),
        "Deploy: svc v1.2.3 failed on production. <https://github.com/o/r/actions/runs/9>"
    );
    assert_eq!(
        l("prod", "v1.2.3-rc.1", RunState::RolledBack).unwrap(),
        "Deploy: svc v1.2.3-rc.1 was rolled back on production. <https://github.com/o/r/actions/runs/9>"
    );
    for s in [
        RunState::Dispatching,
        RunState::Queued,
        RunState::Waiting,
        RunState::Deploying,
        RunState::Refused,
        RunState::Lost,
    ] {
        assert_eq!(l("staging", "v1.2.3", s), None, "{s:?}");
    }
    // A part that fails its check makes no line.
    assert_eq!(l("dev", "v1.2.3", RunState::Live), None);
    assert_eq!(l("staging", "latest", RunState::Live), None);
    assert_eq!(l("staging", "v1.2.3 @everyone", RunState::Live), None);
}

#[test]
fn the_payload_is_exact_and_parses_no_mention() {
    assert_eq!(
        notify::payload("Deploy: x"),
        r#"{"content": "Deploy: x", "allowed_mentions": {"parse": []}, "flags": 4}"#
    );
    let v: serde_json::Value = serde_json::from_str(&notify::payload("a \"q\" <b>\n")).unwrap();
    assert_eq!(
        v,
        json!({"content": "a \"q\" <b>\n", "allowed_mentions": {"parse": []}, "flags": 4})
    );
    assert_eq!(v["allowed_mentions"]["parse"], json!([]));
}

#[tokio::test]
async fn each_final_state_queues_one_line_with_the_exact_text_and_the_run_link() {
    capture();
    let r = Rig::with_secrets(
        "discord_queue",
        &secrets_with(Some(&marker_url("discord.com"))),
    )
    .await;
    assert!(r.hub.runs_discord());
    assert!(captured().contains("Discord lines are on"));
    let mut urls = Vec::new();
    for (n, how) in [(1, "live"), (2, "failed"), (3, "rolled_back")] {
        urls.push(finish(&r, n, how, T0 + 5_000 * u64::from(n)).await);
    }
    let want = [
        ("live", "is live on"),
        ("failed", "failed on"),
        ("rolled_back", "was rolled back on"),
    ];
    let got = rows(&r.hub.db);
    assert_eq!(got.len(), 3);
    for (i, (state, what)) in want.iter().enumerate() {
        assert_eq!(got[i].request_id, rid(u32::try_from(i).unwrap() + 1));
        assert_eq!(got[i].state, *state);
        assert_eq!(
            got[i].body,
            format!("Deploy: riot-proxy v1.4.0 {what} staging. <{RUN}>")
        );
        // The link is the one P2-03 gave in its answer.
        assert_eq!(urls[i], RUN);
        assert_eq!((got[i].outcome.as_str(), got[i].attempts), ("pending", 0));
    }
}

#[tokio::test]
async fn a_final_state_queues_at_most_one_line_across_passes_calls_and_a_restart() {
    capture();
    let secrets = secrets_with(Some(&marker_url("discord.com")));
    let r = Rig::with_secrets("discord_once", &secrets).await;
    finish(&r, 1, "live", T0 + 5_000).await;
    assert_eq!(rows(&r.hub.db).len(), 1);
    r.hub.dispatch.pass(T0 + 10_000).await;
    r.hub.dispatch.pass(T0 + 15_000).await;
    // A second call on the final row changes nothing and queues nothing.
    let done = r
        .hub
        .db
        .dispatch_set_final(&rid(1), RunState::Live, T0 + 20_000, "Deploy: again")
        .unwrap();
    assert!(!done.changed && !done.line_failed);
    let again = r
        .hub
        .db
        .dispatch_set_final(&rid(1), RunState::Failed, T0 + 20_000, "Deploy: failed")
        .unwrap();
    assert!(!again.changed);
    assert_eq!(rows(&r.hub.db).len(), 1);
    // A restart on the same file.
    let b = r.backend.clone();
    let r2 = r.reopen_with(&b, common::fake_backend::SERVICES, &secrets);
    r2.hub.dispatch.pass(T0 + 30_000).await;
    assert_eq!(rows(&r2.hub.db).len(), 1);
    // The key itself: a direct duplicate is ignored, a plain one is refused.
    let c = r2.conn();
    let sql = "INSERT INTO discord_outbox (request_id, state, body, queued_at_ms, next_at_ms) \
               VALUES (?1, 'live', 'x', 1, 1)";
    assert!(c.execute(sql, [rid(1)]).is_err());
    let n = c
        .execute(
            &format!("{sql} ON CONFLICT (request_id, state) DO NOTHING"),
            [rid(1)],
        )
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(rows(&r2.hub.db).len(), 1);
}

#[tokio::test]
async fn refused_and_lost_runs_and_other_paths_queue_nothing() {
    capture();
    let r = Rig::with_secrets(
        "discord_refused",
        &secrets_with(Some(&marker_url("discord.com"))),
    )
    .await;
    // Refused by GitHub.
    *r.backend.dispatch_answer.lock().unwrap() =
        Err(hub::sources::github_rest::DispatchError::Refused(422));
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 1))
        .await;
    assert_eq!(res.status, 502);
    assert_eq!(r.state_of(&rid(1)).as_deref(), Some("refused"));
    // Lost: GitHub did not answer.
    *r.backend.dispatch_answer.lock().unwrap() =
        Err(hub::sources::github_rest::DispatchError::Unknown(None));
    let res = r
        .post(&deploy_body("riot-proxy", "staging", "v1.4.0", 2))
        .await;
    assert_eq!(res.status, 502);
    assert_eq!(r.state_of(&rid(2)).as_deref(), Some("lost"));
    // A row left in `dispatching` by a stop becomes lost.
    r.hub
        .db
        .dispatch_insert(&rid(3), "riot-proxy", "staging", "v1.4.0", None, T0)
        .unwrap();
    assert_eq!(r.hub.db.dispatch_recover(T0).unwrap(), 1);
    r.hub.dispatch.pass(T0 + 5_000).await;
    // A row whose update changed nothing queues nothing.
    let done = r
        .hub
        .db
        .dispatch_set_final(&rid(99), RunState::Live, T0, "Deploy: x")
        .unwrap();
    assert!(!done.changed);
    assert!(rows(&r.hub.db).is_empty());
}

#[tokio::test]
async fn with_no_webhook_nothing_is_queued_and_no_sender_is_built() {
    capture();
    let r = Rig::with_secrets("discord_unset", &secrets_with(None)).await;
    assert!(!r.hub.runs_discord());
    let log = captured();
    assert!(
        log.contains("NINJA_ADMIN_HUB_DISCORD_WEBHOOK_URL is not set: no Discord lines"),
        "{log}"
    );
    finish(&r, 1, "live", T0 + 5_000).await;
    assert!(rows(&r.hub.db).is_empty());
    // A blank value is unset.
    let blank = secrets_with(Some("  "));
    assert!(!blank.discord_webhook_set());
}

#[tokio::test]
async fn the_state_change_wins_when_the_line_cannot_be_queued() {
    capture();
    let r = Rig::with_secrets(
        "discord_state_wins",
        &secrets_with(Some(&marker_url("discord.com"))),
    )
    .await;
    r.hub
        .db
        .dispatch_insert(&rid(7), "riot-proxy", "staging", "v1.4.0", None, T0)
        .unwrap();
    // An empty line breaks the table's CHECK.
    let done = r
        .hub
        .db
        .dispatch_set_final(&rid(7), RunState::Live, T0 + 1, "")
        .unwrap();
    assert!(done.changed && done.line_failed);
    assert_eq!(r.state_of(&rid(7)).as_deref(), Some("live"));
    assert!(rows(&r.hub.db).is_empty());
}

#[tokio::test]
async fn a_break_glass_reason_and_the_request_id_are_not_in_the_line() {
    capture();
    let r = Rig::with_secrets(
        "discord_break_glass",
        &secrets_with(Some(&marker_url("discord.com"))),
    )
    .await;
    *r.backend.statuses.lock().unwrap() = Ok(common::fake_backend::statuses_of(Some(
        hub::sources::github::StatusState::Failure,
    )));
    let reason = "reason-marker: the smoke test is broken";
    let mut body = deploy_body("riot-proxy", "prod", "v1.5.0", 1);
    body["break_glass_reason"] = json!(reason);
    let res = r.post(&body).await;
    assert_eq!(res.status, 202, "{}", res.text());
    r.backend.set_run("completed", Some("success"));
    r.hub.dispatch.pass(T0 + 5_000).await;
    let got = rows(&r.hub.db);
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0].body,
        format!("Deploy: riot-proxy v1.5.0 is live on production. <{RUN}>")
    );
    let all = format!("{}{}", got[0].body, notify::payload(&got[0].body));
    assert!(
        !all.contains("reason-marker") && !all.contains(&rid(1)),
        "{all}"
    );
    assert!(!format!("{got:?}").contains("reason-marker"));
    assert!(!got[0].body.contains("who"));
}

// ======== box 2: the sender ========

#[tokio::test]
async fn a_2xx_marks_the_line_sent_and_the_request_is_exact() {
    capture();
    for host in ["discord.com", "discordapp.com"] {
        let (db, path) = fresh_db(&format!("discord_sent_{host}"));
        let clock = TestClock::new(T0);
        put(&path, 1, "live", T0);
        let wire = Shared::new();
        let s = Sender::with_wire(
            db.clone(),
            webhook(host),
            wire.clone(),
            clock.clone(),
            Arc::new(Notify::new()),
        );
        assert_eq!(s.step().await, Duration::ZERO);
        let got = rows(&db);
        assert_eq!(got[0].outcome, "sent");
        assert_eq!(got[0].done_at_ms, Some(i64::try_from(T0).unwrap()));
        let seen = wire.sent();
        assert_eq!(seen.len(), 1);
        // Always `discord.com`, with `wait=true`.
        assert_eq!(
            (seen[0].method.clone(), seen[0].uri.as_str()),
            (Method::POST, expected_url().as_str())
        );
        let mut names: Vec<&str> = seen[0].headers.iter().map(|h| h.0.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["content-type", "user-agent"]);
        let header = |n: &str| seen[0].headers.iter().find(|h| h.0 == n).unwrap().1.clone();
        assert_eq!(header("content-type"), "application/json");
        assert_eq!(header("user-agent"), hub::sources::https::user_agent());
        assert_eq!(seen[0].body, notify::payload("Deploy: line 1"));
        // Nothing left: the next step waits and makes no request.
        assert!(s.step().await >= Duration::from_secs(1));
        assert_eq!(wire.count(), 1);
    }
}

#[tokio::test]
async fn a_429_waits_as_asked_is_not_an_attempt_and_a_bad_value_is_missing() {
    capture();
    let h = |v: &str| Some(("retry-after", v.to_string()));
    type Case = (Option<(&'static str, String)>, &'static str, Duration);
    let cases: Vec<Case> = vec![
        (h("2.5"), "", Duration::from_millis(2500)),
        (h("7"), r#"{"retry_after": 1.5}"#, Duration::from_secs(7)),
        (None, r#"{"retry_after": 1.5}"#, Duration::from_millis(1500)),
        (None, "", Duration::from_secs(60)),
        (None, "not json", Duration::from_secs(60)),
        (h("9999"), "", Duration::from_secs(300)),
        (None, r#"{"retry_after": 9999.0}"#, Duration::from_secs(300)),
        (h("0.2"), "", Duration::from_secs(1)),
        (h("0"), "", Duration::from_secs(1)),
        (h("abc"), r#"{"retry_after": 3}"#, Duration::from_secs(3)),
        (h("NaN"), "", Duration::from_secs(60)),
        (h("inf"), "", Duration::from_secs(60)),
        (h("-1"), "", Duration::from_secs(60)),
        (h("1e400"), "", Duration::from_secs(60)),
        (h(""), "", Duration::from_secs(60)),
        (None, r#"{"retry_after": -3}"#, Duration::from_secs(60)),
        (None, r#"{"retry_after": "5"}"#, Duration::from_secs(60)),
        (None, r#"{"retry_after": 1e400}"#, Duration::from_secs(60)),
    ];
    for (i, (header, body, want)) in cases.into_iter().enumerate() {
        let (db, path) = fresh_db(&format!("discord_429_{i}"));
        let clock = TestClock::new(T0);
        put(&path, 1, "live", T0);
        let wire = Shared::new();
        wire.push(Next::Answer(429, header, body.to_string()));
        let s = sender(&db, &wire, &clock);
        assert_eq!(s.step().await, want, "case {i}");
        let got = rows(&db);
        assert_eq!(
            (got[0].outcome.as_str(), got[0].attempts),
            ("pending", 0),
            "case {i}"
        );
        // A wake during the pause sends nothing.
        assert!(s.step().await >= Duration::from_secs(1));
        assert_eq!(wire.count(), 1, "case {i}");
        // After the wait it goes out.
        clock.advance(ms(want));
        assert_eq!(s.step().await, Duration::ZERO);
        assert_eq!(wire.count(), 2);
        assert_eq!(rows(&db)[0].outcome, "sent");
    }
}

#[tokio::test]
async fn failures_wait_with_a_growing_pause_and_the_line_is_given_up_after_twelve() {
    capture();
    let (db, path) = fresh_db("discord_backoff");
    let clock = TestClock::new(T0);
    put(&path, 1, "live", T0);
    let wire = Shared::new();
    wire.fallback(500);
    // A wire error counts like a 5xx.
    wire.push(Next::Fail);
    let s = sender(&db, &wire, &clock);
    let want = [10, 30, 60, 120, 300, 600, 900, 900, 900, 900, 900];
    for (i, secs) in want.iter().enumerate() {
        let wait = s.step().await;
        assert_eq!(wait, Duration::from_secs(*secs), "attempt {}", i + 1);
        let got = &rows(&db)[0];
        assert_eq!(got.attempts, i64::try_from(i).unwrap() + 1);
        assert_eq!(got.outcome, "pending");
        assert_eq!(
            got.next_at_ms,
            i64::try_from(clock.0.load(Ordering::SeqCst) + ms(wait)).unwrap()
        );
        // A wake before the time makes no request.
        let before = wire.count();
        assert!(s.step().await >= Duration::from_secs(1));
        assert_eq!(wire.count(), before);
        clock.advance(ms(wait));
    }
    assert!(captured().matches("was given up").count() == 0);
    assert!(s.step().await >= Duration::from_secs(1));
    let got = &rows(&db)[0];
    assert_eq!((got.outcome.as_str(), got.attempts), ("given_up", 12));
    assert_eq!(wire.count(), 12);
    let log = captured();
    assert_eq!(
        log.matches("a Discord line was given up").count(),
        1,
        "{log}"
    );
    assert!(
        log.contains("attempts=12") && log.contains("status=500"),
        "{log}"
    );
}

#[tokio::test]
async fn a_400_gives_up_the_line_and_the_next_one_goes() {
    capture();
    let (db, path) = fresh_db("discord_400");
    let clock = TestClock::new(T0);
    put(&path, 1, "live", T0);
    put(&path, 2, "failed", T0);
    let wire = Shared::new();
    wire.push(Next::Answer(400, None, String::new()));
    let s = sender(&db, &wire, &clock);
    let wait = s.step().await;
    assert!(wait >= Duration::from_secs(1));
    assert_eq!(rows(&db)[0].outcome, "given_up");
    clock.advance(ms(wait));
    assert_eq!(s.step().await, Duration::ZERO);
    assert_eq!(rows(&db)[1].outcome, "sent");
    assert_eq!(wire.count(), 2);
}

#[tokio::test]
async fn a_refused_webhook_gives_up_the_line_and_no_more_requests_are_made() {
    for status in [401u16, 403, 404] {
        capture();
        let (db, path) = fresh_db(&format!("discord_refused_{status}"));
        let clock = TestClock::new(T0);
        put(&path, 1, "live", T0);
        let wire = Shared::new();
        wire.push(Next::Answer(status, None, String::new()));
        let s = sender(&db, &wire, &clock);
        let wait = s.step().await;
        assert!(wait >= Duration::from_secs(1));
        assert_eq!(rows(&db)[0].outcome, "given_up");
        let log = captured();
        assert_eq!(
            log.matches("no line will be sent until the hub restarts")
                .count(),
            1,
            "{log}"
        );
        // A line queued later is given up without a request.
        put(&path, 2, "live", T0);
        clock.advance(ms(wait));
        assert!(s.step().await >= Duration::from_secs(1));
        assert_eq!(rows(&db)[1].outcome, "given_up");
        assert_eq!(wire.count(), 1, "{status}");
        // The error line is not written again.
        assert_eq!(
            captured()
                .matches("no line will be sent until the hub restarts")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn a_line_discord_accepted_is_never_posted_twice_when_its_row_cannot_be_marked() {
    capture();
    let (db, path) = fresh_db("discord_mark_fails");
    let clock = TestClock::new(T0);
    put(&path, 1, "live", T0);
    let wire = Shared::new();
    let s = sender(&db, &wire, &clock);
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TRIGGER block BEFORE UPDATE OF outcome ON discord_outbox \
         BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .unwrap();
    let wait = s.step().await;
    assert!(wait >= Duration::from_secs(1));
    assert_eq!(
        (wire.count(), rows(&db)[0].outcome.as_str()),
        (1, "pending")
    );
    // A wake during the pause does nothing, and a try after it only retries
    // the row update.
    assert!(s.step().await >= Duration::from_secs(1));
    clock.advance(ms(wait));
    s.step().await;
    assert_eq!(wire.count(), 1);
    c.execute_batch("DROP TRIGGER block;").unwrap();
    clock.advance(60_000);
    assert_eq!(s.step().await, Duration::ZERO);
    assert_eq!((wire.count(), rows(&db)[0].outcome.as_str()), (1, "sent"));
    assert!(captured().contains("a sent Discord line cannot be marked"));
}

#[tokio::test]
async fn a_line_older_than_two_hours_is_given_up_without_a_request() {
    capture();
    let two_hours = 2 * 3600 * 1000;
    let (db, path) = fresh_db("discord_age");
    let clock = TestClock::new(T0 + two_hours + 1);
    put(&path, 1, "live", T0);
    put(&path, 2, "failed", T0 + 1);
    let wire = Shared::new();
    let s = sender(&db, &wire, &clock);
    // 2 hours and 1 ms: given up with no request.
    assert!(s.step().await >= Duration::from_secs(1));
    assert_eq!(rows(&db)[0].outcome, "given_up");
    assert_eq!(wire.count(), 0);
    // Exactly 2 hours old goes out.
    clock.advance(1_000);
    let (db2, path2) = fresh_db("discord_age_edge");
    put(&path2, 1, "live", T0);
    clock.set(T0 + two_hours);
    let s2 = sender(&db2, &wire, &clock);
    assert_eq!(s2.step().await, Duration::ZERO);
    assert_eq!(rows(&db2)[0].outcome, "sent");
    assert_eq!(wire.count(), 1);
    assert_eq!(captured().matches("a Discord line was given up").count(), 1);
}

#[tokio::test]
async fn a_restart_sends_a_pending_line_once_and_the_oldest_goes_first() {
    capture();
    let (db, path) = fresh_db("discord_restart");
    let clock = TestClock::new(T0);
    for n in 1..=3 {
        put(&path, n, "live", T0);
    }
    let wire = Shared::new();
    wire.push(Next::Answer(503, None, String::new()));
    let a = sender(&db, &wire, &clock);
    let wait = a.step().await;
    assert_eq!(wire.count(), 1);
    // Only the oldest is tried: the others wait behind it.
    assert!(a.step().await >= Duration::from_secs(1));
    assert_eq!(wire.count(), 1);
    drop(a);
    // A restart: a new sender over the same file, with the pause in the row.
    let b = sender(&db, &wire, &clock);
    assert!(b.step().await >= Duration::from_secs(1));
    assert_eq!(wire.count(), 1);
    clock.advance(ms(wait));
    for _ in 0..3 {
        assert_eq!(b.step().await, Duration::ZERO);
    }
    let bodies: Vec<String> = wire.sent().iter().map(|s| s.body.clone()).collect();
    let want: Vec<String> = [1, 1, 2, 3]
        .iter()
        .map(|n| notify::payload(&format!("Deploy: line {n}")))
        .collect();
    assert_eq!(bodies, want);
    // Nothing is posted again by a third sender.
    let c = sender(&db, &wire, &clock);
    assert!(c.step().await >= Duration::from_secs(1));
    assert_eq!(wire.count(), 4);
}

#[tokio::test]
async fn done_lines_are_pruned_after_thirty_days_and_past_a_thousand_and_pending_never() {
    capture();
    let (db, path) = fresh_db("discord_retention");
    let day = 86_400_000u64;
    let now = T0 + 100 * day;
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch("BEGIN").unwrap();
    let ins = |n: u32, outcome: &str, done: Option<u64>| {
        c.execute(
            "INSERT INTO discord_outbox (request_id, state, body, queued_at_ms, next_at_ms, \
             outcome, done_at_ms) VALUES (?1, 'live', 'x', 1, 1, ?2, ?3)",
            rusqlite::params![
                format!("req-{n:016}"),
                outcome,
                done.map(|d| i64::try_from(d).unwrap())
            ],
        )
        .unwrap();
    };
    ins(1, "pending", None);
    ins(2, "sent", Some(now - 30 * day - 1));
    ins(3, "given_up", Some(now - 30 * day));
    ins(4, "sent", Some(now - 40 * day));
    c.execute_batch("COMMIT").unwrap();
    assert_eq!(db.outbox_prune(now).unwrap(), 2);
    let ids: Vec<String> = rows(&db).into_iter().map(|r| r.request_id).collect();
    assert_eq!(ids, [rid(1), rid(3)]);
    // Past the newest thousand done rows.
    c.execute_batch("BEGIN").unwrap();
    for n in 10..1_015u32 {
        ins(n, "sent", Some(now - u64::from(n)));
    }
    c.execute_batch("COMMIT").unwrap();
    db.outbox_prune(now).unwrap();
    let after = rows(&db);
    let done = after.iter().filter(|r| r.outcome != "pending").count();
    assert_eq!(done, 1000);
    assert!(after.iter().any(|r| r.outcome == "pending"));
    // The oldest of the done rows went.
    assert!(!after.iter().any(|r| r.request_id == rid(1_014)));
    // Pending rows are never pruned, however old.
    assert_eq!(db.outbox_prune(now + 1000 * day).unwrap(), 1000);
    assert_eq!(rows(&db).len(), 1);
}

#[tokio::test]
async fn a_sender_that_never_gets_an_answer_blocks_neither_a_deploy_nor_the_follower() {
    capture();
    let r = Rig::with_secrets(
        "discord_stuck",
        &secrets_with(Some(&marker_url("discord.com"))),
    )
    .await;
    let wire = Shared::new();
    wire.0.stuck.store(true, Ordering::SeqCst);
    let s = Arc::new(sender(&r.hub.db, &wire, &r.clock));
    let work = async {
        finish(&r, 1, "live", T0 + 5_000).await;
        r.clock.advance(60_000);
        let task = tokio::spawn({
            let s = s.clone();
            async move { s.step().await }
        });
        // The sender picks the line up and sticks on it.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(wire.count(), 1);
        assert!(!task.is_finished());
        // The deploy handler and the follower still work.
        finish(&r, 2, "failed", T0 + 10_000).await;
        assert_eq!(rows(&r.hub.db).len(), 2);
        task.abort();
    };
    tokio::time::timeout(Duration::from_secs(20), work)
        .await
        .expect("the deploy was blocked");
}

fn post_to(method: Method, uri: &str) -> Request<Vec<u8>> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Vec::new())
        .unwrap()
}

#[test]
fn the_discord_wire_sends_only_the_one_webhook_post_and_does_not_echo_the_uri() {
    let tok = token();
    let good = expected_url();
    assert!(check_discord_request(&post_to(Method::POST, &good)).is_ok());
    let bad = [
        (Method::GET, good.clone()),
        (Method::PUT, good.clone()),
        (Method::POST, good.replace("https", "http")),
        (Method::POST, good.replace("discord.com", "discordapp.com")),
        (Method::POST, good.replace("discord.com", "DISCORD.com")),
        (Method::POST, good.replace("discord.com", "discord.com:443")),
        (Method::POST, good.replace("https://", "https://user@")),
        (
            Method::POST,
            good.replace("discord.com", "discord.com.evil.test"),
        ),
        (Method::POST, good.replace("?wait=true", "")),
        (Method::POST, good.replace("wait=true", "wait=false")),
        (Method::POST, format!("{good}&x=1")),
        (Method::POST, good.replace("/api/", "/api/v10/")),
        (Method::POST, good.replace("/api/webhooks/", "/other/")),
        (Method::POST, good.replace(ID, "12ab")),
        (Method::POST, good.replace(ID, &"1".repeat(21))),
        (Method::POST, good.replace(ID, "")),
        (Method::POST, good.replace(&tok, &tok[..31])),
        (
            Method::POST,
            good.replace(&tok, &format!("{tok}{}", "a".repeat(100))),
        ),
        (Method::POST, good.replace(&tok, &format!("{tok}!"))),
        (Method::POST, good.replace("?wait", "/extra?wait")),
        (Method::POST, "/api/webhooks/1/x".to_string()),
    ];
    for (method, uri) in bad {
        let err = check_discord_request(&post_to(method.clone(), &uri))
            .err()
            .unwrap_or_else(|| panic!("accepted {method} {uri}"));
        let text = format!("{err} {err:?}");
        assert_clean(&text, "the wire's error");
        assert!(text.contains("the Discord wire sends only its webhook POST"));
    }
    // Upper-case host or scheme in the text of the request itself.
    assert!(
        check_discord_request(&post_to(
            Method::POST,
            &format!(
                "https://discord.com/api/webhooks/1/{}?wait=true",
                "a".repeat(32)
            )
        ))
        .is_ok()
    );
}

// ======== box 3: the webhook is a secret ========

fn dump(path: &Path, table: &str) -> String {
    let c = rusqlite::Connection::open(path).unwrap();
    let mut stmt = c.prepare(&format!("SELECT * FROM {table}")).unwrap();
    let n = stmt.column_count();
    let mut out = String::new();
    let mut q = stmt.query([]).unwrap();
    while let Some(row) = q.next().unwrap() {
        for i in 0..n {
            out += &format!("{:?}|", row.get_ref(i).unwrap());
        }
        out += "\n";
    }
    out
}

#[tokio::test]
async fn the_marker_appears_in_no_log_debug_row_or_snapshot_of_a_whole_deploy() {
    capture();
    let url = marker_url("discord.com");
    let secrets = secrets_with(Some(&url));
    let r = Rig::with_secrets("discord_marker", &secrets).await;
    for (n, how) in [(1, "live"), (2, "failed"), (3, "rolled_back")] {
        finish(&r, n, how, T0 + 5_000 * u64::from(n)).await;
    }
    let wire = Shared::new();
    r.clock.advance(60_000);
    let s = sender(&r.hub.db, &wire, &r.clock);
    // Line 1 is sent; line 2 fails until it is given up; line 3 is refused.
    assert_eq!(s.step().await, Duration::ZERO);
    wire.fallback(500);
    wire.push(Next::Fail);
    for _ in 0..12 {
        let w = s.step().await;
        r.clock.advance(ms(w));
    }
    wire.fallback(401);
    let w = s.step().await;
    r.clock.advance(ms(w));
    let states: Vec<String> = rows(&r.hub.db).iter().map(|x| x.outcome.clone()).collect();
    assert_eq!(states, ["sent", "given_up", "given_up"]);
    assert_eq!(
        wire.sent()[0].uri,
        expected_url(),
        "the one place the URL is"
    );

    assert_clean(&captured(), "the log at TRACE");
    // Debug of every type that holds or could hold it.
    let wh = webhook("discord.com");
    let debug = format!(
        "{secrets:?} {wh:?} {s:?} {:?} {:?} {:?} {:?}",
        DiscordWire::new(),
        rows(&r.hub.db),
        raw(200, None, "x"),
        r.hub.db.outbox_next(),
    );
    assert_clean(&debug, "Debug output");
    assert!(debug.contains("DiscordWebhook(<redacted>)"));
    assert!(format!("{secrets:?}").contains("discord_webhook: <set>"));
    // Every column of every row.
    for table in ["discord_outbox", "audit", "dispatches", "snapshots"] {
        let text = dump(&r.path, table);
        assert!(!text.is_empty(), "{table}");
        assert_clean(&text, table);
    }
    let snaps = format!("{:?}", r.hub.db.all_snapshots().unwrap());
    assert_clean(&snaps, "the snapshots");
}

#[test]
fn a_value_that_is_not_a_webhook_is_refused_by_name_and_never_echoed() {
    capture();
    let tok = token();
    let good = marker_url("discord.com");
    let bad = [
        good.replace("https", "http"),
        marker_url("discord.example"),
        marker_url("DISCORD.com"),
        marker_url("discord.com:443"),
        good.replace(ID, "12x"),
        good.replace(ID, "0"),
        good.replace(ID, "99999999999999999999"),
        good.replace(ID, ""),
        good.replace(&tok, &format!("{tok} {tok}")),
        good.replace(&tok, &tok[..31]),
        good.replace(&tok, &format!("{tok}{}", "a".repeat(100))),
        format!("{good}?wait=true"),
        format!("{good}/"),
        format!("{good}#x"),
        good.replace("https://", "https://user:pw@"),
        good.replace("/api/", "/api/v10/"),
        format!("see {good}"),
    ];
    for value in bad {
        let err = Secrets::from_lookup(|k| (k == DISCORD_WEBHOOK_VAR).then(|| value.clone()))
            .err()
            .unwrap_or_else(|| panic!("a bad value was accepted"));
        assert_eq!(err.variable, DISCORD_WEBHOOK_VAR);
        assert_eq!(err.reason, SecretsReason::BadWebhook);
        let text = format!("{err} {err:?}");
        assert!(text.contains(DISCORD_WEBHOOK_VAR));
        assert_clean(&text, "the error");
        assert!(!text.contains("discord.example") && !text.contains("user:pw"));
    }
    // Good values, with edge lengths and the other host.
    let at = |t: &str| format!("https://discord.com/api/webhooks/18446744073709551615/{t}");
    for ok in [
        good.clone(),
        marker_url("discordapp.com"),
        format!("  {good}\n"),
        at(&"a".repeat(32)),
        at(&"A-_".repeat(42)),
    ] {
        assert!(DiscordWebhook::parse(&ok).is_ok(), "{}", ok.len());
    }
    assert!(!secrets_with(None).discord_webhook_set());
    assert!(secrets_with(Some(&good)).discord_webhook_set());
}

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"));
    for var in [
        "NINJA_ADMIN_HUB_READ_TOKEN_SHA256",
        SETUP_CODE_VAR,
        "NINJA_ADMIN_HUB_GITHUB_CLIENT_ID",
        "NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID",
        "NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64",
        DISCORD_WEBHOOK_VAR,
    ] {
        c.env_remove(var);
    }
    c
}

fn output_text(o: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn check_says_whether_the_webhook_is_set_and_never_the_value() {
    let dir = common::test_dir("discord_cli");
    let cfg = dir.join("hub.toml");
    std::fs::write(&cfg, common::config_text(&dir.join("hub.sqlite3"))).unwrap();
    let run = |value: Option<&str>| {
        let mut c = bin();
        c.arg("--config").arg(&cfg).arg("--check");
        if let Some(v) = value {
            c.env(DISCORD_WEBHOOK_VAR, v);
        }
        let o = c.output().unwrap();
        (o.status.success(), output_text(&o))
    };
    let (ok, t) = run(None);
    assert!(ok && t.contains("Discord webhook unset"), "{t}");
    let (ok, t) = run(Some(&marker_url("discord.com")));
    assert!(ok && t.contains("Discord webhook set"), "{t}");
    assert_clean(&t, "--check output");
    let (ok, t) = run(Some(&format!("{}?x=1", marker_url("discord.com"))));
    assert!(!ok && t.contains(DISCORD_WEBHOOK_VAR), "{t}");
    assert_clean(&t, "the --check error");
}

#[test]
fn a_config_file_with_a_webhook_key_is_refused_without_echoing_it() {
    let dir = common::test_dir("discord_cli_key");
    let cfg = dir.join("hub.toml");
    let text = format!(
        "discord_webhook = \"{}\"\n{}",
        marker_url("discord.com"),
        common::config_text(&dir.join("hub.sqlite3"))
    );
    std::fs::write(&cfg, text).unwrap();
    let o = bin()
        .arg("--config")
        .arg(&cfg)
        .arg("--check")
        .output()
        .unwrap();
    let t = output_text(&o);
    assert!(!o.status.success(), "{t}");
    assert!(t.contains("discord_webhook"), "{t}");
    assert_clean(&t, "the config error");
}

#[test]
fn the_env_example_has_the_commented_block_with_a_placeholder() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/env.example");
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains(&format!("# {DISCORD_WEBHOOK_VAR}=")));
    assert!(text.contains("<WEBHOOK_ID>/<WEBHOOK_TOKEN>"));
    for line in text.lines() {
        assert!(line.is_empty() || line.starts_with('#'), "{line}");
    }
}
