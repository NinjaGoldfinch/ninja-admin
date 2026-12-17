//! The bump pull request's write path (P3-05, part 2) over a scripted GitHub:
//! `POST /api/releases/bump`, its table, the preview's `bump` object and the
//! follower. No network and no real key. The wire itself (the token, the
//! allow-list and the six writes) is tested in `tests/release_https.rs`.

mod common;

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use common::{
    FakeRandom, SETUP_CODE, TestClock, auth_config_text, config_text, get_as, post_as, sha256_hex,
    sign_in, test_dir,
};
use hub::config::Config;
use hub::release::{Backend, Fut};
use hub::secrets::{SETUP_CODE_VAR, Secrets};
use hub::signing::SignedTag;
use hub::sources::SourceError;
use hub::sources::github::{
    BranchHead, BranchRef, CheckRun, CommitStatus, CommitTree, CommitsSince, CompareStatus,
    Comparison, FileAt, GhRelease, PullState, RefStatuses, StatusState, Tag, TagRef,
};
use hub::sources::github_rest::{
    BumpError, BumpFailure, BumpOpened, BumpStep, BumpWrite, DispatchError, DispatchRequest,
    DispatchedRun, RunInfo, TagMade, WriteError,
};
use serde_json::{Value, json};

const T0: u64 = 1_797_411_600_000;
const MIN: u64 = 60_000;
const DAY: u64 = 86_400_000;
const SERVICES: &str = "\n[[service]]\nname = \"svc\"\nrepo = \"NinjaGoldfinch/svc\"\n\
release = { required_checks = [\"check\"], bump_files = [{ path = \"openapi.json\", kind = \"openapi\" }] }\n\
\n[[service]]\nname = \"plain\"\nrepo = \"NinjaGoldfinch/plain\"\nrelease = {}\n\
\n[[service]]\nname = \"norel\"\nrepo = \"NinjaGoldfinch/norel\"\n";

fn head() -> String {
    "a1".repeat(32)
}

fn bump_commit() -> String {
    "c3".repeat(32)
}

fn rid(n: u32) -> String {
    format!("req-{n:016}")
}

fn cargo(version: &str) -> FileAt {
    FileAt::Found(format!("[package]\nname = \"x\"\nversion = \"{version}\"\n").into_bytes())
}

fn openapi(version: &str) -> FileAt {
    FileAt::Found(
        format!("{{\n  \"openapi\": \"3.1.0\",\n  \"info\": {{\n    \"version\": \"{version}\"\n  }}\n}}\n")
            .into_bytes(),
    )
}

fn pull_state(sha: &str, open: bool, merged: bool) -> PullState {
    PullState {
        open,
        merged,
        head_sha: sha.to_string(),
        head_ref: "release-bump/v1.0.1".into(),
        base_ref: "main".into(),
    }
}

fn run(name: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
    CheckRun {
        name: name.into(),
        status: status.into(),
        conclusion: conclusion.map(str::to_string),
    }
}

/// What `open_bump` was given: paths with the new text, the tree, the parent,
/// the version and the base branch.
type Opened = (Vec<(String, String)>, String, String, String, String);

struct Fake {
    calls: Mutex<Vec<String>>,
    head: Mutex<String>,
    tags: Mutex<Vec<Tag>>,
    file: Mutex<FileAt>,
    bump_file: Mutex<FileAt>,
    existing: Mutex<Option<BranchRef>>,
    read_error: Mutex<bool>,
    runs: Mutex<Vec<CheckRun>>,
    statuses: Mutex<Vec<CommitStatus>>,
    checked_at: Mutex<Vec<String>>,
    pull: Mutex<Result<PullState, SourceError>>,
    open: Mutex<Result<BumpOpened, BumpError>>,
    opened: Mutex<Vec<Opened>>,
    /// Run once, in `branch_ref`, the last read before the live check.
    race: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    panic_open: Mutex<bool>,
}

impl Fake {
    fn new() -> Arc<Fake> {
        Arc::new(Fake {
            calls: Mutex::new(vec![]),
            head: Mutex::new(head()),
            tags: Mutex::new(vec![Tag {
                name: "v1.0.0".into(),
                sha: "b2".repeat(32),
            }]),
            file: Mutex::new(cargo("1.0.0")),
            bump_file: Mutex::new(openapi("1.0.0")),
            existing: Mutex::new(None),
            read_error: Mutex::new(false),
            runs: Mutex::new(vec![run("check", "completed", Some("success"))]),
            statuses: Mutex::new(vec![]),
            checked_at: Mutex::new(vec![]),
            pull: Mutex::new(Ok(pull_state(&bump_commit(), true, false))),
            open: Mutex::new(Ok(BumpOpened {
                bump_commit: bump_commit(),
                pr_number: 12,
            })),
            opened: Mutex::new(vec![]),
            race: Mutex::new(None),
            panic_open: Mutex::new(false),
        })
    }
    fn log(&self, what: &str) {
        self.calls.lock().unwrap().push(what.to_string());
    }
    fn count(&self, name: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.as_str() == name)
            .count()
    }
    fn ok<T>(&self, v: T) -> Result<T, SourceError> {
        if *self.read_error.lock().unwrap() {
            Err(SourceError::Unavailable("down".into()))
        } else {
            Ok(v)
        }
    }
}

fn ready<'a, T: Send + 'a>(v: T) -> Fut<'a, T> {
    Box::pin(async move { v })
}

impl Backend for Fake {
    fn default_head<'a>(&'a self, _: &'a str) -> Fut<'a, Result<BranchHead, SourceError>> {
        self.log("default_head");
        ready(self.ok(BranchHead {
            branch: "main".into(),
            commit: self.head.lock().unwrap().clone(),
        }))
    }
    fn tags<'a>(&'a self, _: &'a str) -> Fut<'a, Result<Vec<Tag>, SourceError>> {
        self.log("tags");
        ready(Ok(self.tags.lock().unwrap().clone()))
    }
    fn compare<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Comparison, SourceError>> {
        self.log("compare");
        ready(Ok(Comparison {
            status: CompareStatus::Identical,
            ahead_by: 0,
            behind_by: 0,
        }))
    }
    fn check_runs<'a>(
        &'a self,
        _: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<Vec<CheckRun>, SourceError>> {
        self.log("check_runs");
        self.checked_at.lock().unwrap().push(commit.to_string());
        ready(Ok(self.runs.lock().unwrap().clone()))
    }
    fn ref_statuses<'a>(
        &'a self,
        _: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<RefStatuses, SourceError>> {
        self.log("ref_statuses");
        ready(Ok(RefStatuses {
            sha: commit.to_string(),
            statuses: self.statuses.lock().unwrap().clone(),
        }))
    }
    fn file_at<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>> {
        self.log("file_at");
        ready(self.ok(self.file.lock().unwrap().clone()))
    }
    fn commits_since<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<CommitsSince, SourceError>> {
        self.log("commits_since");
        ready(Ok(CommitsSince {
            total: 0,
            commits: vec![],
        }))
    }
    fn release_by_tag<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Option<GhRelease>, SourceError>> {
        ready(Ok(None))
    }
    fn tag_ref<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Option<TagRef>, SourceError>> {
        ready(Ok(None))
    }
    fn create_signed_tag<'a>(
        &'a self,
        _: &'a str,
        _: &'a SignedTag,
    ) -> Fut<'a, Result<TagMade, WriteError>> {
        panic!("a bump makes no tag")
    }
    fn patch_release_body<'a>(
        &'a self,
        _: &'a str,
        _: u64,
        _: &'a str,
    ) -> Fut<'a, Result<(), WriteError>> {
        panic!("a bump patches no release")
    }
    fn run<'a>(&'a self, _: &'a str, _: u64) -> Fut<'a, Result<RunInfo, SourceError>> {
        panic!("a bump follows no run")
    }
    fn dispatch<'a>(
        &'a self,
        _: &'a DispatchRequest<'a>,
    ) -> Fut<'a, Result<DispatchedRun, DispatchError>> {
        panic!("a bump dispatches nothing")
    }
    fn bump_file_at<'a>(
        &'a self,
        _: &'a str,
        path: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>> {
        self.log("bump_file_at");
        assert_eq!(path, "openapi.json");
        ready(self.ok(self.bump_file.lock().unwrap().clone()))
    }
    fn commit_tree<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<CommitTree, SourceError>> {
        self.log("commit_tree");
        ready(self.ok(CommitTree {
            tree: "d4".repeat(32),
        }))
    }
    fn branch_ref<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Option<BranchRef>, SourceError>> {
        self.log("branch_ref");
        let hook = self.race.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        ready(self.ok(self.existing.lock().unwrap().clone()))
    }
    fn pull<'a>(&'a self, _: &'a str, _: u64) -> Fut<'a, Result<PullState, SourceError>> {
        self.log("pull");
        ready(self.pull.lock().unwrap().clone())
    }
    fn open_bump<'a>(&'a self, w: &'a BumpWrite<'a>) -> Fut<'a, Result<BumpOpened, BumpError>> {
        self.log("open_bump");
        let panic_now = *self.panic_open.lock().unwrap();
        assert!(!panic_now, "open_bump panics, as the test asked");
        self.opened.lock().unwrap().push((
            w.files
                .iter()
                .map(|f| {
                    (
                        f.path.clone(),
                        String::from_utf8(f.edited.bytes.clone()).unwrap(),
                    )
                })
                .collect(),
            w.base_tree.to_string(),
            w.parent.to_string(),
            w.version.text(),
            w.default_branch.to_string(),
        ));
        ready(self.open.lock().unwrap().clone())
    }
}

struct Rig {
    hub: hub::Hub,
    clock: Arc<TestClock>,
    fake: Arc<Fake>,
    cookie: String,
    path: std::path::PathBuf,
}

fn secrets() -> Secrets {
    Secrets::from_lookup(|k| (k == SETUP_CODE_VAR).then(|| sha256_hex(SETUP_CODE))).unwrap()
}

fn start(path: &std::path::Path, clock: &Arc<TestClock>, fake: Option<&Arc<Fake>>) -> hub::Hub {
    let text = config_text(path) + &auth_config_text() + SERVICES;
    let config = Config::parse(&text, "t").unwrap();
    let b = fake.map(|f| f.clone() as Arc<dyn Backend>);
    hub::startup_with_backends(
        &config,
        &secrets(),
        clock.clone(),
        FakeRandom::new(),
        None,
        b,
    )
    .unwrap()
}

impl Rig {
    async fn new(name: &str) -> Rig {
        let path = test_dir(name).join("hub.sqlite3");
        let clock = TestClock::new(T0);
        let fake = Fake::new();
        let hub = start(&path, &clock, Some(&fake));
        let cookie = sign_in(&hub).await;
        Rig {
            hub,
            clock,
            fake,
            cookie,
            path,
        }
    }
    fn reopen(&self) -> Rig {
        let fake = Fake::new();
        Rig {
            hub: start(&self.path, &self.clock, Some(&fake)),
            clock: self.clock.clone(),
            fake,
            cookie: self.cookie.clone(),
            path: self.path.clone(),
        }
    }
    async fn get(&self, query: &str) -> common::Reply {
        get_as(
            &self.hub.public,
            &format!("/api/releases{query}"),
            Some(&self.cookie),
        )
        .await
    }
    async fn post(&self, body: &Value) -> common::Reply {
        post_as(
            &self.hub.public,
            "/api/releases/bump",
            Some(&self.cookie),
            body,
        )
        .await
    }
    fn conn(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.path).unwrap()
    }
    fn rows(&self) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM bumps", [], |r| r.get(0))
            .unwrap()
    }
    /// (state, pr_number, failed_step, branch_left, checks, head_changed)
    fn row(
        &self,
        n: u32,
    ) -> (
        String,
        Option<i64>,
        Option<String>,
        i64,
        Option<String>,
        i64,
    ) {
        self.conn()
            .query_row(
                "SELECT state, pr_number, failed_step, branch_left, checks, head_changed \
                 FROM bumps WHERE request_id = ?1",
                [rid(n)],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap()
    }
    fn audit(&self) -> Vec<(String, Option<String>, i64, Value)> {
        let c = self.conn();
        let mut stmt = c
            .prepare(
                "SELECT outcome, reason, status, summary FROM audit WHERE action = 'bump' \
                 ORDER BY id",
            )
            .unwrap();
        stmt.query_map([], |r| {
            let s: String = r.get(3)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                serde_json::from_str(&s).unwrap(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
    fn now(&self) -> u64 {
        hub::stream::Clock::now_ms(&*self.clock)
    }
    /// One accepted bump of 1.0.1, row 1, open.
    async fn opened(name: &str) -> Rig {
        let r = Rig::new(name).await;
        assert_eq!(r.post(&body(1, "1.0.1")).await.status, StatusCode::CREATED);
        r
    }
}

fn body(n: u32, version: &str) -> Value {
    json!({"service": "svc", "version": version, "commit": head(), "request_id": rid(n)})
}

async fn refused(r: &Rig, b: &Value) -> (StatusCode, Value) {
    let res = r.post(b).await;
    (res.status, res.json())
}

// ---- the POST ----

#[tokio::test]
async fn a_bump_edits_in_memory_opens_the_pull_request_and_records_one_audit_row() {
    let r = Rig::new("bump_ok").await;
    let res = r.post(&body(1, "1.0.1")).await;
    assert_eq!(res.status, StatusCode::CREATED);
    let j = res.json();
    assert_eq!(j["pr_number"], 12);
    assert_eq!(j["branch"], "release-bump/v1.0.1");
    assert_eq!(j["pr_url"], "https://github.com/NinjaGoldfinch/svc/pull/12");
    assert_eq!(j["bump_commit"], bump_commit());
    assert_eq!(j["state"], "open");
    let opened = r.fake.opened.lock().unwrap().clone();
    assert_eq!(opened.len(), 1);
    let (files, tree, parent, version, base) = &opened[0];
    assert_eq!(files[0].0, "Cargo.toml");
    assert!(files[0].1.contains("version = \"1.0.1\""));
    assert_eq!(files[1].0, "openapi.json");
    assert!(files[1].1.contains("\"version\": \"1.0.1\""));
    assert_eq!(
        (
            tree.as_str(),
            parent.as_str(),
            version.as_str(),
            base.as_str()
        ),
        ("d4".repeat(32).as_str(), head().as_str(), "1.0.1", "main")
    );
    assert_eq!(r.row(1).0, "open");
    assert_eq!(r.row(1).1, Some(12));
    let rows = r.audit();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].2), ("allowed", 201));
    let s = &rows[0].3;
    assert_eq!(s["service"], "svc");
    assert_eq!(s["version"], "1.0.1");
    assert_eq!(s["commit"], head());
    assert_eq!(s["branch"], "release-bump/v1.0.1");
    assert_eq!(s["pr_number"], 12);
    assert!(!s.to_string().contains("openapi"));
}

#[tokio::test]
async fn a_bump_needs_a_fresh_step_up_and_a_good_body() {
    let r = Rig::new("bump_stepup").await;
    let mut cases = vec![
        json!({"service": "svc", "version": "1.0.1", "request_id": rid(1)}),
        json!({"service": "svc", "version": "1.0.1", "commit": head(), "request_id": rid(1), "extra": 1}),
        json!({"service": "svc", "version": "v1.0.1", "commit": head(), "request_id": rid(1)}),
        json!({"service": "svc", "version": "1.0", "commit": head(), "request_id": rid(1)}),
        json!({"service": "svc", "version": "1.0.01", "commit": head(), "request_id": rid(1)}),
        json!({"service": "svc", "version": "1.0.1-alpha.1", "commit": head(), "request_id": rid(1)}),
        json!({"service": "svc", "version": "1.0.1", "commit": "main", "request_id": rid(1)}),
        json!({"service": "svc", "version": "1.0.1", "commit": head(), "request_id": "short"}),
    ];
    cases.push(
        json!({"service": "svc", "version": "1.0.1", "commit": head(),
        "request_id": rid(1), "pad": "x".repeat(5000)}),
    );
    for c in cases {
        assert_eq!(refused(&r, &c).await.0, StatusCode::BAD_REQUEST, "{c}");
    }
    assert!(r.fake.calls.lock().unwrap().is_empty());
    r.clock.advance(11 * MIN);
    let res = r.post(&body(1, "1.0.1")).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.text(), r#"{"error":"step_up_required"}"#);
    assert!(r.fake.calls.lock().unwrap().is_empty());
    assert_eq!(r.rows(), 0);
    assert_eq!(
        r.audit().last().unwrap().1.as_deref(),
        Some("step_up_required")
    );
}

#[tokio::test]
async fn the_first_refusal_wins_before_any_read() {
    let path = test_dir("bump_noapp").join("hub.sqlite3");
    let clock = TestClock::new(T0);
    let hub = start(&path, &clock, None);
    let cookie = sign_in(&hub).await;
    let res = post_as(
        &hub.public,
        "/api/releases/bump",
        Some(&cookie),
        &body(1, "1.0.1"),
    )
    .await;
    assert_eq!(
        (res.status, res.json()["error"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("github_not_set"))
    );
    let r = Rig::new("bump_first").await;
    let mut b = body(1, "1.0.1");
    b["service"] = json!("nobody");
    assert_eq!(
        refused(&r, &b).await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "unknown_service"})
        )
    );
    b["service"] = json!("norel");
    assert_eq!(
        refused(&r, &b).await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "no_release"})
        )
    );
    assert!(r.fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_repeat_gives_the_stored_answer_with_no_second_token() {
    let r = Rig::opened("bump_repeat").await;
    let first = r.post(&body(1, "1.0.1")).await;
    assert_eq!(first.status, StatusCode::CREATED);
    assert_eq!(first.json()["pr_number"], 12);
    assert_eq!(r.fake.count("open_bump"), 1);
    // The read calls of the first POST only: a repeat reads nothing.
    let reads = r.fake.calls.lock().unwrap().len();
    r.post(&body(1, "1.0.1")).await;
    assert_eq!(r.fake.calls.lock().unwrap().len(), reads);
    // Other fields under the same id.
    assert_eq!(
        refused(&r, &body(1, "1.1.0")).await,
        (StatusCode::CONFLICT, json!({"error": "request_id_reused"}))
    );
    let mut other = body(1, "1.0.1");
    other["service"] = json!("plain");
    assert_eq!(refused(&r, &other).await.1["error"], "request_id_reused");
    let rows = r.audit();
    assert_eq!(rows[1].3["repeat"], true);
    // A row still being opened is under way.
    r.conn()
        .execute(
            "INSERT INTO bumps (request_id, service, version, commit_id, branch, state, \
             created_at_ms, updated_at_ms) VALUES (?1, 'plain', '1.0.1', ?2, 'x', 'opening', 1, 1)",
            rusqlite::params![rid(9), head()],
        )
        .unwrap();
    let mut b = body(9, "1.0.1");
    b["service"] = json!("plain");
    assert_eq!(
        refused(&r, &b).await,
        (StatusCode::CONFLICT, json!({"error": "under_way"}))
    );
}

#[tokio::test]
async fn a_replayed_request_id_for_another_service_is_refused() {
    let r = Rig::opened("bump_repeat_service").await;
    let calls = r.fake.calls.lock().unwrap().len();
    let mut other = body(1, "1.0.1");
    other["service"] = json!("plain");
    assert_eq!(
        refused(&r, &other).await,
        (StatusCode::CONFLICT, json!({"error": "request_id_reused"}))
    );
    assert_eq!(r.fake.calls.lock().unwrap().len(), calls);
    assert_eq!(r.fake.count("open_bump"), 1);
    let row = r.row(1);
    assert_eq!((row.0.as_str(), row.1), ("open", Some(12)));
    let audit = r.audit();
    assert_eq!(audit.last().unwrap().1.as_deref(), Some("check_failed"));
}

#[tokio::test]
async fn a_conflict_after_the_live_check_answers_bump_open_with_the_pr_number() {
    let r = Rig::new("bump_race").await;
    let committer = Arc::new(Mutex::new(
        None::<std::thread::JoinHandle<Result<(), String>>>,
    ));
    let (path, slot) = (r.path.clone(), committer.clone());
    *r.fake.race.lock().unwrap() = Some(Box::new(move || {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.busy_timeout(std::time::Duration::from_millis(5000))
            .unwrap();
        c.execute_batch("BEGIN IMMEDIATE").unwrap();
        c.execute(
            "INSERT INTO bumps (request_id, service, version, commit_id, branch, state, \
             pr_number, created_at_ms, updated_at_ms) \
             VALUES (?1, 'svc', '1.0.1', ?2, 'release-bump/v1.0.1', 'open', 34, 1, 1)",
            rusqlite::params![rid(8), head()],
        )
        .unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            c.execute_batch("COMMIT").map_err(|e| e.to_string())
        });
        *slot.lock().unwrap() = Some(t);
    }));
    let res = r.post(&body(1, "1.0.1")).await;
    let t = committer.lock().unwrap().take().expect("the hook ran");
    assert_eq!(t.join().unwrap(), Ok(()));
    assert_eq!(res.status, StatusCode::CONFLICT);
    let j = res.json();
    assert_eq!(j["error"], "bump_open");
    assert_eq!(j["pr_number"], 34);
    assert_eq!(j["pr_url"], "https://github.com/NinjaGoldfinch/svc/pull/34");
    assert_eq!(r.fake.count("open_bump"), 0);
    assert_eq!(r.rows(), 1);
    assert_eq!(r.row(8).0, "open");
    let audit = r.audit();
    assert_eq!(audit.last().unwrap().0, "refused");
}

#[tokio::test]
async fn each_check_has_its_status_and_name_and_opens_nothing() {
    let r = Rig::new("bump_checks").await;
    let err = |v: Value| v["error"].as_str().unwrap().to_string();
    // github_unavailable
    *r.fake.read_error.lock().unwrap() = true;
    let (s, j) = refused(&r, &body(1, "1.0.1")).await;
    assert_eq!(
        (s, err(j)),
        (StatusCode::BAD_GATEWAY, "github_unavailable".into())
    );
    *r.fake.read_error.lock().unwrap() = false;
    // head_moved
    let mut b = body(2, "1.0.1");
    b["commit"] = json!("b9".repeat(32));
    assert_eq!(refused(&r, &b).await.0, StatusCode::CONFLICT);
    assert_eq!(refused(&r, &b).await.1["error"], "head_moved");
    // version: the file has no version, and one that is not higher
    *r.fake.file.lock().unwrap() = FileAt::Found(b"[package]\nname = \"x\"\n".to_vec());
    let (s, j) = refused(&r, &body(3, "1.0.1")).await;
    assert_eq!(
        (s, err(j)),
        (StatusCode::UNPROCESSABLE_ENTITY, "version".into())
    );
    *r.fake.file.lock().unwrap() = cargo("1.0.0");
    let (s, j) = refused(&r, &body(4, "1.0.0")).await;
    assert_eq!(
        (s, err(j)),
        (StatusCode::UNPROCESSABLE_ENTITY, "version".into())
    );
    // bump_file: missing, too large and one that cannot be edited
    for f in [
        FileAt::Missing,
        FileAt::TooLarge,
        FileAt::Found(b"{}".to_vec()),
    ] {
        *r.fake.bump_file.lock().unwrap() = f;
        let (s, j) = refused(&r, &body(5, "1.0.1")).await;
        assert_eq!(
            (s, err(j.clone())),
            (StatusCode::UNPROCESSABLE_ENTITY, "bump_file".into())
        );
        assert_eq!(j["path"], "openapi.json");
    }
    *r.fake.bump_file.lock().unwrap() = openapi("1.0.0");
    // not_offered: higher than the file, but not the next patch, minor or major
    for v in ["1.0.2", "1.2.0", "3.0.0", "1.1.1"] {
        let (s, j) = refused(&r, &body(6, v)).await;
        assert_eq!(
            (s, err(j)),
            (StatusCode::UNPROCESSABLE_ENTITY, "not_offered".into()),
            "{v}"
        );
    }
    // branch_exists
    *r.fake.existing.lock().unwrap() = Some(BranchRef {
        sha: "e5".repeat(32),
    });
    let (s, j) = refused(&r, &body(7, "1.0.1")).await;
    assert_eq!(
        (s, err(j.clone())),
        (StatusCode::CONFLICT, "branch_exists".into())
    );
    assert!(
        j["message"].as_str().unwrap().contains("delete the branch")
            || j["message"].as_str().unwrap().contains("delete it")
    );
    *r.fake.existing.lock().unwrap() = None;
    assert_eq!(r.fake.count("open_bump"), 0, "nothing was written");
    assert_eq!(r.rows(), 0);
    let audit = r.audit();
    assert!(audit.iter().all(|a| a.0 == "refused"));
    assert_eq!(audit.len(), 13, "an audit row for every answer");
}

#[tokio::test]
async fn a_bump_that_is_open_blocks_another_of_the_service() {
    let r = Rig::opened("bump_open_blocks").await;
    // The fake still reports the file at 1.0.0, so 1.1.0 is offered.
    let (s, j) = refused(&r, &body(2, "1.1.0")).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(
        (j["error"].as_str(), j["pr_number"].as_u64()),
        (Some("bump_open"), Some(12))
    );
    assert_eq!(r.fake.count("open_bump"), 1);
    // Another service is not blocked by it.
    // After a merge the service is free.
    *r.fake.pull.lock().unwrap() = Ok(pull_state(&bump_commit(), false, true));
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.row(1).0, "merged");
    assert_eq!(r.post(&body(2, "1.1.0")).await.status, StatusCode::CREATED);
}

#[tokio::test]
async fn the_write_token_window_is_shared_and_five_a_minute() {
    let r = Rig::new("bump_limit").await;
    *r.fake.open.lock().unwrap() = Err(BumpError {
        step: BumpStep::Token,
        status: Some(403),
        kind: BumpFailure::AppCannotBump,
        bump_commit: None,
        branch_left: false,
    });
    for n in 1..=5 {
        assert_eq!(
            r.post(&body(n, "1.0.1")).await.status,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    let (s, j) = refused(&r, &body(6, "1.0.1")).await;
    assert_eq!(
        (s, j["error"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited"))
    );
    assert_eq!(r.fake.count("open_bump"), 5);
}

fn failure(step: BumpStep, kind: BumpFailure, left: bool, commit: bool) -> BumpError {
    BumpError {
        step,
        status: Some(422),
        kind,
        bump_commit: commit.then(bump_commit),
        branch_left: left,
    }
}

#[tokio::test]
async fn each_failed_step_has_its_fixed_answer_row_and_audit_and_a_repeat_replays_it() {
    use BumpFailure as F;
    use BumpStep as S;
    let cases = [
        (
            S::Token,
            F::AppCannotBump,
            false,
            false,
            503,
            "app_cannot_bump",
        ),
        (
            S::TokenScope,
            F::TokenTooWide,
            false,
            false,
            502,
            "token_refused",
        ),
        (
            S::Token,
            F::Unavailable,
            false,
            false,
            502,
            "github_unavailable",
        ),
        (S::Tree, F::Refused, false, false, 502, "bump_refused"),
        (
            S::Commit,
            F::NotVerified,
            false,
            false,
            502,
            "commit_not_verified",
        ),
        (
            S::Branch,
            F::BranchExists,
            false,
            true,
            409,
            "branch_exists",
        ),
        (
            S::Branch,
            F::BranchRefused { ruleset: true },
            false,
            true,
            502,
            "branch_refused",
        ),
        (S::Branch, F::BranchUnknown, true, true, 502, "bump_unknown"),
        (S::Compare, F::Mismatch, true, true, 502, "bump_mismatch"),
        (S::Compare, F::Unknown, true, true, 502, "bump_unknown"),
        (S::Pull, F::PrRefused, true, true, 502, "pr_refused"),
        (S::Pull, F::Unknown, true, true, 502, "bump_unknown"),
    ];
    let r = Rig::new("bump_failures").await;
    for (i, (step, kind, left, commit, status, name)) in cases.into_iter().enumerate() {
        r.clock.advance(MIN / 2);
        let n = u32::try_from(i).unwrap() + 1;
        *r.fake.open.lock().unwrap() = Err(failure(step, kind, left, commit));
        let res = r.post(&body(n, "1.0.1")).await;
        let j = res.json();
        assert_eq!(
            (res.status.as_u16(), j["error"].as_str()),
            (status, Some(name)),
            "{name}"
        );
        assert_eq!(j["step"], step.name());
        assert_eq!(j["branch_left"], left);
        if left || matches!(kind, F::BranchExists) {
            assert_eq!(j["branch"], "release-bump/v1.0.1");
        }
        let row = r.row(n);
        assert_eq!(
            (row.0.as_str(), row.2.as_deref()),
            ("failed", Some(step.name()))
        );
        assert_eq!(row.3, i64::from(left));
        // The same request id gets the same answer, with no second write.
        let writes = r.fake.count("open_bump");
        let again = r.post(&body(n, "1.0.1")).await;
        assert_eq!((again.status, again.json()), (res.status, j));
        assert_eq!(r.fake.count("open_bump"), writes);
        let audit = r.audit();
        let last = &audit[audit.len() - 2];
        assert_eq!(last.3["step"], step.name());
        assert_eq!(last.3["branch_left"], left);
        // No GitHub text, token or file content in the row.
        assert!(!last.3.to_string().contains("message"));
    }
}

#[tokio::test]
async fn a_panic_in_the_job_leaves_a_lost_row_that_says_the_branch_may_exist() {
    // A request whose task dies after the insert: simulated by a row left
    // `opening` across a restart.
    let r = Rig::new("bump_recover").await;
    r.conn()
        .execute(
            "INSERT INTO bumps (request_id, service, version, commit_id, branch, state, \
             created_at_ms, updated_at_ms) VALUES (?1, 'svc', '1.0.1', ?2, 'release-bump/v1.0.1', \
             'opening', 1, 1)",
            rusqlite::params![rid(1), head()],
        )
        .unwrap();
    let r2 = r.reopen();
    let row = r2.row(1);
    assert_eq!((row.0.as_str(), row.3), ("lost", 1));
    let res = r2.post(&body(1, "1.0.1")).await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    assert_eq!(res.json()["error"], "bump_unknown");
    assert_eq!(res.json()["branch_left"], true);
    assert!(res.json()["message"].as_str().unwrap().contains("branch"));
    assert_eq!(res.json()["step"], "unknown");
    assert_eq!(r2.fake.count("open_bump"), 0);
    // And the service is free again.
    assert_eq!(r2.post(&body(2, "1.0.1")).await.status, StatusCode::CREATED);
}

#[tokio::test]
async fn the_unknown_answer_carries_a_step() {
    let r = Rig::new("bump_unknown_step").await;
    *r.fake.panic_open.lock().unwrap() = true;
    let res = r.post(&body(1, "1.0.1")).await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    let j = res.json();
    assert_eq!(
        (
            j["error"].as_str(),
            j["branch_left"].as_bool(),
            j["step"].as_str()
        ),
        (Some("bump_unknown"), Some(true), Some("unknown"))
    );
    let row = r.row(1);
    assert_eq!((row.0.as_str(), row.2), ("lost", None));
    // A replay gives the stored body, with its step.
    let again = r.post(&body(1, "1.0.1")).await;
    assert_eq!(again.status, StatusCode::BAD_GATEWAY);
    assert_eq!(again.json()["step"], "unknown");
    assert_eq!(again.json()["error"], "bump_unknown");
}

// ---- the preview ----

#[tokio::test]
async fn the_preview_has_a_bump_object_and_the_file_proposal() {
    let r = Rig::new("bump_preview").await;
    let j = r.get("?service=svc").await.json();
    let b = &j["bump"];
    assert_eq!(
        b["files"],
        json!([{"path": "openapi.json", "kind": "openapi"}])
    );
    assert_eq!(b["from"], "1.0.0");
    assert_eq!(
        b["offers"],
        json!({"patch": "1.0.1", "minor": "1.1.0", "major": "2.0.0"})
    );
    assert_eq!(b["can_ask"], true);
    assert!(b["refusal"].is_null() && b["latest"].is_null());
    assert_eq!(r.fake.count("bump_file_at"), 1);
    assert!(j["proposals"].get("file").is_none());
    // A bump file that cannot be edited.
    *r.fake.bump_file.lock().unwrap() = FileAt::Missing;
    let j = r.get("?service=svc&fresh=1").await.json();
    assert_eq!(j["bump"]["can_ask"], false);
    assert_eq!(j["bump"]["refusal"], "bump_file");
    assert!(j["bump"]["message"].as_str().unwrap().len() > 10);
    // A version file that cannot be edited comes first.
    *r.fake.file.lock().unwrap() = FileAt::Found(b"nothing".to_vec());
    let j = r.get("?service=svc&fresh=1").await.json();
    assert_eq!(j["bump"]["refusal"], "version");
    *r.fake.file.lock().unwrap() = cargo("1.0.0");
    *r.fake.bump_file.lock().unwrap() = openapi("1.0.0");
    // A service with no bump files reads none.
    let before = r.fake.count("bump_file_at");
    let p = r.get("?service=plain").await.json();
    assert_eq!(p["bump"]["files"], json!([]));
    assert_eq!(p["bump"]["can_ask"], true);
    assert_eq!(r.fake.count("bump_file_at"), before);
    // The version file is ahead of the tag: offers start from it, and its own
    // tag is proposed too when it is not one of the three.
    *r.fake.file.lock().unwrap() = cargo("1.2.0");
    *r.fake.bump_file.lock().unwrap() = openapi("1.2.0");
    let j = r.get("?service=svc&fresh=1").await.json();
    assert_eq!(j["bump"]["from"], "1.2.0");
    assert_eq!(j["bump"]["offers"]["patch"], "1.2.1");
    assert_eq!(j["proposals"]["file"], "v1.2.0");
    assert_eq!(j["results"].as_array().unwrap().len(), 4);
    assert_eq!(j["results"][3]["version"], "v1.2.0");
    // One of the three is not added twice.
    *r.fake.file.lock().unwrap() = cargo("1.1.0");
    let j = r.get("?service=svc&fresh=1").await.json();
    assert!(j["proposals"].get("file").is_none());
    assert_eq!(j["results"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn the_preview_shows_the_latest_bump_and_follows_the_table() {
    let r = Rig::opened("bump_preview_row").await;
    let j = r.get("?service=svc").await.json();
    assert_eq!(j["bump"]["refusal"], "bump_open");
    assert_eq!(j["bump"]["can_ask"], false);
    let l = &j["bump"]["latest"];
    assert_eq!(
        (
            l["version"].as_str(),
            l["branch"].as_str(),
            l["state"].as_str(),
            l["pr_number"].as_u64(),
            l["branch_left"].as_bool()
        ),
        (
            Some("1.0.1"),
            Some("release-bump/v1.0.1"),
            Some("open"),
            Some(12),
            Some(false)
        )
    );
    assert!(l["checks"].is_null());
    // The follower's change empties the cache.
    r.hub.release.bump_pass(r.now()).await;
    let j = r.get("?service=svc").await.json();
    assert_eq!(j["bump"]["latest"]["checks"], "passing");
    assert_eq!(j["bump"]["latest"]["head_changed"], false);
}

// ---- the follower ----

#[tokio::test]
async fn with_no_open_row_the_follower_makes_no_call() {
    let r = Rig::new("bump_idle").await;
    r.hub.release.bump_pass(r.now()).await;
    assert!(r.fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_follower_judges_the_checks_with_no_required_names() {
    let r = Rig::opened("bump_checks_follow").await;
    let set = |runs: Vec<CheckRun>, statuses: Vec<CommitStatus>| {
        *r.fake.runs.lock().unwrap() = runs;
        *r.fake.statuses.lock().unwrap() = statuses;
    };
    let status = |state| CommitStatus {
        context: "ci/x".into(),
        state,
        updated_at: "t".into(),
    };
    let cases: Vec<(Vec<CheckRun>, Vec<CommitStatus>, &str)> = vec![
        // The service requires `check`; a pull request has other names only.
        (
            vec![run("build", "completed", Some("success"))],
            vec![],
            "passing",
        ),
        (
            vec![
                run("Test (windows-latest)", "completed", Some("success")),
                run("Release", "completed", Some("skipped")),
            ],
            vec![],
            "passing",
        ),
        (
            vec![
                run("build", "completed", Some("success")),
                run("web", "in_progress", None),
            ],
            vec![],
            "pending",
        ),
        (vec![], vec![], "pending"),
        (
            vec![
                run("build", "completed", Some("failure")),
                run("web", "in_progress", None),
            ],
            vec![],
            "failing",
        ),
        (
            vec![run("build", "completed", Some("success"))],
            vec![status(StatusState::Failure)],
            "failing",
        ),
        (
            vec![run("build", "completed", Some("success"))],
            vec![status(StatusState::Pending)],
            "pending",
        ),
        (
            vec![run("build", "completed", Some("success"))],
            vec![status(StatusState::Success)],
            "passing",
        ),
    ];
    for (runs, statuses, want) in cases {
        set(runs, statuses);
        r.hub.release.bump_pass(r.now()).await;
        assert_eq!(r.row(1).4.as_deref(), Some(want));
        assert_eq!(r.row(1).0, "open");
    }
}

#[tokio::test]
async fn the_follower_reads_the_checks_at_the_head_the_pull_request_has() {
    let r = Rig::opened("bump_head_moves").await;
    let moved = "f7".repeat(32);
    *r.fake.pull.lock().unwrap() = Ok(pull_state(&moved, true, false));
    r.hub.release.bump_pass(r.now()).await;
    let row = r.row(1);
    assert_eq!((row.0.as_str(), row.5), ("open", 1));
    assert_eq!(r.fake.checked_at.lock().unwrap().last(), Some(&moved));
    let j = r.get("?service=svc").await.json();
    assert_eq!(j["bump"]["latest"]["head_changed"], true);
}

#[tokio::test]
async fn merged_and_closed_end_the_row_and_it_is_never_read_again() {
    for (name, open, merged, want) in [
        ("bump_merged", false, true, "merged"),
        ("bump_closed", false, false, "closed"),
    ] {
        let r = Rig::opened(name).await;
        *r.fake.pull.lock().unwrap() = Ok(pull_state(&bump_commit(), open, merged));
        r.hub.release.bump_pass(r.now()).await;
        assert_eq!(r.row(1).0, want);
        assert_eq!(r.fake.count("check_runs"), 0, "no checks for a final row");
        let pulls = r.fake.count("pull");
        r.hub.release.bump_pass(r.now()).await;
        assert_eq!(r.fake.count("pull"), pulls);
        let j = r.get("?service=svc").await.json();
        assert_eq!(j["bump"]["latest"]["state"], want);
        assert_eq!(j["bump"]["can_ask"], true);
    }
}

#[tokio::test]
async fn three_refused_reads_or_thirty_five_days_make_a_row_lost() {
    let r = Rig::opened("bump_lost").await;
    *r.fake.pull.lock().unwrap() = Err(SourceError::Unavailable("down".into()));
    r.hub.release.bump_pass(r.now()).await;
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.row(1).0, "open");
    // A good read in between clears the count.
    *r.fake.pull.lock().unwrap() = Ok(pull_state(&bump_commit(), true, false));
    r.hub.release.bump_pass(r.now()).await;
    *r.fake.pull.lock().unwrap() = Err(SourceError::Unavailable("down".into()));
    r.hub.release.bump_pass(r.now()).await;
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.row(1).0, "open");
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.row(1).0, "lost");

    let r = Rig::opened("bump_old").await;
    r.clock.advance(36 * DAY);
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.row(1).0, "lost");
    assert_eq!(r.fake.count("pull"), 0);
}

#[tokio::test]
async fn a_rate_limit_pauses_the_pass() {
    let r = Rig::opened("bump_paused").await;
    *r.fake.pull.lock().unwrap() = Err(SourceError::RateLimited {
        retry_after: Some(std::time::Duration::from_secs(120)),
    });
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.fake.count("pull"), 1);
    assert_eq!(r.row(1).0, "open");
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.fake.count("pull"), 1, "paused");
    *r.fake.pull.lock().unwrap() = Ok(pull_state(&bump_commit(), false, true));
    r.clock.advance(3 * MIN);
    r.hub.release.bump_pass(r.now()).await;
    assert_eq!(r.row(1).0, "merged");
}

// ---- the reads of the fixture fake ----

#[tokio::test]
async fn the_fixture_fake_answers_the_four_reads() {
    use hub::sources::fake::FakeGitHub;
    use hub::sources::github::ReleaseReads;
    let g = FakeGitHub::from_fixtures();
    let repo = "NinjaGoldfinch/riot-proxy";
    let t = g.commit_tree(repo, &head()).await.unwrap();
    assert_eq!(t.tree, "d4".repeat(32));
    let b = g
        .branch_ref(repo, "release-bump/v0.2.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b.sha, "e5".repeat(32));
    assert!(
        g.branch_ref(repo, "release-bump/v9.9.9")
            .await
            .unwrap()
            .is_none()
    );
    let open = g.pull(repo, 7).await.unwrap();
    assert!(open.open && !open.merged);
    assert_eq!(
        (open.head_ref.as_str(), open.base_ref.as_str()),
        ("release-bump/v0.2.0", "main")
    );
    let merged = g.pull(repo, 8).await.unwrap();
    assert!(!merged.open && merged.merged);
    assert!(g.pull(repo, 99).await.is_err());
    assert!(g.commit_tree(repo, "main").await.is_err());
}
