//! The deploy board (P1-05). Rows are seeded straight into a test database, so
//! no network and no fake is needed, and no test waits for real time except
//! the guard in `until`.

mod common;

use std::future::poll_fn;
use std::io::Write;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, BodyDataStream};
use axum::http::{Request, StatusCode, header};
use contract::server::{Scope, Tokens, sha256_hex};
use futures_core::Stream;
use hub::board::{self, Deriver};
use hub::config::Config;
use hub::db::Db;
use hub::registry::Service;
use hub::stream::{self, Clock, Intervals, Pump, topic};
use serde_json::{Value, json};
use tower::ServiceExt;

const T0: u64 = 1_700_000_000_000;
const BASE: &str = "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n";
const LOG_MARK: &str = "https://marker.example/log-url-zq7/job/9";
const ERR_MARK: &str = "error-text-marker-zq7";
const SHA40: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA64: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn ms(t: u64) -> i64 {
    i64::try_from(t).unwrap()
}

fn services(text: &str) -> Vec<Service> {
    Config::parse(&format!("{BASE}{text}"), "t.toml")
        .unwrap()
        .services
}

const SVC: &str = "\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\nadmin_url = \"http://svc:9000/admin/v1\"\ndeploy = { workflow = \"deploy.yml\", environments = [\"staging\", \"prod\"] }\n";
const OTHER: &str = "\n[[service]]\nname = \"alpha\"\nrepo = \"O/alpha\"\n";

/// A fresh database. A test may call this many times, and the runner may use
/// one process per test (nextest) or one for all, so the directory name holds
/// both the process id and a counter.
fn db(name: &str) -> Db {
    log_buffer();
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    Db::open(&common::test_dir(&format!("{name}_{}_{n}", std::process::id())).join("hub.sqlite3"))
        .unwrap()
}

fn put(db: &Db, source: &str, key: &str, body: &Value, at: u64) -> bool {
    db.put_snapshot(source, key, &body.to_string(), ms(at))
        .unwrap()
}

fn release(db: &Db, repo: &str, tag: Option<&str>) {
    let body = tag.map_or(
        Value::Null,
        |t| json!({"tag": t, "name": null, "published_at": null, "prerelease": false}),
    );
    put(db, "github", &format!("release/{repo}"), &body, T0);
}

/// `(tag, staging smoke state)`.
fn statuses(db: &Db, repo: &str, entries: &[(&str, Option<&str>)]) {
    let list: Vec<Value> = entries
        .iter()
        .map(|(tag, smoke)| {
            json!({
                "tag": tag,
                "sha": SHA40,
                "staging_smoke": smoke.map(|s| json!({"context": "staging/smoke", "state": s, "updated_at": "t"})),
                "prod_deployed": null,
            })
        })
        .collect();
    put(db, "github", &format!("statuses/{repo}"), &json!(list), T0);
}

/// One deployment, as stored: `(version, status state, sha)`.
fn view(env: &str, id: u64, version: Option<&str>, state: &str, sha: &str) -> Value {
    json!({
        "deployment": {"id": id, "sha": sha, "git_ref": "main", "environment": env, "created_at": "t"},
        "status": {"state": state, "log_url": LOG_MARK, "created_at": "t"},
        "job": version.map(|v| json!({
            "id": id, "name": format!("Deploy {v} to {env}"), "version": v,
            "deploy_step_ok": true, "completed": true,
        })),
    })
}

fn live(db: &Db, repo: &str, env: &str, version: &str) {
    deployments(
        db,
        repo,
        env,
        &[view(env, 1, Some(version), "success", SHA40)],
    );
}

fn deployments(db: &Db, repo: &str, env: &str, views: &[Value]) {
    put(
        db,
        "github",
        &format!("deployments/{repo}/{env}"),
        &json!(views),
        T0,
    );
}

fn contract(db: &Db, name: &str, has: bool, state: &str, reported: Option<&str>) {
    let body = json!({
        "name": name, "repo": "O/svc", "ingest_host": null, "environments": [],
        "contract": has, "state": state, "version": reported, "commit": null,
        "status": reported.map(|v| json!({"state": "ok", "version": v, "started_at": "t", "checks": []})),
        "manifest": null,
    });
    put(db, "contract", &format!("service/{name}"), &body, T0);
}

fn deriver(db: &Db, text: &str) -> Deriver {
    Deriver::new(db.clone(), services(text))
}

fn stored(db: &Db, name: &str) -> Value {
    let row = db
        .snapshot("board", &board::key_of(name))
        .unwrap()
        .expect("a row");
    serde_json::from_str(&row.body.unwrap()).unwrap()
}

/// Production is `prod`, release `v2`, smoke `success` unless said otherwise.
fn behind_with(
    release_tag: Option<&str>,
    smoke: Option<&str>,
    prod: Option<&str>,
    envs: &str,
) -> bool {
    let db = db("board_behind");
    let text = format!(
        "\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\ndeploy = {{ workflow = \"deploy.yml\", environments = {envs} }}\n"
    );
    release(&db, "O/svc", release_tag);
    statuses(&db, "O/svc", &[("v2.0.0", smoke)]);
    if let Some(p) = prod {
        live(&db, "O/svc", "prod", p);
    }
    deriver(&db, &text).refresh(T0).unwrap();
    stored(&db, "svc")["behind"].as_bool().unwrap()
}

const BOTH: &str = "[\"staging\", \"prod\"]";

// ---- box 1: GET /api/deploys ----

async fn get(router: &Router, path: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = router
        .clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}

/// `get` with the right Host and, when given, the session cookie.
async fn get_as(
    router: &Router,
    path: &str,
    cookie: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let r = common::get_as(router, path, cookie).await;
    let text = r.text();
    (r.status, r.headers, text)
}

struct Client(BodyDataStream);

fn parse_event(chunk: &[u8]) -> (String, Value) {
    let text = String::from_utf8(chunk.to_vec()).unwrap();
    let (mut name, mut data) = (String::new(), String::new());
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("event: ") {
            name = v.to_string();
        } else if let Some(v) = line.strip_prefix("data: ") {
            data = v.to_string();
        }
    }
    (name, serde_json::from_str(&data).unwrap_or(Value::Null))
}

impl Client {
    async fn next(&mut self) -> (String, Value) {
        let chunk = tokio::time::timeout(
            Duration::from_secs(5),
            poll_fn(|cx| Pin::new(&mut self.0).poll_next(cx)),
        )
        .await
        .expect("timed out")
        .expect("the stream ended")
        .unwrap();
        parse_event(&chunk)
    }

    /// The next event if one is ready, without waiting. Use it after an
    /// awaited call.
    fn ready(&mut self) -> Option<(String, Value)> {
        let mut cx = Context::from_waker(Waker::noop());
        match Pin::new(&mut self.0).poll_next(&mut cx) {
            Poll::Ready(Some(chunk)) => Some(parse_event(&chunk.unwrap())),
            _ => None,
        }
    }

    fn quiet(&mut self) -> bool {
        self.ready().is_none()
    }
}

async fn connect(router: &Router) -> Client {
    connect_as(router, None).await
}

/// `/api/stream` with the right Host and, when given, the session cookie.
async fn connect_as(router: &Router, cookie: Option<&str>) -> Client {
    let mut req = Request::builder()
        .uri("/api/stream")
        .header("host", common::HOST);
    if let Some(c) = cookie {
        req = req.header("cookie", c);
    }
    let res = router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    Client(res.into_body().into_data_stream())
}

struct Rig {
    db: Db,
    deriver: Deriver,
    pump: Pump,
    public: Router,
}

fn rig(name: &str, text: &str) -> Rig {
    let db = db(name);
    let (feed, pump) = stream::open(db.clone(), Intervals::default(), T0).unwrap();
    Rig {
        deriver: deriver(&db, text),
        public: stream::router(feed).merge(board::router(db.clone())),
        db,
        pump,
    }
}

fn seed_full(db: &Db) {
    release(db, "O/svc", Some("v2.13.0"));
    statuses(
        db,
        "O/svc",
        &[("v2.13.0", Some("success")), ("v2.12.0", Some("success"))],
    );
    live(db, "O/svc", "staging", "v2.13.0");
    deployments(
        db,
        "O/svc",
        "prod",
        &[
            view("prod", 3, Some("v2.13.0"), "in_progress", SHA64),
            view("prod", 2, Some("v2.12.0"), "success", SHA64),
        ],
    );
    contract(db, "svc", true, "fresh", Some("2.12.0"));
}

#[tokio::test]
async fn the_route_gives_one_row_per_service_and_matches_the_stream() {
    let mut r = rig("board_route", &format!("{SVC}{OTHER}"));
    seed_full(&r.db);
    assert!(r.deriver.refresh(T0).unwrap());
    r.pump.refresh(T0).await;
    let (status, headers, text) = get(&r.public, "/api/deploys").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    let body: Value = serde_json::from_str(&text).unwrap();
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    // Sorted by service name.
    assert_eq!(rows[0]["service"], "alpha");
    assert_eq!(
        rows[0],
        json!({
            "service": "alpha", "repo": "O/alpha", "latest_release": null, "staging": null,
            "production": null, "in_progress": [], "contract_version": null,
            "behind": false, "mismatch": false, "offers": [], "rollback": [],
        })
    );
    // Latest release, staging version and smoke, production, a run in progress.
    assert_eq!(
        rows[1],
        json!({
            "service": "svc", "repo": "O/svc",
            "latest_release": {"tag": "v2.13.0", "staging_smoke": "success"},
            "staging": {"version": "v2.13.0", "sha": SHA40, "smoke": "success"},
            "production": {"version": "v2.12.0", "sha": SHA64},
            "in_progress": [{"environment": "prod", "version": "v2.13.0", "state": "in_progress"}],
            "contract_version": "2.12.0",
            "behind": true, "mismatch": false,
            "offers": [
                {"environment": "staging", "version": "v2.13.0", "refusal": "already_live"},
                {"environment": "prod", "version": "v2.13.0", "refusal": "under_way"},
            ],
            "rollback": [
                {"environment": "staging", "versions": []},
                {"environment": "prod", "versions": []},
            ],
        })
    );
    // The stream carries the same bodies, under the topic `deploys`.
    let mut c = connect(&r.public).await;
    let (name, snap) = c.next().await;
    assert_eq!(name, "snapshot");
    let mut board_items: Vec<&Value> = snap["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["source"] == "board")
        .collect();
    board_items.sort_by_key(|i| i["key"].as_str().unwrap().to_string());
    assert_eq!(board_items.len(), 2);
    for (item, row) in board_items.iter().zip(rows) {
        assert_eq!(item["topic"], "deploys");
        assert_eq!(item["body"], *row);
        assert_eq!(
            item["key"],
            format!("deploys/{}", row["service"].as_str().unwrap())
        );
    }
}

#[tokio::test]
async fn no_rows_gives_an_empty_list_and_the_route_reads_nothing_from_the_request() {
    let r = rig("board_empty", "");
    let (status, _, text) = get(&r.public, "/api/deploys").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, "{\"rows\":[]}");
    let (status, _, again) = get(&r.public, "/api/deploys?service=x&token=y").await;
    assert_eq!((status, again), (StatusCode::OK, text));
}

#[tokio::test]
async fn the_admin_router_does_not_serve_the_board() {
    let db = db("board_admin");
    let tokens = Tokens::new()
        .with_sha256_hex(&sha256_hex("t"), Scope::Read)
        .unwrap();
    let admin = hub::routes::admin_router(db, tokens);
    let (status, _, _) = get(&admin, "/api/deploys").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn a_service_with_no_deploy_table_and_no_github_rows_has_an_unknown_row() {
    let db = db("board_unknown");
    let d = deriver(&db, OTHER);
    d.refresh(T0).unwrap();
    let row = db.snapshot("board", "deploys/alpha").unwrap().unwrap();
    // With no input the fetch time is the time of the pass.
    assert_eq!(row.fetched_at_ms, Some(ms(T0)));
    let v: Value = serde_json::from_str(&row.body.unwrap()).unwrap();
    assert_eq!(v["latest_release"], Value::Null);
    assert_eq!(
        (v["behind"].as_bool(), v["mismatch"].as_bool()),
        (Some(false), Some(false))
    );
}

// ---- box 2: behind ----

#[test]
fn behind_when_the_latest_release_passed_staging_and_production_runs_another_tag() {
    assert!(behind_with(
        Some("v2.0.0"),
        Some("success"),
        Some("v1.9.0"),
        BOTH
    ));
}

#[test]
fn not_behind_when_production_is_exactly_the_latest_release() {
    assert!(!behind_with(
        Some("v2.0.0"),
        Some("success"),
        Some("v2.0.0"),
        BOTH
    ));
}

#[test]
fn comparison_is_exact_text_never_semver() {
    // `v2.0.0` and `2.0.0` are different text; `v10` sorts below `v9` as text.
    assert!(behind_with(
        Some("v2.0.0"),
        Some("success"),
        Some("2.0.0"),
        BOTH
    ));
    assert!(behind_with(
        Some("v2.0.0"),
        Some("success"),
        Some("v10.0.0"),
        BOTH
    ));
}

#[test]
fn not_behind_when_staging_smoke_is_pending_failed_or_absent() {
    for smoke in [Some("pending"), Some("failure"), Some("error"), None] {
        assert!(!behind_with(Some("v2.0.0"), smoke, Some("v1.9.0"), BOTH));
    }
}

#[test]
fn not_behind_when_a_fact_is_unknown() {
    // No release, a null release, statuses without the latest tag, no prod row.
    assert!(!behind_with(None, Some("success"), Some("v1.9.0"), BOTH));
    assert!(!behind_with(
        Some("v3.0.0"),
        Some("success"),
        Some("v1.9.0"),
        BOTH
    ));
    assert!(!behind_with(Some("v2.0.0"), Some("success"), None, BOTH));
    // The service has no prod.
    assert!(!behind_with(
        Some("v2.0.0"),
        Some("success"),
        Some("v1.9.0"),
        "[\"staging\"]"
    ));
}

#[test]
fn not_behind_when_production_has_no_live_entry() {
    let db = db("board_nolive");
    release(&db, "O/svc", Some("v2.0.0"));
    statuses(&db, "O/svc", &[("v2.0.0", Some("success"))]);
    // Only a failed deployment with no job version: nothing is live.
    deployments(
        &db,
        "O/svc",
        "prod",
        &[view("prod", 1, None, "failure", SHA40)],
    );
    deriver(&db, SVC).refresh(T0).unwrap();
    let v = stored(&db, "svc");
    assert_eq!(v["production"], Value::Null);
    assert_eq!(v["behind"], false);
}

#[test]
fn commit_ids_of_40_and_64_characters_pass_through_unchanged() {
    let db = db("board_sha");
    deployments(
        &db,
        "O/svc",
        "staging",
        &[view("staging", 1, Some("v1"), "success", SHA40)],
    );
    deployments(
        &db,
        "O/svc",
        "prod",
        &[view("prod", 1, Some("v1"), "success", SHA64)],
    );
    deriver(&db, SVC).refresh(T0).unwrap();
    let v = stored(&db, "svc");
    assert_eq!(v["staging"]["sha"], SHA40);
    assert_eq!(v["production"]["sha"], SHA64);
}

// ---- box 3: mismatch ----

fn mismatch_with(has: bool, state: &str, reported: Option<&str>, prod: &[Value]) -> bool {
    let db = db("board_mismatch");
    live(&db, "O/svc", "staging", "v1.0.0");
    deployments(&db, "O/svc", "prod", prod);
    contract(&db, "svc", has, state, reported);
    deriver(&db, SVC).refresh(T0).unwrap();
    stored(&db, "svc")["mismatch"].as_bool().unwrap()
}

fn prod_live(version: &str) -> Vec<Value> {
    vec![view("prod", 1, Some(version), "success", SHA40)]
}

#[test]
fn mismatch_when_a_fresh_contract_version_matches_no_live_version() {
    assert!(mismatch_with(
        true,
        "fresh",
        Some("1.0.1"),
        &prod_live("v1.0.0")
    ));
    assert!(mismatch_with(
        true,
        "fresh",
        Some("v2.0.0"),
        &prod_live("v1.0.0")
    ));
}

#[test]
fn a_leading_v_is_removed_from_each_side_once_as_ninja_deploys_health_check_does() {
    // `0.1.0` reported, `v0.1.0` live: not a mismatch.
    assert!(!mismatch_with(
        true,
        "fresh",
        Some("1.0.0"),
        &prod_live("v1.0.0")
    ));
    assert!(!mismatch_with(
        true,
        "fresh",
        Some("v1.0.0"),
        &prod_live("v1.0.0")
    ));
    assert!(!mismatch_with(
        true,
        "fresh",
        Some("1.0.0"),
        &prod_live("1.0.0")
    ));
    assert!(mismatch_with(
        true,
        "fresh",
        Some("1.0.1"),
        &prod_live("v1.0.0")
    ));
    // Only one `v` is removed.
    assert!(mismatch_with(
        true,
        "fresh",
        Some("vv1.0.0"),
        &prod_live("v1.0.0")
    ));
}

#[test]
fn the_body_keeps_the_reported_version_exactly() {
    let db = db("board_reported");
    contract(&db, "svc", true, "fresh", Some("0.1.0"));
    deriver(&db, SVC).refresh(T0).unwrap();
    assert_eq!(stored(&db, "svc")["contract_version"], "0.1.0");
}

#[test]
fn a_service_with_no_contract_is_never_marked() {
    assert!(!mismatch_with(
        false,
        "no_contract",
        None,
        &prod_live("v1.0.0")
    ));
    // Even if a differing version is somehow on file.
    assert!(!mismatch_with(
        false,
        "fresh",
        Some("9.9.9"),
        &prod_live("v1.0.0")
    ));
    assert!(!mismatch_with(
        false,
        "no_contract",
        Some("9.9.9"),
        &prod_live("v1.0.0")
    ));
}

#[test]
fn only_a_fresh_status_is_compared() {
    for state in ["stale", "unknown", "down", "no_contract"] {
        assert!(
            !mismatch_with(true, state, Some("9.9.9"), &prod_live("v1.0.0")),
            "{state}"
        );
    }
    // No status, or an empty version.
    assert!(!mismatch_with(true, "fresh", None, &prod_live("v1.0.0")));
    assert!(!mismatch_with(
        true,
        "fresh",
        Some(""),
        &prod_live("v1.0.0")
    ));
}

#[test]
fn a_version_still_rolling_out_is_not_a_mismatch() {
    let prod = vec![
        view("prod", 2, Some("v1.1.0"), "in_progress", SHA40),
        view("prod", 1, Some("v1.0.0"), "success", SHA40),
    ];
    assert!(!mismatch_with(true, "fresh", Some("1.1.0"), &prod));
    assert!(mismatch_with(true, "fresh", Some("1.2.0"), &prod));
}

#[test]
fn no_mark_when_an_environment_is_missing_unparseable_or_there_is_none() {
    // The prod row is missing.
    assert!(!mismatch_with(true, "fresh", Some("9.9.9"), &[]));
    // The prod row does not parse.
    let bad_db = db("board_bad_row");
    live(&bad_db, "O/svc", "staging", "v1.0.0");
    bad_db
        .put_snapshot("github", "deployments/O/svc/prod", "{not json", ms(T0))
        .unwrap();
    contract(&bad_db, "svc", true, "fresh", Some("9.9.9"));
    deriver(&bad_db, SVC).refresh(T0).unwrap();
    assert_eq!(stored(&bad_db, "svc")["mismatch"], false);
    // A service with a contract and no deploy table.
    let none_db = db("board_no_env");
    contract(&none_db, "svc", true, "fresh", Some("9.9.9"));
    deriver(&none_db, "\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\nadmin_url = \"http://svc:9000/admin/v1\"\n")
        .refresh(T0)
        .unwrap();
    assert_eq!(stored(&none_db, "svc")["mismatch"], false);
}

// ---- payload and logs ----

/// Everything logged by any test of this file, at TRACE. One global subscriber
/// is installed before the first test logs, so that a test running on a thread
/// with no subscriber cannot cache the callsite of the `Deriver::refresh`
/// warning as off and hide it from the leak test.
fn log_buffer() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Arc::new(Mutex::new(Vec::new()));
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Buf(writer.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
        log
    })
}

#[derive(Clone)]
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

#[tokio::test]
async fn no_url_error_text_or_body_text_reaches_a_payload_or_a_log() {
    let mut r = rig("board_leaks", SVC);
    seed_full(&r.db);
    // The error column of an input, and a body that does not parse.
    r.db.snapshot_failed("github", "release/O/svc", ERR_MARK, ms(T0))
        .unwrap();
    r.db.put_snapshot("github", "statuses/O/svc", &format!("{{{ERR_MARK}"), ms(T0))
        .unwrap();
    r.deriver.refresh(T0).unwrap();
    r.pump.refresh(T0).await;
    let (_, _, route) = get(&r.public, "/api/deploys").await;
    let mut c = connect(&r.public).await;
    let (_, snap) = c.next().await;
    let board_items: Vec<String> = snap["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["source"] == "board")
        .map(|i| i.to_string())
        .collect();
    assert_eq!(board_items.len(), 1);
    let logs = String::from_utf8(log_buffer().lock().unwrap().clone()).unwrap();
    for text in [route, board_items.concat(), logs.clone()] {
        assert!(!text.contains(LOG_MARK), "{text}");
        assert!(!text.contains(ERR_MARK), "{text}");
        assert!(!text.contains("log_url"), "{text}");
    }
    // The unparseable body is logged by key, once.
    assert_eq!(logged(&logs), 1, "{logs}");
    r.deriver.refresh(T0).unwrap();
    let logs = String::from_utf8(log_buffer().lock().unwrap().clone()).unwrap();
    assert_eq!(logged(&logs), 1, "{logs}");
    // Once it changed (and is still bad), it is logged again.
    r.db.put_snapshot("github", "statuses/O/svc", "{other", ms(T0))
        .unwrap();
    r.deriver.refresh(T0).unwrap();
    let logs = String::from_utf8(log_buffer().lock().unwrap().clone()).unwrap();
    assert_eq!(logged(&logs), 2, "{logs}");
    assert!(!logs.contains(ERR_MARK) && !logs.contains("{other"));
}

/// Lines the board wrote about the unparseable statuses row.
fn logged(logs: &str) -> usize {
    logs.lines()
        .filter(|l| l.contains("deploy board") && l.contains("statuses/O/svc"))
        .count()
}

// ---- the stream ----

#[test]
fn the_board_topic_is_deploys_for_its_rows_only() {
    assert_eq!(topic("board", "deploys/svc"), Some("deploys"));
    assert_eq!(topic("board", "deploys"), None);
    assert_eq!(topic("board", "other"), None);
    // The GitHub rows keep their topic.
    assert_eq!(topic("github", "statuses/O/svc"), Some("deploys"));
}

async fn events(c: &mut Client) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    while let Some(e) = c.ready() {
        out.push(e);
    }
    out
}

fn board_events(ev: &[(String, Value)]) -> Vec<&Value> {
    ev.iter()
        .filter(|(n, v)| n == "deploys" && v["source"] == "board")
        .map(|(_, v)| v)
        .collect()
}

#[tokio::test]
async fn one_real_change_gives_one_board_event_and_an_unchanged_input_gives_none() {
    let mut r = rig("board_events", SVC);
    seed_full(&r.db);
    r.deriver.refresh(T0).unwrap();
    r.pump.refresh(T0).await;
    let mut c = connect(&r.public).await;
    assert_eq!(c.next().await.0, "snapshot");
    assert!(c.quiet());

    // The same input again: no change anywhere, so no event.
    live(&r.db, "O/svc", "staging", "v2.13.0");
    assert!(!r.deriver.refresh(T0 + 5_000).unwrap());
    r.pump.refresh(T0 + 5_000).await;
    assert!(board_events(&events(&mut c).await).is_empty());

    // Production finishes: one board event, carrying the new row.
    deployments(
        &r.db,
        "O/svc",
        "prod",
        &[view("prod", 3, Some("v2.13.0"), "success", SHA64)],
    );
    assert!(r.deriver.refresh(T0 + 6_000).unwrap());
    r.pump.refresh(T0 + 6_000).await;
    let ev = events(&mut c).await;
    let board = board_events(&ev);
    assert_eq!(board.len(), 1, "{ev:?}");
    assert_eq!(board[0]["key"], "deploys/svc");
    assert_eq!(board[0]["body"]["production"]["version"], "v2.13.0");
    assert_eq!(board[0]["body"]["behind"], false);

    // The deriver's own write wakes nothing new: a second pass changes nothing.
    assert!(!r.deriver.refresh(T0 + 7_000).unwrap());
    r.pump.refresh(T0 + 7_000).await;
    assert!(board_events(&events(&mut c).await).is_empty());
}

#[tokio::test]
async fn the_stale_flag_follows_the_oldest_github_input() {
    let mut r = rig("board_stale", SVC);
    // `release` at T0 and the rest 100 s later.
    release(&r.db, "O/svc", Some("v1"));
    put(&r.db, "github", "statuses/O/svc", &json!([]), T0 + 100_000);
    r.deriver.refresh(T0 + 100_000).unwrap();
    let row = r.db.snapshot("board", "deploys/svc").unwrap().unwrap();
    assert_eq!(row.fetched_at_ms, Some(ms(T0)));
    r.pump.refresh(T0 + 100_000).await;
    let mut c = connect(&r.public).await;
    c.next().await;
    // 190 s after the oldest input: past three intervals of 60 s.
    r.pump.refresh(T0 + 190_000).await;
    let ev = events(&mut c).await;
    let board = board_events(&ev);
    assert_eq!(board.len(), 1);
    assert_eq!(board[0]["stale"], true);
    // The oldest input is fetched again (the same body): the row is fresh.
    release_at(&r.db, "O/svc", "v1", T0 + 150_000);
    r.deriver.refresh(T0 + 190_000).unwrap();
    r.pump.refresh(T0 + 190_000).await;
    let ev = events(&mut c).await;
    let board = board_events(&ev);
    assert_eq!(board.len(), 1, "{ev:?}");
    assert_eq!(board[0]["stale"], false);
    assert_eq!(board[0]["fetched_at_ms"], ms(T0 + 100_000));
}

fn release_at(db: &Db, repo: &str, tag: &str, at: u64) {
    let body = json!({"tag": tag, "name": null, "published_at": null, "prerelease": false});
    put(db, "github", &format!("release/{repo}"), &body, at);
}

#[tokio::test]
async fn a_service_that_left_the_config_is_removed() {
    let mut r = rig("board_removed", &format!("{SVC}{OTHER}"));
    r.deriver.refresh(T0).unwrap();
    r.pump.refresh(T0).await;
    let mut c = connect(&r.public).await;
    c.next().await;
    let only_svc = Deriver::new(r.db.clone(), services(SVC));
    assert!(only_svc.refresh(T0).unwrap());
    r.pump.refresh(T0).await;
    let ev = events(&mut c).await;
    let board = board_events(&ev);
    assert_eq!(board.len(), 1);
    assert_eq!(board[0]["key"], "deploys/alpha");
    assert_eq!(board[0]["removed"], true);
    let (_, _, text) = get(&r.public, "/api/deploys").await;
    assert_eq!(text.matches("\"service\"").count(), 1);
}

// ---- the loop and startup ----

#[derive(Clone)]
struct TestClock(Arc<AtomicU64>);

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

async fn until(mut ok: impl FnMut() -> bool) {
    for _ in 0..500 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition never held");
}

#[tokio::test]
async fn the_loop_derives_at_once_and_on_a_change_and_stops_on_the_signal() {
    let db = db("board_loop");
    let clock = TestClock(Arc::new(AtomicU64::new(T0)));
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(board::run_loop(deriver(&db, SVC), clock.clone(), stop_rx));
    until(|| db.snapshot("board", "deploys/svc").unwrap().is_some()).await;
    assert_eq!(stored(&db, "svc")["latest_release"], Value::Null);
    release(&db, "O/svc", Some("v7.0.0"));
    until(|| stored(&db, "svc")["latest_release"]["tag"] == "v7.0.0").await;
    stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the loop did not stop")
        .unwrap();
    // A stopped loop derives no more.
    release(&db, "O/svc", Some("v8.0.0"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(stored(&db, "svc")["latest_release"]["tag"], "v7.0.0");
}

#[tokio::test]
async fn startup_stores_the_rows_before_the_first_snapshot() {
    let dir = common::test_dir("board_startup");
    let text = format!(
        "[server]\nlisten = \"127.0.0.1:18480\"\nadmin_listen = \"127.0.0.1:18481\"\n[storage]\ndatabase = \"{}\"\n{OTHER}",
        dir.join("hub.sqlite3").display()
    ) + &common::auth_config_text();
    let config = Config::parse(&text, "t").unwrap();
    let secrets = common::secrets_with_setup_code();
    let hub = hub::startup(&config, &secrets).unwrap();
    // Without a session the stream and the board are refused.
    let (status, _, body) = get_as(&hub.public, "/api/deploys", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.is_empty());
    let cookie = common::sign_in(&hub).await;
    let mut c = connect_as(&hub.public, Some(&cookie)).await;
    let (name, snap) = c.next().await;
    assert_eq!(name, "snapshot");
    assert!(
        snap["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["key"] == "deploys/alpha" && i["topic"] == "deploys")
    );
    let (status, _, body) = get_as(&hub.public, "/api/deploys", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("\"alpha\""));
    let (status, _, _) = get(&hub.admin, "/api/deploys").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_database_failure_answers_503_with_fixed_text() {
    let dir = common::test_dir("board_503");
    let path = dir.join("hub.sqlite3");
    let db = Db::open(&path).unwrap();
    let router = board::router(db);
    // Break the table from a second connection.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE snapshots;")
        .unwrap();
    let (status, headers, text) = get(&router, "/api/deploys").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(text, "the board is not available");
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
}

// ---- P2-04: what each row offers ----

/// The offers of a service named `svc` with the given environments, after the
/// release `release_tag`, whose statuses are `entries`, with `staging` and
/// `prod` live versions and views for `prod` as given.
fn offers_with(
    envs: &str,
    release_tag: Option<&str>,
    entries: &[(&str, Option<&str>)],
    staging: Option<&str>,
    prod: Option<&str>,
    in_progress: Option<&str>,
) -> Value {
    let db = db("board_offers");
    let text = format!(
        "\n[[service]]\nname = \"svc\"\nrepo = \"O/svc\"\ndeploy = {{ workflow = \"deploy.yml\", environments = {envs} }}\n"
    );
    release(&db, "O/svc", release_tag);
    statuses(&db, "O/svc", entries);
    if let Some(v) = staging {
        live(&db, "O/svc", "staging", v);
    }
    let mut views = Vec::new();
    if let Some(v) = in_progress {
        views.push(view("prod", 9, Some(v), "in_progress", SHA40));
    }
    if let Some(v) = prod {
        views.push(view("prod", 1, Some(v), "success", SHA40));
    }
    if !views.is_empty() {
        deployments(&db, "O/svc", "prod", &views);
    }
    deriver(&db, &text).refresh(T0).unwrap();
    stored(&db, "svc")["offers"].clone()
}

fn offer(env: &str, version: Option<&str>, refusal: Option<&str>) -> Value {
    json!({"environment": env, "version": version, "refusal": refusal})
}

#[test]
fn staging_is_allowed_for_an_unreleased_latest_and_prod_says_why_not() {
    let o = offers_with(BOTH, Some("v2.0.0"), &[("v2.0.0", None)], None, None, None);
    assert_eq!(
        o,
        json!([
            offer("staging", Some("v2.0.0"), None),
            offer("prod", Some("v2.0.0"), Some("not_passed_staging")),
        ])
    );
}

#[test]
fn staging_already_live_is_refused() {
    let o = offers_with(
        BOTH,
        Some("v2.0.0"),
        &[("v2.0.0", None)],
        Some("v2.0.0"),
        None,
        None,
    );
    assert_eq!(o[0], offer("staging", Some("v2.0.0"), Some("already_live")));
}

#[test]
fn prod_is_unknown_when_the_statuses_of_the_tag_were_not_read() {
    let o = offers_with(BOTH, Some("v2.0.0"), &[], None, None, None);
    assert_eq!(
        o[1],
        offer("prod", Some("v2.0.0"), Some("statuses_unknown"))
    );
}

#[test]
fn prod_is_allowed_when_passed_and_the_step_up_is_never_reported() {
    let o = offers_with(
        BOTH,
        Some("v2.0.0"),
        &[("v2.0.0", Some("success"))],
        None,
        Some("v1.0.0"),
        None,
    );
    assert_eq!(o[1], offer("prod", Some("v2.0.0"), None));
    assert!(!o.to_string().contains("step_up_required"));
}

#[test]
fn a_run_in_progress_makes_the_environment_under_way() {
    let o = offers_with(
        BOTH,
        Some("v2.0.0"),
        &[("v2.0.0", Some("success"))],
        None,
        None,
        Some("v1.9.0"),
    );
    assert_eq!(o[1], offer("prod", Some("v2.0.0"), Some("under_way")));
}

#[test]
fn with_no_release_the_version_is_null_and_the_refusal_is_version() {
    let o = offers_with(BOTH, None, &[], None, None, None);
    assert_eq!(
        o,
        json!([
            offer("staging", None, Some("version")),
            offer("prod", None, Some("version")),
        ])
    );
}

#[test]
fn a_service_with_no_staging_is_allowed_for_prod_and_only_configured_environments_show() {
    let o = offers_with("[\"prod\"]", Some("v2.0.0"), &[], None, None, None);
    assert_eq!(o, json!([offer("prod", Some("v2.0.0"), None)]));
    let o = offers_with("[\"staging\"]", Some("v2.0.0"), &[], None, None, None);
    assert_eq!(o, json!([offer("staging", Some("v2.0.0"), None)]));
}

#[test]
fn a_service_with_no_deploy_table_has_no_offers() {
    let db = db("board_no_offers");
    release(&db, "O/alpha", Some("v1.0.0"));
    deriver(&db, OTHER).refresh(T0).unwrap();
    assert_eq!(stored(&db, "alpha")["offers"], json!([]));
}

#[test]
fn offers_leave_the_body_a_pure_function_of_its_inputs() {
    let db = db("board_offers_pure");
    release(&db, "O/svc", Some("v2.0.0"));
    statuses(&db, "O/svc", &[("v2.0.0", Some("success"))]);
    let d = deriver(&db, SVC);
    assert!(d.refresh(T0).unwrap());
    let first = db.snapshot("board", "deploys/svc").unwrap().unwrap().body;
    assert!(!d.refresh(T0 + 1).unwrap());
    assert_eq!(
        db.snapshot("board", "deploys/svc").unwrap().unwrap().body,
        first
    );
}

#[test]
fn a_stored_body_with_offers_still_parses_as_a_deploy_row() {
    let db = db("board_offers_parse");
    release(&db, "O/svc", Some("v2.0.0"));
    live(&db, "O/svc", "staging", "v2.0.0");
    deriver(&db, SVC).refresh(T0).unwrap();
    let body = db
        .snapshot("board", "deploys/svc")
        .unwrap()
        .unwrap()
        .body
        .unwrap();
    assert!(body.contains("\"offers\""));
    let row: board::DeployRow = serde_json::from_str(&body).unwrap();
    assert_eq!(row.service, "svc");
    assert_eq!(row.staging.unwrap().version, "v2.0.0");
    assert_eq!(row.latest_release.unwrap().tag, "v2.0.0");
}

#[test]
fn every_refusal_name_has_a_text_in_the_web_table() {
    let ts = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/src/lib/deploys.ts"),
    )
    .unwrap();
    for r in hub::deploy_checks::Refusal::ALL {
        assert!(
            ts.contains(&format!("\"{}\"", r.name())),
            "web/src/lib/deploys.ts has no text for {}",
            r.name()
        );
    }
}

// ---- P2-04: the rollback list ----

/// `history/{repo}/{env}`, as the collector writes it, fetched at `at`.
fn history(db: &Db, repo: &str, env: &str, views: &[Value], at: u64) {
    put(
        db,
        "github",
        &format!("history/{repo}/{env}"),
        &json!(views),
        at,
    );
}

/// An entry that reached live with `version`, with the deployment id `id`.
fn old(env: &str, id: u64, version: &str) -> Value {
    view(env, id, Some(version), "inactive", SHA40)
}

/// A prod row whose live version is `v5.0.0`, latest release `v9.0.0`, with
/// the staging smoke passed for the tags in `passed`, and `hist` stored for
/// prod. Returns the board's stored body.
fn rollback_body(hist: &[Value], passed: &[&str]) -> Value {
    let db = db("board_rollback");
    release(&db, "O/svc", Some("v9.0.0"));
    let entries: Vec<(&str, Option<&str>)> = passed.iter().map(|t| (*t, Some("success"))).collect();
    statuses(&db, "O/svc", &entries);
    live(&db, "O/svc", "prod", "v5.0.0");
    history(&db, "O/svc", "prod", hist, T0);
    deriver(&db, SVC).refresh(T0).unwrap();
    stored(&db, "svc")
}

fn versions(body: &Value, env: &str) -> Vec<(String, Value)> {
    let entry = body["rollback"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["environment"] == env)
        .unwrap();
    entry["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["version"].as_str().unwrap().to_string(),
                v["refusal"].clone(),
            )
        })
        .collect()
}

fn names(body: &Value, env: &str) -> Vec<String> {
    versions(body, env).into_iter().map(|v| v.0).collect()
}

fn live_view(env: &str, version: &str) -> Value {
    view(env, 1, Some(version), "success", SHA40)
}

#[test]
fn the_list_is_newest_first_distinct_and_without_the_live_version() {
    let body = rollback_body(
        &[
            live_view("prod", "v5.0.0"),
            old("prod", 2, "v4.0.0"),
            old("prod", 3, "v5.0.0"),
            old("prod", 4, "v3.0.0"),
            old("prod", 5, "v4.0.0"),
            old("prod", 6, "v2.0.0"),
        ],
        &[],
    );
    assert_eq!(names(&body, "prod"), ["v4.0.0", "v3.0.0", "v2.0.0"]);
    assert_eq!(names(&body, "staging"), Vec::<String>::new());
    let envs: Vec<&str> = body["rollback"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["environment"].as_str().unwrap())
        .collect();
    assert_eq!(envs, ["staging", "prod"]);
}

#[test]
fn a_bad_tag_and_an_entry_that_never_reached_live_are_skipped() {
    let body = rollback_body(
        &[
            live_view("prod", "v5.0.0"),
            old("prod", 2, "latest"),
            old("prod", 3, "v4.0"),
            view("prod", 5, Some("v3.8.0"), "queued", SHA40),
            view("prod", 6, None, "inactive", SHA40),
            view("prod", 7, Some("v3.7.0"), "pending", SHA40),
            old("prod", 8, "v3.0.0-rc.1"),
        ],
        &[],
    );
    assert_eq!(names(&body, "prod"), ["v3.0.0-rc.1"]);
}

#[test]
fn at_most_four_are_listed() {
    let mut hist = vec![live_view("prod", "v5.0.0")];
    for i in 0..8u64 {
        hist.push(old("prod", 10 + i, &format!("v4.{i}.0")));
    }
    let body = rollback_body(&hist, &[]);
    assert_eq!(
        names(&body, "prod"),
        ["v4.0.0", "v4.1.0", "v4.2.0", "v4.3.0"]
    );
}

#[test]
fn a_history_that_starts_with_an_earlier_live_version_lists_it_first() {
    // The history was read when v4.0.0 was live; v5.0.0 is live now.
    let body = rollback_body(
        &[live_view("prod", "v4.0.0"), old("prod", 2, "v3.0.0")],
        &[],
    );
    assert_eq!(names(&body, "prod"), ["v4.0.0", "v3.0.0"]);
}

#[test]
fn statuses_unknown_is_no_refusal_and_the_other_refusals_are_kept() {
    let body = rollback_body(
        &[
            live_view("prod", "v5.0.0"),
            old("prod", 2, "v4.0.0"),
            old("prod", 3, "v3.0.0"),
        ],
        &["v4.0.0"],
    );
    // v4.0.0 passed staging; v3.0.0 has no entry at all: unknown, so none.
    assert_eq!(
        versions(&body, "prod"),
        [
            ("v4.0.0".to_string(), Value::Null),
            ("v3.0.0".to_string(), Value::Null)
        ]
    );
    // A tag with an entry that did not pass keeps `not_passed_staging`.
    let db = db("board_rollback_np");
    release(&db, "O/svc", Some("v9.0.0"));
    put(
        &db,
        "github",
        "statuses/O/svc",
        &json!([{"tag": "v4.0.0", "sha": SHA40, "staging_smoke": null, "prod_deployed": null}]),
        T0,
    );
    live(&db, "O/svc", "prod", "v5.0.0");
    history(&db, "O/svc", "prod", &[old("prod", 2, "v4.0.0")], T0);
    deriver(&db, SVC).refresh(T0).unwrap();
    assert_eq!(
        versions(&stored(&db, "svc"), "prod"),
        [("v4.0.0".to_string(), json!("not_passed_staging"))]
    );
}

#[test]
fn under_way_is_kept_on_every_version_of_that_environment() {
    let db = db("board_rollback_under_way");
    release(&db, "O/svc", Some("v9.0.0"));
    statuses(&db, "O/svc", &[]);
    deployments(
        &db,
        "O/svc",
        "prod",
        &[
            view("prod", 9, Some("v9.0.0"), "in_progress", SHA40),
            live_view("prod", "v5.0.0"),
        ],
    );
    history(
        &db,
        "O/svc",
        "prod",
        &[live_view("prod", "v5.0.0"), old("prod", 2, "v4.0.0")],
        T0,
    );
    deriver(&db, SVC).refresh(T0).unwrap();
    assert_eq!(
        versions(&stored(&db, "svc"), "prod"),
        [("v4.0.0".to_string(), json!("under_way"))]
    );
}

#[test]
fn staging_is_listed_too_and_has_no_gate() {
    let db = db("board_rollback_staging");
    release(&db, "O/svc", Some("v9.0.0"));
    live(&db, "O/svc", "staging", "v5.0.0");
    history(
        &db,
        "O/svc",
        "staging",
        &[live_view("staging", "v5.0.0"), old("staging", 2, "v4.0.0")],
        T0,
    );
    deriver(&db, SVC).refresh(T0).unwrap();
    assert_eq!(
        versions(&stored(&db, "svc"), "staging"),
        [("v4.0.0".to_string(), Value::Null)]
    );
}

#[test]
fn main_builds_are_never_listed_and_take_no_place() {
    let db = db("board_rollback_main");
    release(&db, "O/svc", Some("v9.0.0"));
    live(&db, "O/svc", "prod", "v0.5.0");
    history(
        &db,
        "O/svc",
        "prod",
        &[
            live_view("prod", "v0.5.0"),
            old("prod", 2, "v0.5.0-main.aaaaaaaaaaaa"),
            old("prod", 3, "v0.4.0"),
            old("prod", 4, "v0.5.0-main.bbbbbbbbbbbb"),
            old("prod", 5, "v0.3.0"),
        ],
        T0,
    );
    deriver(&db, SVC).refresh(T0).unwrap();
    assert_eq!(names(&stored(&db, "svc"), "prod"), ["v0.4.0", "v0.3.0"]);
}

#[test]
fn a_live_main_build_on_staging_is_not_listed() {
    let db = db("board_rollback_live_main");
    release(&db, "O/svc", Some("v9.0.0"));
    let label = "v0.5.0-main.0123456789ab";
    live(&db, "O/svc", "staging", label);
    history(
        &db,
        "O/svc",
        "staging",
        &[
            live_view("staging", label),
            old("staging", 2, "v0.5.0"),
            old("staging", 3, "v0.4.0"),
        ],
        T0,
    );
    deriver(&db, SVC).refresh(T0).unwrap();
    assert_eq!(names(&stored(&db, "svc"), "staging"), ["v0.5.0", "v0.4.0"]);
}

#[test]
fn an_unknown_live_version_gives_an_empty_list() {
    let db = db("board_rollback_no_live");
    release(&db, "O/svc", Some("v9.0.0"));
    history(&db, "O/svc", "prod", &[old("prod", 2, "v4.0.0")], T0);
    deriver(&db, SVC).refresh(T0).unwrap();
    assert_eq!(names(&stored(&db, "svc"), "prod"), Vec::<String>::new());
}

#[test]
fn a_service_with_no_deploy_table_has_no_rollback() {
    let db = db("board_rollback_none");
    release(&db, "O/alpha", Some("v1.0.0"));
    deriver(&db, OTHER).refresh(T0).unwrap();
    assert_eq!(stored(&db, "alpha")["rollback"], json!([]));
}

#[test]
fn an_older_entry_in_waiting_or_queued_changes_nothing_else() {
    let plain = rollback_body(&[live_view("prod", "v5.0.0")], &[]);
    let with = rollback_body(
        &[
            live_view("prod", "v5.0.0"),
            view("prod", 2, Some("v4.0.0"), "waiting", SHA40),
            view("prod", 3, Some("v3.0.0"), "queued", SHA40),
        ],
        &[],
    );
    for field in [
        "in_progress",
        "staging",
        "production",
        "behind",
        "mismatch",
        "offers",
    ] {
        assert_eq!(with[field], plain[field], "{field}");
    }
    assert_eq!(with["in_progress"], json!([]));
    assert_eq!(names(&with, "prod"), Vec::<String>::new());
}

#[test]
fn a_history_entry_never_changes_what_is_live_or_behind() {
    let db = db("board_rollback_live");
    release(&db, "O/svc", Some("v2.0.0"));
    statuses(&db, "O/svc", &[("v2.0.0", Some("success"))]);
    live(&db, "O/svc", "prod", "v1.0.0");
    // A newer, live-looking entry only in the history.
    history(
        &db,
        "O/svc",
        "prod",
        &[view("prod", 5, Some("v2.0.0"), "success", SHA64)],
        T0,
    );
    deriver(&db, SVC).refresh(T0).unwrap();
    let body = stored(&db, "svc");
    assert_eq!(body["production"]["version"], "v1.0.0");
    assert_eq!(body["behind"], true);
    assert_eq!(body["mismatch"], false);
}

#[test]
fn an_old_failed_or_unreadable_history_row_leaves_the_row_time_alone() {
    let t = |db: &Db| {
        db.snapshot("board", "deploys/svc")
            .unwrap()
            .unwrap()
            .fetched_at_ms
    };
    // Old.
    let db1 = db("board_rollback_time_old");
    release(&db1, "O/svc", Some("v2.0.0"));
    live(&db1, "O/svc", "prod", "v1.0.0");
    history(
        &db1,
        "O/svc",
        "prod",
        &[old("prod", 2, "v0.9.0")],
        T0 - 600_000,
    );
    deriver(&db1, SVC).refresh(T0 + 5).unwrap();
    assert_eq!(t(&db1), Some(ms(T0)));
    // Only an error, no body.
    let db2 = db("board_rollback_time_err");
    release(&db2, "O/svc", Some("v2.0.0"));
    live(&db2, "O/svc", "prod", "v1.0.0");
    db2.snapshot_failed("github", "history/O/svc/prod", "boom", ms(T0 + 3))
        .unwrap();
    deriver(&db2, SVC).refresh(T0 + 5).unwrap();
    assert_eq!(t(&db2), Some(ms(T0)));
    assert_eq!(names(&stored(&db2, "svc"), "prod"), Vec::<String>::new());
    // A body that does not parse.
    let db3 = db("board_rollback_time_bad");
    release(&db3, "O/svc", Some("v2.0.0"));
    live(&db3, "O/svc", "prod", "v1.0.0");
    put(
        &db3,
        "github",
        "history/O/svc/prod",
        &json!({"x": 1}),
        T0 - 9,
    );
    deriver(&db3, SVC).refresh(T0 + 5).unwrap();
    assert_eq!(t(&db3), Some(ms(T0)));
    assert_eq!(names(&stored(&db3, "svc"), "prod"), Vec::<String>::new());
}

#[test]
fn unchanged_inputs_give_the_same_rollback_bytes() {
    let db = db("board_rollback_pure");
    release(&db, "O/svc", Some("v9.0.0"));
    live(&db, "O/svc", "prod", "v5.0.0");
    history(
        &db,
        "O/svc",
        "prod",
        &[live_view("prod", "v5.0.0"), old("prod", 2, "v4.0.0")],
        T0,
    );
    let d = deriver(&db, SVC);
    assert!(d.refresh(T0).unwrap());
    let first = db.snapshot("board", "deploys/svc").unwrap().unwrap().body;
    assert!(first.as_deref().unwrap().contains("\"rollback\""));
    assert!(!d.refresh(T0 + 1).unwrap());
    assert_eq!(
        db.snapshot("board", "deploys/svc").unwrap().unwrap().body,
        first
    );
}

#[test]
fn a_stored_body_with_rollback_still_parses_as_a_deploy_row() {
    let body = rollback_body(
        &[live_view("prod", "v5.0.0"), old("prod", 2, "v4.0.0")],
        &[],
    );
    assert_eq!(names(&body, "prod"), ["v4.0.0"]);
    let row: board::DeployRow = serde_json::from_value(body).unwrap();
    assert_eq!(row.production.unwrap().version, "v5.0.0");
    assert_eq!(row.latest_release.unwrap().tag, "v9.0.0");
}

#[test]
fn the_history_key_is_not_on_the_stream() {
    assert_eq!(topic("github", "history/O/svc/prod"), None);
}
