//! The stream (P1-02), over `stream::router` with `oneshot`, with the clock,
//! the ticks, the intervals and the limits given by the test. Nothing waits in
//! real time: the 5 second timeout is only a guard against a hang. A "nothing
//! more was sent" check always follows an awaited direct call.

mod common;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::future::poll_fn;
use std::io::Write;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, BodyDataStream};
use axum::http::{HeaderValue, Request, StatusCode};
use futures_core::Stream;
use hub::collectors::github::{GitHubCollector, ServiceRepo};
use hub::config::Config;
use hub::db::Db;
use hub::sources::fake::FakeGitHub;
use hub::stream::{
    self, Clock, HEARTBEAT_MS, Intervals, Limits, MAX_CLIENTS, Pump, REPLAY_LIMIT, is_stale, topic,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tower::ServiceExt;

const T0: u64 = 1_700_000_000_000;
const GUARD: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct ManualClock(Arc<AtomicU64>);

impl ManualClock {
    fn at(ms: u64) -> Self {
        Self(Arc::new(AtomicU64::new(ms)))
    }
    fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct Rig {
    db: Db,
    feed: stream::Feed,
    pump: Pump,
    router: Router,
    path: std::path::PathBuf,
}

thread_local! {
    static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Appends to this thread's log buffer.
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

/// Installs one global TRACE subscriber, once. Under `cargo test` all tests of
/// a file are threads of one process, and a test thread with no subscriber can
/// register a callsite and make tracing cache its interest as off. A global
/// subscriber means no callsite is ever cached as off. Its writer appends to a
/// thread-local buffer, so each test's log stays its own and counts such as
/// "warns once" stay exact. `#[tokio::test]` uses the current-thread runtime,
/// so everything a test logs, spawned tasks included, is written on its own
/// thread.
fn install_log() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(|| Buf)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
    });
}

/// Installs the subscriber if needed and clears this thread's log.
fn capture() {
    install_log();
    LOG.with_borrow_mut(Vec::clear);
}

/// This thread's log since `capture()`.
fn captured() -> String {
    LOG.with_borrow(|l| String::from_utf8(l.clone()).unwrap())
}

fn rig_with(name: &str, intervals: Intervals, limits: Limits) -> Rig {
    let path = common::test_dir(name).join("hub.sqlite3");
    reopen(path, intervals, limits, T0)
}

fn reopen(path: std::path::PathBuf, intervals: Intervals, limits: Limits, now: u64) -> Rig {
    install_log();
    let db = Db::open(&path).unwrap();
    let (feed, pump) = stream::open_with(db.clone(), intervals, now, limits).unwrap();
    let router = stream::router(feed.clone());
    Rig {
        db,
        feed,
        pump,
        router,
        path,
    }
}

fn rig(name: &str) -> Rig {
    rig_with(name, Intervals::default(), Limits::default())
}

/// One parsed SSE message.
#[derive(Debug)]
struct Ev {
    id: Option<String>,
    event: Option<String>,
    data: Option<String>,
    comment: Option<String>,
}

impl Ev {
    fn id(&self) -> u64 {
        self.id.as_ref().expect("an id").parse().unwrap()
    }
    fn json(&self) -> Value {
        serde_json::from_str(self.data.as_ref().expect("data")).unwrap()
    }
    fn name(&self) -> &str {
        self.event.as_deref().expect("an event name")
    }
}

fn parse(chunk: &[u8]) -> Ev {
    let text = std::str::from_utf8(chunk).unwrap();
    assert!(text.ends_with("\n\n"), "{text:?}");
    let mut ev = Ev {
        id: None,
        event: None,
        data: None,
        comment: None,
    };
    for line in text.trim_end().lines() {
        if let Some(v) = line.strip_prefix("id: ") {
            ev.id = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("event: ") {
            ev.event = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("data: ") {
            ev.data = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix(": ") {
            ev.comment = Some(v.to_string());
        } else {
            panic!("unexpected line {line:?}");
        }
    }
    ev
}

struct Client {
    body: BodyDataStream,
}

impl Client {
    async fn next(&mut self) -> Ev {
        self.try_next().await.expect("the stream ended")
    }

    async fn try_next(&mut self) -> Option<Ev> {
        let polled =
            tokio::time::timeout(GUARD, poll_fn(|cx| Pin::new(&mut self.body).poll_next(cx)))
                .await
                .expect("timed out");
        polled.map(|r| parse(&r.unwrap()))
    }

    /// True when a poll finds nothing ready. Use it after an awaited call.
    fn quiet(&mut self) -> bool {
        let mut cx = Context::from_waker(Waker::noop());
        matches!(Pin::new(&mut self.body).poll_next(&mut cx), Poll::Pending)
    }

    async fn ended(&mut self) -> bool {
        self.try_next().await.is_none()
    }
}

async fn request(router: &Router, last_id: Option<HeaderValue>) -> axum::response::Response {
    request_with(router, last_id, None).await
}

/// With the right Host and, when given, the session cookie.
async fn request_with(
    router: &Router,
    last_id: Option<HeaderValue>,
    cookie: Option<&str>,
) -> axum::response::Response {
    let mut req = Request::builder()
        .uri("/api/stream")
        .header("host", common::HOST);
    if let Some(c) = cookie {
        req = req.header("cookie", c);
    }
    if let Some(v) = last_id {
        req = req.header("last-event-id", v);
    }
    router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn connect_with(router: &Router, last_id: Option<&str>) -> Client {
    let res = request(router, last_id.map(|v| HeaderValue::from_str(v).unwrap())).await;
    assert_eq!(res.status(), StatusCode::OK);
    Client {
        body: res.into_body().into_data_stream(),
    }
}

async fn connect(router: &Router) -> Client {
    connect_with(router, None).await
}

fn put(rig: &Rig, key: &str, body: &str, at: u64) -> bool {
    rig.db
        .put_snapshot("github", key, body, i64::try_from(at).unwrap())
        .unwrap()
}

/// Writes a body and lets the pump see it, with the clock at `at`.
async fn write(rig: &mut Rig, key: &str, body: &str, at: u64) {
    put(rig, key, body, at);
    rig.pump.refresh(at).await;
}

fn items(ev: &Ev) -> Vec<Value> {
    ev.json()["items"].as_array().unwrap().clone()
}

// ---- box 1: a snapshot, then one event per change, with growing ids ----

#[tokio::test]
async fn a_snapshot_comes_first_then_one_event_per_change() {
    let mut r = rig("stream_first");
    let mut c = connect(&r.router).await;
    let first = c.next().await;
    assert_eq!(first.name(), "snapshot");
    assert_eq!(first.json(), serde_json::json!({"items": []}));
    assert!(c.quiet());

    write(&mut r, "repos", r#"[{"name":"a"}]"#, T0).await;
    let ev = c.next().await;
    assert_eq!(ev.name(), "repos");
    assert_eq!(ev.id(), first.id() + 1);
    let item = ev.json();
    assert_eq!(item["source"], "github");
    assert_eq!(item["key"], "repos");
    assert_eq!(item["topic"], "repos");
    assert_eq!(item["body"], serde_json::json!([{"name": "a"}]));
    assert_eq!(item["fetched_at_ms"], T0);
    assert_eq!(item["stale"], false);
    assert_eq!(item["removed"], false);
    assert!(c.quiet());

    // A new connection sees the item in its snapshot, under the last id.
    let mut d = connect(&r.router).await;
    let snap = d.next().await;
    assert_eq!(snap.name(), "snapshot");
    assert_eq!(snap.id(), ev.id());
    assert_eq!(items(&snap).len(), 1);
}

#[tokio::test]
async fn the_same_body_gives_no_event_and_ids_only_grow() {
    let mut r = rig("stream_no_event");
    let mut c = connect(&r.router).await;
    c.next().await;
    let mut ids = vec![];
    write(&mut r, "repos", "[1]", T0).await;
    ids.push(c.next().await.id());
    // The same body again, even with a later fetch time, is no change.
    assert!(!put(&r, "repos", "[1]", T0 + 10));
    r.pump.refresh(T0 + 10).await;
    assert!(c.quiet());
    write(&mut r, "repos", "[2]", T0 + 20).await;
    ids.push(c.next().await.id());
    write(&mut r, "pulls/x", "[]", T0 + 30).await;
    ids.push(c.next().await.id());
    write(&mut r, "repos", "[3]", T0 + 40).await;
    ids.push(c.next().await.id());
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
}

#[tokio::test]
async fn two_writes_between_two_passes_give_one_event_with_the_latest_body() {
    let mut r = rig("stream_two_writes");
    let mut c = connect(&r.router).await;
    c.next().await;
    put(&r, "repos", "[1]", T0);
    put(&r, "repos", "[2]", T0 + 1);
    r.pump.refresh(T0 + 1).await;
    let ev = c.next().await;
    assert_eq!(ev.json()["body"], serde_json::json!([2]));
    assert!(c.quiet());
}

#[tokio::test]
async fn topics_follow_the_key_and_a_pruned_key_is_removed() {
    assert_eq!(topic("github", "repos"), Some("repos"));
    for k in ["ci/a/b", "pulls/a/b", "release/a/b"] {
        assert_eq!(topic("github", k), Some("repos"), "{k}");
    }
    for k in ["deployments/a/b/prod", "statuses/a/b"] {
        assert_eq!(topic("github", k), Some("deploys"), "{k}");
    }
    assert_eq!(topic("github", "other"), None);
    assert_eq!(topic("cloudflare", "repos"), None);

    let mut r = rig("stream_topics");
    let mut c = connect(&r.router).await;
    c.next().await;
    write(&mut r, "deployments/a/b/prod", "[]", T0).await;
    let ev = c.next().await;
    assert_eq!(ev.name(), "deploys");
    // A key with no topic, and a source with no interval, are not streamed.
    write(&mut r, "other", "1", T0).await;
    r.db.put_snapshot("elsewhere", "repos", "1", 1).unwrap();
    r.pump.refresh(T0).await;
    assert!(c.quiet());

    r.db.prune_snapshots("github", &[]).unwrap();
    r.pump.refresh(T0).await;
    let gone = c.next().await;
    assert_eq!(gone.name(), "deploys");
    assert!(gone.id() > ev.id());
    let j = gone.json();
    assert_eq!(j["removed"], true);
    assert_eq!(j["body"], Value::Null);
    assert!(c.quiet());
    let mut d = connect(&r.router).await;
    assert!(items(&d.next().await).is_empty());
}

#[tokio::test]
async fn ids_survive_a_restart_and_the_last_old_id_gets_a_snapshot() {
    let mut r = rig("stream_restart");
    let mut c = connect(&r.router).await;
    c.next().await;
    write(&mut r, "repos", "[1]", T0).await;
    write(&mut r, "repos", "[2]", T0).await;
    let mut last = 0;
    for _ in 0..2 {
        last = c.next().await.id();
    }
    let path = r.path.clone();
    drop((c, r));

    let r2 = reopen(path, Intervals::default(), Limits::default(), T0);
    let mut d = connect_with(&r2.router, Some(&last.to_string())).await;
    let snap = d.next().await;
    assert_eq!(snap.name(), "snapshot", "an id from before a restart");
    assert!(snap.id() > last);
    assert_eq!(items(&snap).len(), 1, "the stored item is loaded");
    assert!(d.quiet());
}

#[tokio::test]
async fn the_collector_over_the_fixtures_is_streamed() {
    let mut r = rig("stream_collector");
    let mut c = connect(&r.router).await;
    c.next().await;
    let services = vec![ServiceRepo {
        name: "riot-proxy".into(),
        repo: "NinjaGoldfinch/riot-proxy".into(),
        environments: vec!["staging".into(), "prod".into()],
    }];
    let mut collector =
        GitHubCollector::new(FakeGitHub::from_fixtures(), r.db.clone(), services.clone());
    collector.sweep(T0).await;
    r.pump.refresh(T0).await;
    let rows = r.db.snapshots("github").unwrap();
    let streamed = rows
        .iter()
        .filter(|s| s.body.is_some() && topic("github", &s.key).is_some())
        .count();
    assert!(streamed > 3);
    let mut seen = BTreeSet::new();
    for _ in 0..streamed {
        let ev = c.next().await;
        assert!(["repos", "deploys"].contains(&ev.name()));
        seen.insert(ev.json()["key"].as_str().unwrap().to_string());
    }
    assert_eq!(seen.len(), streamed);
    assert!(c.quiet());
    // A second sweep over the same answers changes no body: no event.
    collector.sweep(T0 + 60_000).await;
    r.pump.refresh(T0 + 60_000).await;
    assert!(c.quiet());
}

// ---- box 2: reconnecting ----

#[tokio::test]
async fn a_reconnect_replays_exactly_what_was_missed() {
    let mut r = rig("stream_replay");
    let mut c = connect(&r.router).await;
    c.next().await;
    let mut ids = vec![];
    for i in 0..4 {
        write(&mut r, "repos", &format!("[{i}]"), T0).await;
        ids.push(c.next().await.id());
    }
    let mut d = connect_with(&r.router, Some(&ids[1].to_string())).await;
    let a = d.next().await;
    let b = d.next().await;
    assert_eq!((a.id(), b.id()), (ids[2], ids[3]));
    assert_eq!((a.name(), b.name()), ("repos", "repos"));
    assert!(d.quiet(), "no snapshot, nothing more");
    // Up to date: nothing is replayed.
    let mut e = connect_with(&r.router, Some(&ids[3].to_string())).await;
    assert!(e.quiet());
    // And it goes on with live events.
    write(&mut r, "repos", "[9]", T0).await;
    assert_eq!(e.next().await.id(), ids[3] + 1);
    assert_eq!(d.next().await.id(), ids[3] + 1);
}

#[tokio::test]
async fn an_id_that_is_too_old_or_not_valid_gets_a_fresh_snapshot() {
    assert_eq!(REPLAY_LIMIT, 1024);
    let limits = Limits {
        replay: 2,
        ..Limits::default()
    };
    let mut r = rig_with("stream_old", Intervals::default(), limits);
    let mut c = connect(&r.router).await;
    let boot = c.next().await.id();
    let mut ids = vec![];
    for i in 0..5 {
        write(&mut r, "repos", &format!("[{i}]"), T0).await;
        ids.push(c.next().await.id());
    }
    // The buffer holds the last two events (ids[3], ids[4]).
    let mut replay = connect_with(&r.router, Some(&ids[2].to_string())).await;
    assert_eq!(replay.next().await.id(), ids[3]);
    assert_eq!(replay.next().await.id(), ids[4]);

    let too_big = (ids[4] + 1).to_string();
    let twenty_one = "1".repeat(21);
    let first = boot.to_string();
    let old = ids[1].to_string();
    let bad = [
        "0",
        &first,
        &old,
        "abc",
        "",
        "+5",
        "-1",
        " 5",
        "5 ",
        "1.5",
        "99999999999999999999",
        &twenty_one,
        &too_big,
    ];
    for h in bad {
        let mut d = connect_with(&r.router, Some(h)).await;
        let ev = d.next().await;
        assert_eq!(ev.name(), "snapshot", "header {h:?}");
        assert_eq!(ev.id(), ids[4]);
        assert!(d.quiet());
    }
    // Not UTF-8.
    let res = request(
        &r.router,
        Some(HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap()),
    )
    .await;
    let mut d = Client {
        body: res.into_body().into_data_stream(),
    };
    assert_eq!(d.next().await.name(), "snapshot");
}

#[tokio::test]
async fn a_slow_client_gets_a_snapshot_and_the_others_lose_nothing() {
    let limits = Limits {
        channel: 2,
        ..Limits::default()
    };
    let mut r = rig_with("stream_lag", Intervals::default(), limits);
    let mut slow = connect(&r.router).await;
    let mut fast = connect(&r.router).await;
    slow.next().await;
    fast.next().await;
    let mut got = vec![];
    for i in 0..6 {
        write(&mut r, "repos", &format!("[{i}]"), T0).await;
        got.push(fast.next().await.id());
    }
    assert!(got.windows(2).all(|w| w[1] == w[0] + 1));
    let ev = slow.next().await;
    assert_eq!(ev.name(), "snapshot");
    assert_eq!(ev.id(), *got.last().unwrap());
    assert_eq!(items(&ev)[0]["body"], serde_json::json!([5]));
    assert!(slow.quiet(), "no duplicate of what the snapshot holds");
    write(&mut r, "repos", "[6]", T0).await;
    assert_eq!(slow.next().await.id(), got[5] + 1);
}

#[tokio::test]
async fn close_ends_every_stream_and_refuses_new_ones() {
    let mut r = rig("stream_close");
    let mut c = connect(&r.router).await;
    c.next().await;
    r.feed.close();
    r.feed.close();
    assert!(c.ended().await);
    let res = request(&r.router, None).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    // Nothing breaks after close.
    write(&mut r, "repos", "[1]", T0).await;
    r.pump.tick(T0 + HEARTBEAT_MS).await;
    r.feed.heartbeat();
    assert_eq!(r.feed.clients(), 0);
}

#[tokio::test]
async fn at_most_the_limit_of_streams_are_open() {
    assert_eq!(MAX_CLIENTS, 64);
    let limits = Limits {
        clients: 2,
        ..Limits::default()
    };
    let r = rig_with("stream_cap", Intervals::default(), limits);
    let a = connect(&r.router).await;
    let _b = connect(&r.router).await;
    assert_eq!(r.feed.clients(), 2);
    let res = request(&r.router, None).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    drop(a);
    assert_eq!(r.feed.clients(), 1);
    let _c = connect(&r.router).await;
}

#[tokio::test]
async fn the_response_headers_allow_no_other_site() {
    let r = rig("stream_headers");
    let res = request(&r.router, None).await;
    let h = res.headers();
    assert_eq!(h["content-type"], "text/event-stream");
    assert_eq!(h["cache-control"], "no-cache");
    assert!(h.keys().all(|k| !k.as_str().starts_with("access-control-")));
    let post = r
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn a_write_between_open_and_run_wakes_the_pump_with_no_tick() {
    let r = rig("stream_open_then_write");
    let mut c = connect(&r.router).await;
    c.next().await;
    put(&r, "repos", "[1]", T0);
    let (_tx, rx) = mpsc::channel(1);
    tokio::spawn(r.pump.run(ManualClock::at(T0), rx));
    assert_eq!(c.next().await.name(), "repos");
}

// ---- box 3: the comment line ----

#[tokio::test]
async fn a_comment_goes_out_at_fifteen_seconds_and_not_before() {
    let mut r = rig("stream_heartbeat");
    let mut c = connect(&r.router).await;
    c.next().await;
    r.pump.tick(T0 + HEARTBEAT_MS - 1).await;
    assert!(c.quiet());
    r.pump.tick(T0 + HEARTBEAT_MS).await;
    let ev = c.next().await;
    assert_eq!(ev.comment.as_deref(), Some("keep-alive"));
    assert!(ev.id.is_none() && ev.event.is_none() && ev.data.is_none());
    r.pump.tick(T0 + HEARTBEAT_MS + 1).await;
    r.pump.tick(T0 + 2 * HEARTBEAT_MS - 1).await;
    assert!(c.quiet());
    r.pump.tick(T0 + 2 * HEARTBEAT_MS).await;
    assert!(c.next().await.comment.is_some());
}

#[tokio::test]
async fn a_clock_that_goes_back_does_not_silence_the_comment() {
    let mut r = rig("stream_clock_back");
    let mut c = connect(&r.router).await;
    c.next().await;
    r.pump.tick(T0 + HEARTBEAT_MS).await;
    assert!(c.next().await.comment.is_some());
    r.pump.tick(T0 - 3_600_000).await;
    assert!(c.next().await.comment.is_some());
    r.pump.tick(T0 - 3_600_000 + 1).await;
    assert!(c.quiet());
}

#[tokio::test]
async fn the_run_loop_sends_the_comment_when_ticks_arrive() {
    let r = rig("stream_run");
    let mut c = connect(&r.router).await;
    c.next().await;
    let clock = ManualClock::at(T0);
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(r.pump.run(clock.clone(), rx));
    clock.set(T0 + HEARTBEAT_MS);
    tx.send(()).await.unwrap();
    assert!(c.next().await.comment.is_some());
    drop(tx);
}

// ---- box 4: stale ----

#[test]
fn the_stale_line_is_strictly_after_three_intervals() {
    assert!(!is_stale(0, 3000, 1000));
    assert!(is_stale(0, 3001, 1000));
    assert!(!is_stale(5000, 8000, 1000));
    assert!(is_stale(5000, 8001, 1000));
    // A negative fetch time counts as 0.
    assert!(!is_stale(-5, 3000, 1000));
    assert!(is_stale(-5, 3001, 1000));
    // A fetch time in the future is not stale.
    assert!(!is_stale(10_000, 5000, 1));
    // No overflow.
    assert!(!is_stale(0, u64::MAX, u64::MAX));
    assert!(!is_stale(i64::MAX, 0, 0));
}

#[tokio::test]
async fn an_old_snapshot_is_marked_stale_and_a_fresh_one_clears_it() {
    let intervals = Intervals::default().with("github", Duration::from_secs(1));
    let mut r = rig_with("stream_stale", intervals, Limits::default());
    let mut c = connect(&r.router).await;
    c.next().await;
    write(&mut r, "repos", "[1]", T0).await;
    assert_eq!(c.next().await.json()["stale"], false);
    r.pump.refresh(T0 + 3000).await;
    assert!(c.quiet());
    r.pump.refresh(T0 + 3001).await;
    let ev = c.next().await;
    assert_eq!(ev.name(), "repos");
    let j = ev.json();
    assert_eq!(
        (j["stale"].clone(), j["body"].clone()),
        (true.into(), serde_json::json!([1]))
    );
    // Seen again: no second event.
    r.pump.refresh(T0 + 3002).await;
    assert!(c.quiet());
    // A client that connects now is told it is stale.
    let mut d = connect(&r.router).await;
    assert_eq!(items(&d.next().await)[0]["stale"], true);
    // The same body, fetched again, is fresh again.
    assert!(!put(&r, "repos", "[1]", T0 + 4000));
    r.pump.refresh(T0 + 4000).await;
    let ev = c.next().await;
    assert_eq!(ev.json()["stale"], false);
    assert_eq!(ev.json()["fetched_at_ms"], T0 + 4000);
}

#[tokio::test]
async fn the_comment_tick_also_checks_staleness() {
    let intervals = Intervals::default().with("github", Duration::from_secs(1));
    let mut r = rig_with("stream_stale_tick", intervals, Limits::default());
    write(&mut r, "repos", "[1]", T0).await;
    let mut c = connect(&r.router).await;
    c.next().await;
    r.pump.tick(T0 + HEARTBEAT_MS).await;
    assert!(c.next().await.comment.is_some());
    assert_eq!(c.next().await.json()["stale"], true);
}

// ---- what a payload holds ----

#[tokio::test]
async fn a_payload_has_only_the_seven_fields_and_no_error_text() {
    let mut r = rig("stream_payload");
    let mut c = connect(&r.router).await;
    c.next().await;
    write(&mut r, "repos", "[1]", T0).await;
    r.db.snapshot_failed("github", "repos", "unavailable: SECRET-ERROR-TEXT", 5)
        .unwrap();
    r.db.snapshot_failed("github", "ci/x/y", "refused: SECRET-ERROR-TEXT", 5)
        .unwrap();
    r.pump.refresh(T0).await;
    let ev = c.next().await;
    let keys: BTreeSet<String> = ev.json().as_object().unwrap().keys().cloned().collect();
    let want = [
        "topic",
        "source",
        "key",
        "body",
        "fetched_at_ms",
        "stale",
        "removed",
    ];
    assert_eq!(keys, want.map(String::from).into_iter().collect());
    assert!(c.quiet(), "a failure, and a row with no body, send nothing");
    let mut d = connect(&r.router).await;
    let snap = d.next().await;
    assert_eq!(items(&snap).len(), 1);
    assert!(!snap.data.unwrap().contains("SECRET-ERROR-TEXT"));
}

#[tokio::test]
async fn commit_ids_of_forty_and_sixty_four_characters_pass_through() {
    let sha1 = "a".repeat(40);
    let sha256 = "b".repeat(64);
    let mut r = rig("stream_commit_ids");
    let mut c = connect(&r.router).await;
    c.next().await;
    write(&mut r, "release/a", &format!(r#"{{"sha":"{sha1}"}}"#), T0).await;
    write(&mut r, "release/b", &format!(r#"{{"sha":"{sha256}"}}"#), T0).await;
    assert_eq!(c.next().await.json()["body"]["sha"], sha1.as_str());
    assert_eq!(c.next().await.json()["body"]["sha"], sha256.as_str());
}

#[tokio::test]
async fn a_body_that_is_not_json_is_skipped_and_logged_without_its_text() {
    capture();
    let mut r = rig("stream_not_json");
    let mut c = connect(&r.router).await;
    c.next().await;
    write(&mut r, "repos", "not json BODY-TEXT", T0).await;
    assert!(c.quiet());
    let log = captured();
    assert!(log.contains("github") && log.contains("repos"), "{log}");
    assert!(!log.contains("BODY-TEXT"), "{log}");
}

// ---- the real hub starts the pump ----

#[tokio::test]
async fn the_hub_streams_what_its_own_database_gets_and_stops_on_close() {
    install_log();
    let dir = common::test_dir("stream_hub");
    let text = common::config_text(&dir.join("hub.sqlite3")) + &common::auth_config_text();
    let config = Config::parse(&text, "t").unwrap();
    let secrets = common::secrets_with_setup_code();
    let mut hub = hub::startup(&config, &secrets).unwrap();
    let (_stop, rx) = tokio::sync::watch::channel(false);
    hub.start_background(rx);
    // The stream is refused without a session.
    let res = request(&hub.public, None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let cookie = common::sign_in(&hub).await;
    let res = request_with(&hub.public, None, Some(&cookie)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let mut c = Client {
        body: res.into_body().into_data_stream(),
    };
    assert_eq!(c.next().await.name(), "snapshot");
    hub.db
        .put_snapshot("github", "repos", "[1]", i64::try_from(T0).unwrap())
        .unwrap();
    let ev = c.next().await;
    assert_eq!(ev.name(), "repos");
    assert_eq!(ev.json()["body"], serde_json::json!([1]));
    hub.feed.close();
    assert!(c.ended().await);
}

// ---- P1-04: the `services` topic ----

#[tokio::test]
async fn contract_service_keys_have_the_services_topic_and_are_sent() {
    assert_eq!(topic("contract", "service/riot-proxy"), Some("services"));
    assert_eq!(topic("contract", "other"), None);
    assert_eq!(topic("contract", "services"), None);
    assert_eq!(topic("github", "service/x"), None);

    let mut r = rig("stream_services");
    assert_eq!(Intervals::default().get("contract"), Some(10_000));
    let mut c = connect(&r.router).await;
    c.next().await;
    r.db.put_snapshot(
        "contract",
        "service/x",
        "{\"state\":\"fresh\"}",
        i64::try_from(T0).unwrap(),
    )
    .unwrap();
    r.pump.refresh(T0).await;
    let ev = c.next().await;
    assert_eq!(ev.name(), "services");
    let j = ev.json();
    assert_eq!(j["source"], "contract");
    assert_eq!(j["key"], "service/x");
    assert_eq!(j["stale"], false);
    // A body stored again unchanged sends nothing, and an unlisted key none.
    r.db.put_snapshot(
        "contract",
        "service/x",
        "{\"state\":\"fresh\"}",
        i64::try_from(T0).unwrap() + 1,
    )
    .unwrap();
    r.db.put_snapshot("contract", "other", "1", 1).unwrap();
    r.pump.refresh(T0).await;
    assert!(c.quiet());
    // Past three intervals the row is stale.
    r.pump.refresh(T0 + 31_000).await;
    let stale = c.next().await;
    assert_eq!(stale.name(), "services");
    assert_eq!(stale.json()["stale"], true);
}

// ---- P1-06: the hosts topic ----

#[tokio::test]
async fn an_ingest_host_row_is_on_the_hosts_topic_and_nothing_else_of_ingest_is() {
    assert_eq!(topic("ingest", "host/ngf-prod-syd1"), Some("hosts"));
    assert_eq!(topic("ingest", "hosts"), None);
    assert_eq!(topic("ingest", "other/x"), None);
    assert_eq!(topic("ingest", ""), None);
    assert_eq!(
        Intervals::default().get("ingest"),
        Some(u64::try_from(hub::collectors::hosts::INTERVAL.as_millis()).unwrap())
    );
    assert_eq!(hub::collectors::hosts::INTERVAL, Duration::from_secs(30));
}

#[tokio::test]
async fn the_cloudflare_r2_row_is_on_the_storage_topic_and_nothing_else_of_it_is() {
    assert_eq!(topic("cloudflare", "r2"), Some("storage"));
    for key in ["", "R2", "r2/", "r2x", "b2", "storage", "hosts", "host/r2"] {
        assert_eq!(topic("cloudflare", key), None, "{key}");
    }
    assert_eq!(topic("r2", "r2"), None);
    assert_eq!(Intervals::default().get("cloudflare"), Some(300_000));
    assert_eq!(
        hub::collectors::cloudflare::INTERVAL,
        Duration::from_secs(300)
    );
}

#[tokio::test]
async fn a_collector_pass_gives_one_hosts_event_per_real_change() {
    use hub::collectors::hosts::{HostsCollector, Intervals as HostIntervals};
    use hub::sources::fake::FakeIngest;

    let mut r = rig("stream_hosts");
    let mut c = connect(&r.router).await;
    c.next().await;
    let mut collector = HostsCollector::new(FakeIngest::from_fixtures(), r.db.clone(), &[], T0);
    collector.pass(T0, &HostIntervals::default()).await;
    r.pump.refresh(T0).await;
    let rows = r.db.snapshots("ingest").unwrap().len();
    assert_eq!(rows, 3);
    let mut keys = BTreeSet::new();
    for _ in 0..rows {
        let ev = c.next().await;
        assert_eq!(ev.name(), "hosts");
        let j = ev.json();
        assert_eq!(j["source"], "ingest");
        keys.insert(j["key"].as_str().unwrap().to_string());
    }
    assert_eq!(keys.len(), rows);
    assert!(c.quiet());
    // The same answers again change no body: no event.
    collector.pass(T0 + 1_000, &HostIntervals::default()).await;
    r.pump.refresh(T0 + 1_000).await;
    assert!(c.quiet());
    // A row that leaves the list is removed with one event.
    r.db.prune_snapshots("ingest", &[]).unwrap();
    r.pump.refresh(T0 + 1_000).await;
    let gone = c.next().await;
    assert_eq!(gone.name(), "hosts");
    assert_eq!(gone.json()["removed"], true);
}

#[tokio::test]
async fn a_run_snapshot_is_streamed_on_the_deploys_topic() {
    let mut r = rig("stream_runs_topic");
    let mut c = connect(&r.router).await;
    let first = c.next().await;
    assert_eq!(first.name(), "snapshot");
    let key = "run/riot-proxy/staging";
    let body = r#"{"service":"riot-proxy","env":"staging","version":"v1.4.0","state":"queued","run_id":7000,"run_url":null,"request_id":"x"}"#;
    r.db.put_snapshot("runs", key, body, i64::try_from(T0).unwrap())
        .unwrap();
    r.pump.refresh(T0).await;
    let ev = c.next().await;
    assert_eq!(ev.name(), "deploys");
    assert_eq!(ev.json()["source"], "runs");
    assert_eq!(ev.json()["key"], key);
    let changed = body.replace("queued", "live");
    r.db.put_snapshot("runs", key, &changed, i64::try_from(T0).unwrap())
        .unwrap();
    r.pump.refresh(T0).await;
    assert_eq!(c.next().await.json()["body"]["state"], "live");
    // Not on the topic of a key that is not a run.
    assert_eq!(topic("runs", "other"), None);
}
