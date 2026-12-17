//! The release handlers and follower (P3-03) over a scripted GitHub: the
//! preview, `POST /api/releases`, the audit rows and the notes follower. No
//! network and no real key.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use common::{
    DAY, FakeRandom, SETUP_CODE, TestClock, auth_config_text, config_text, get_as, post_as,
    sha256_hex, sign_in, test_dir,
};
use hub::config::Config;
use hub::release::{Backend, Fut};
use hub::secrets::{RELEASE_SIGNING_KEY_VAR, SETUP_CODE_VAR, Secrets};
use hub::signing::SignedTag;
use hub::sources::SourceError;
use hub::sources::github::{
    BranchHead, CheckRun, CommitLine, CommitStatus, CommitsSince, CompareStatus, Comparison,
    FileAt, GhRelease, RefStatuses, StatusState, Tag, TagRef, WorkflowRun,
};
use hub::sources::github_rest::{
    DispatchError, DispatchRequest, DispatchedRun, RunInfo, TagMade, WriteError, dispatch_body,
};
use serde_json::{Value, json};

const T0: u64 = 1_797_411_600_000;
const MIN: u64 = 60_000;
const KEY_FILE: &[u8] = include_bytes!("keys/throwaway-ed25519-openssh");
const SERVICES: &str = "\n[release_signing]\ntagger_name = \"ninja-admin-hub\"\ntagger_email = \"tagger@example.com\"\n\
\n[[service]]\nname = \"svc\"\nrepo = \"NinjaGoldfinch/svc\"\nrelease = { required_checks = [\"check\"] }\n\
\n[[service]]\nname = \"norel\"\nrepo = \"NinjaGoldfinch/norel\"\n";
const NOTES_MARK: &str = "marker-notes-text-0001";

fn head() -> String {
    "a1".repeat(32)
}

fn rid(n: u32) -> String {
    format!("req-{n:016}")
}

fn cargo(version: &str) -> FileAt {
    FileAt::Found(format!("[package]\nname = \"x\"\nversion = \"{version}\"\n").into_bytes())
}

struct Fake {
    calls: Mutex<Vec<String>>,
    files: Mutex<Vec<(String, String, String)>>,
    tags: Mutex<Vec<Tag>>,
    compare: Mutex<Comparison>,
    runs: Mutex<Vec<CheckRun>>,
    statuses: Mutex<Option<RefStatuses>>,
    file: Mutex<Result<FileAt, SourceError>>,
    read_error: Mutex<bool>,
    tags_fail: Mutex<bool>,
    release: Mutex<Option<GhRelease>>,
    tag_ref: Mutex<Option<TagRef>>,
    create: Mutex<Result<TagMade, WriteError>>,
    patch: Mutex<Result<(), WriteError>>,
    patches: Mutex<Vec<(u64, String)>>,
    signed: Mutex<Vec<SignedTag>>,
    /// How long each read waits (zero: not at all), and what that showed.
    delay: Mutex<Duration>,
    events: Mutex<Vec<String>>,
    in_flight: Mutex<(usize, usize)>,
    /// The workflow, the ref and the exact body of each dispatch.
    dispatches: Mutex<Vec<(String, String, String)>>,
    dispatch_answer: Mutex<Result<DispatchedRun, DispatchError>>,
    run: Mutex<Result<RunInfo, SourceError>>,
    /// The run list the follow reads (P3-04), and whether that read fails.
    workflow_runs: Mutex<Vec<WorkflowRun>>,
    workflow_runs_fail: Mutex<bool>,
    /// The workflow file name of each run-list read.
    workflow_seen: Mutex<Vec<String>>,
}

impl Fake {
    fn new() -> Arc<Fake> {
        Arc::new(Fake {
            calls: Mutex::new(vec![]),
            files: Mutex::new(vec![]),
            tags: Mutex::new(vec![Tag {
                name: "v1.0.0".into(),
                sha: "b2".repeat(32),
            }]),
            compare: Mutex::new(Comparison {
                status: CompareStatus::Identical,
                ahead_by: 0,
                behind_by: 0,
            }),
            runs: Mutex::new(vec![CheckRun {
                name: "check".into(),
                status: "completed".into(),
                conclusion: Some("success".into()),
            }]),
            statuses: Mutex::new(None),
            file: Mutex::new(Ok(cargo("1.1.0"))),
            read_error: Mutex::new(false),
            tags_fail: Mutex::new(false),
            release: Mutex::new(None),
            tag_ref: Mutex::new(None),
            create: Mutex::new(Ok(TagMade {
                tag_object: "e5".repeat(32),
            })),
            patch: Mutex::new(Ok(())),
            patches: Mutex::new(vec![]),
            signed: Mutex::new(vec![]),
            delay: Mutex::new(Duration::ZERO),
            events: Mutex::new(vec![]),
            in_flight: Mutex::new((0, 0)),
            dispatches: Mutex::new(vec![]),
            dispatch_answer: Mutex::new(Ok(DispatchedRun { run_id: 7001 })),
            run: Mutex::new(Ok(RunInfo {
                status: "queued".into(),
                conclusion: None,
                head_sha: None,
            })),
            workflow_runs: Mutex::new(vec![]),
            workflow_runs_fail: Mutex::new(false),
            workflow_seen: Mutex::new(vec![]),
        })
    }
    fn log(&self, what: &str) {
        self.calls.lock().unwrap().push(what.to_string());
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn count(&self, name: &str) -> usize {
        self.calls().iter().filter(|c| c.as_str() == name).count()
    }
    fn read_ok(&self) -> Result<(), SourceError> {
        if *self.read_error.lock().unwrap() {
            Err(SourceError::Unavailable("down".into()))
        } else {
            Ok(())
        }
    }
}

fn ready<'a, T: Send + 'a>(v: T) -> Fut<'a, T> {
    Box::pin(async move { v })
}

impl Fake {
    /// A read's answer, after `delay`. With a delay, the start and the end are
    /// noted and the reads in flight at once are counted.
    fn read<'a, T: Send + 'a>(&'a self, name: &'static str, v: T) -> Fut<'a, T> {
        Box::pin(async move {
            let delay = *self.delay.lock().unwrap();
            if delay.is_zero() {
                return v;
            }
            self.events.lock().unwrap().push(format!("start {name}"));
            {
                let mut f = self.in_flight.lock().unwrap();
                f.0 += 1;
                f.1 = f.1.max(f.0);
            }
            tokio::time::sleep(delay).await;
            self.in_flight.lock().unwrap().0 -= 1;
            self.events.lock().unwrap().push(format!("end {name}"));
            v
        })
    }
    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

impl Backend for Fake {
    fn default_head<'a>(&'a self, _: &'a str) -> Fut<'a, Result<BranchHead, SourceError>> {
        self.log("default_head");
        self.read(
            "default_head",
            self.read_ok().map(|()| BranchHead {
                branch: "main".into(),
                commit: head(),
            }),
        )
    }
    fn tags<'a>(&'a self, _: &'a str) -> Fut<'a, Result<Vec<Tag>, SourceError>> {
        self.log("tags");
        let answer = if *self.tags_fail.lock().unwrap() {
            Err(SourceError::Unavailable("down".into()))
        } else {
            Ok(self.tags.lock().unwrap().clone())
        };
        self.read("tags", answer)
    }
    fn compare<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Comparison, SourceError>> {
        self.log("compare");
        self.read("compare", Ok(*self.compare.lock().unwrap()))
    }
    fn check_runs<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Vec<CheckRun>, SourceError>> {
        self.log("check_runs");
        self.read("check_runs", Ok(self.runs.lock().unwrap().clone()))
    }
    fn ref_statuses<'a>(
        &'a self,
        _: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<RefStatuses, SourceError>> {
        self.log("ref_statuses");
        let s = self
            .statuses
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(RefStatuses {
                sha: commit.to_string(),
                statuses: vec![],
            });
        self.read("ref_statuses", Ok(s))
    }
    fn file_at<'a>(
        &'a self,
        _: &'a str,
        path: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>> {
        self.log("file_at");
        self.files
            .lock()
            .unwrap()
            .push(("r".into(), path.into(), commit.into()));
        let answer = match &*self.file.lock().unwrap() {
            Ok(FileAt::Found(b)) => Ok(FileAt::Found(b.clone())),
            Ok(FileAt::Missing) => Ok(FileAt::Missing),
            Ok(FileAt::TooLarge) => Ok(FileAt::TooLarge),
            Err(e) => Err(e.clone()),
        };
        self.read("file_at", answer)
    }
    fn commits_since<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<CommitsSince, SourceError>> {
        self.log("commits_since");
        self.read(
            "commits_since",
            Ok(CommitsSince {
                total: 150,
                commits: vec![CommitLine {
                    sha: "c1".repeat(32),
                    title: "Add a thing".into(),
                }],
            }),
        )
    }
    fn release_by_tag<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Option<GhRelease>, SourceError>> {
        self.log("release_by_tag");
        ready(Ok(self.release.lock().unwrap().clone()))
    }
    fn workflow_runs<'a>(
        &'a self,
        _: &'a str,
        workflow: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Vec<WorkflowRun>, SourceError>> {
        self.log("workflow_runs");
        self.workflow_seen
            .lock()
            .unwrap()
            .push(workflow.to_string());
        if *self.workflow_runs_fail.lock().unwrap() {
            return ready(Err(SourceError::Unavailable("down".into())));
        }
        ready(Ok(self.workflow_runs.lock().unwrap().clone()))
    }
    fn tag_ref<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Option<TagRef>, SourceError>> {
        self.log("tag_ref");
        ready(Ok(self.tag_ref.lock().unwrap().clone()))
    }
    fn create_signed_tag<'a>(
        &'a self,
        _: &'a str,
        signed: &'a SignedTag,
    ) -> Fut<'a, Result<TagMade, WriteError>> {
        self.log("create_signed_tag");
        self.signed.lock().unwrap().push(signed.clone());
        ready(self.create.lock().unwrap().clone())
    }
    fn patch_release_body<'a>(
        &'a self,
        _: &'a str,
        id: u64,
        body: &'a str,
    ) -> Fut<'a, Result<(), WriteError>> {
        self.log("patch_release_body");
        self.patches.lock().unwrap().push((id, body.to_string()));
        ready(self.patch.lock().unwrap().clone())
    }
    fn run<'a>(&'a self, _: &'a str, _: u64) -> Fut<'a, Result<RunInfo, SourceError>> {
        self.log("run");
        ready(self.run.lock().unwrap().clone())
    }
    fn dispatch<'a>(
        &'a self,
        req: &'a DispatchRequest<'a>,
    ) -> Fut<'a, Result<DispatchedRun, DispatchError>> {
        self.log("dispatch");
        self.dispatches.lock().unwrap().push((
            req.workflow.to_string(),
            req.git_ref.to_string(),
            dispatch_body(req).unwrap(),
        ));
        ready(*self.dispatch_answer.lock().unwrap())
    }
    // The bump reads and writes are tested in `tests/bump.rs`.
    fn bump_file_at<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>> {
        ready(Ok(FileAt::Missing))
    }
    fn commit_tree<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<hub::sources::github::CommitTree, SourceError>> {
        ready(Err(SourceError::Unavailable("not used".into())))
    }
    fn branch_ref<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> Fut<'a, Result<Option<hub::sources::github::BranchRef>, SourceError>> {
        ready(Ok(None))
    }
    fn pull<'a>(
        &'a self,
        _: &'a str,
        _: u64,
    ) -> Fut<'a, Result<hub::sources::github::PullState, SourceError>> {
        ready(Err(SourceError::Unavailable("not used".into())))
    }
    fn open_bump<'a>(
        &'a self,
        _: &'a hub::sources::github_rest::BumpWrite<'a>,
    ) -> Fut<'a, Result<hub::sources::github_rest::BumpOpened, hub::sources::github_rest::BumpError>>
    {
        panic!("a bump is not opened in this test file")
    }
}

struct Rig {
    hub: hub::Hub,
    clock: Arc<TestClock>,
    fake: Arc<Fake>,
    cookie: String,
    path: std::path::PathBuf,
}

fn secrets(with_key: bool) -> Secrets {
    Secrets::from_lookup(|k| {
        if k == SETUP_CODE_VAR {
            Some(sha256_hex(SETUP_CODE))
        } else if k == RELEASE_SIGNING_KEY_VAR && with_key {
            Some(hub::base64::encode_std(KEY_FILE))
        } else {
            None
        }
    })
    .unwrap()
}

fn start(
    path: &std::path::Path,
    clock: &Arc<TestClock>,
    fake: &Arc<Fake>,
    with_key: bool,
    services: &str,
) -> hub::Hub {
    let text = config_text(path) + &auth_config_text() + services;
    let config = Config::parse(&text, "t").unwrap();
    let b: Arc<dyn Backend> = fake.clone();
    hub::startup_with_backends(
        &config,
        &secrets(with_key),
        clock.clone(),
        FakeRandom::new(),
        None,
        Some(b),
    )
    .unwrap()
}

impl Rig {
    async fn new(name: &str) -> Rig {
        Rig::with(name, true, SERVICES).await
    }
    async fn with(name: &str, with_key: bool, services: &str) -> Rig {
        let path = test_dir(name).join("hub.sqlite3");
        let clock = TestClock::new(T0);
        let fake = Fake::new();
        let hub = start(&path, &clock, &fake, with_key, services);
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
            hub: start(&self.path, &self.clock, &fake, true, SERVICES),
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
        post_as(&self.hub.public, "/api/releases", Some(&self.cookie), body).await
    }
    fn conn(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.path).unwrap()
    }
    fn rows(&self) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM releases", [], |r| r.get(0))
            .unwrap()
    }
    fn state(&self, n: u32) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT state FROM releases WHERE request_id = ?1",
                [rid(n)],
                |r| r.get(0),
            )
            .ok()
    }
    fn notes_state(&self, n: u32) -> String {
        self.conn()
            .query_row(
                "SELECT notes_state FROM releases WHERE request_id = ?1",
                [rid(n)],
                |r| r.get(0),
            )
            .unwrap()
    }
    fn audit(&self) -> Vec<(String, String, Option<String>, i64, Value)> {
        let c = self.conn();
        let mut stmt = c
            .prepare("SELECT action, outcome, reason, status, summary FROM audit WHERE action = 'release' ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| {
            let s: String = r.get(4)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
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
}

fn body(n: u32, version: &str) -> Value {
    json!({"service": "svc", "version": version, "commit": head(), "request_id": rid(n)})
}

// ---- the preview ----

#[tokio::test]
async fn the_preview_reads_and_returns_what_the_page_needs_and_audits_nothing() {
    let r = Rig::new("rel_preview").await;
    *r.fake.runs.lock().unwrap() = vec![
        CheckRun {
            name: "check".into(),
            status: "completed".into(),
            conclusion: Some("success".into()),
        },
        CheckRun {
            name: "lint".into(),
            status: "completed".into(),
            conclusion: Some("failure".into()),
        },
        CheckRun {
            name: "é".repeat(150),
            status: "in_progress".into(),
            conclusion: None,
        },
    ];
    *r.fake.statuses.lock().unwrap() = Some(RefStatuses {
        sha: head(),
        statuses: vec![CommitStatus {
            context: "ci/x".into(),
            state: StatusState::Pending,
            updated_at: "t".into(),
        }],
    });
    let res = r.get("?service=svc").await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.headers.get("cache-control").unwrap(), "no-store");
    let v = res.json();
    assert_eq!(v["service"], "svc");
    assert_eq!(v["default_branch"], "main");
    assert_eq!(v["commit"], head());
    assert_eq!(v["latest_stable"], "v1.0.0");
    assert_eq!(v["signing_set"], true);
    assert_eq!(v["commits_total"], 150);
    assert_eq!(v["commits_cut"], true);
    assert_eq!(v["commits"][0]["title"], "Add a thing");
    assert_eq!(
        v["proposals"],
        json!({"patch": "v1.0.1", "minor": "v1.1.0", "major": "v2.0.0"})
    );
    assert_eq!(v["version_file"]["value"], "1.1.0");
    assert_eq!(v["version_file"]["refusal"], Value::Null);
    let green = v["checks"]["not_green"].as_array().unwrap();
    assert_eq!(green.len(), 3);
    assert_eq!(
        green[0],
        json!({"name": "lint", "kind": "check_run", "state": "failed"})
    );
    assert_eq!(green[1]["name"].as_str().unwrap().chars().count(), 100);
    assert_eq!(
        green[2],
        json!({"name": "ci/x", "kind": "status", "state": "pending"})
    );
    let outcomes: Vec<(&str, &str)> = v["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                x["version"].as_str().unwrap(),
                x["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(outcomes[0].0, "v1.0.1");
    // Checks are red or pending, so the rules refuse first.
    assert_eq!(outcomes[0].1, "checks_failed");
    assert!(r.audit().is_empty());
    for c in r.fake.calls() {
        assert!(!c.contains("create") && !c.contains("patch"), "{c}");
    }
}

#[tokio::test]
async fn the_preview_for_one_version_says_allowed_or_the_version_file_refusal() {
    let r = Rig::new("rel_preview_one").await;
    let v = r.get("?service=svc&version=v1.1.0").await.json();
    assert_eq!(v["results"].as_array().unwrap().len(), 1);
    assert_eq!(v["results"][0]["outcome"], "allowed");
    assert_eq!(v["results"][0]["file_matches"], true);
    let v = r.get("?service=svc&version=v1.0.1").await.json();
    assert_eq!(v["results"][0]["outcome"], "version_mismatch");
    *r.fake.file.lock().unwrap() = Ok(FileAt::Missing);
    let v = r.get("?service=svc&version=v1.1.0&fresh=1").await.json();
    assert_eq!(v["results"][0]["outcome"], "version_file_missing");
    assert_eq!(v["version_file"]["refusal"], "version_file_missing");
    assert_eq!(v["version_file"]["value"], Value::Null);
    *r.fake.file.lock().unwrap() = Ok(cargo(&"9".repeat(80)));
    let v = r.get("?service=svc&fresh=1").await.json();
    assert_eq!(v["version_file"]["value"].as_str().unwrap().len(), 64);
    assert_eq!(v["version_file"]["value_cut"], true);
    r.fake.tags.lock().unwrap().clear();
    let v = r.get("?service=svc&fresh=1").await.json();
    assert_eq!(v["latest_stable"], Value::Null);
    assert_eq!(v["commits"], Value::Null);
    assert_eq!(v["proposals"]["patch"], "v0.0.1");
}

#[tokio::test]
async fn the_preview_refuses_bad_queries_and_unknown_services() {
    let r = Rig::new("rel_preview_bad").await;
    for q in [
        "",
        "?",
        "?version=v1.0.0",
        "?service=svc&x=1",
        "?service=svc&version=v1%2E0",
        "?service=svc&version=",
        &format!("?service=svc&version={}", "a".repeat(65)),
        "?service=svc&service=svc",
        "?service=sv%20c",
    ] {
        assert_eq!(r.get(q).await.status, StatusCode::BAD_REQUEST, "{q}");
    }
    assert_eq!(r.get("?service=nope").await.status, StatusCode::NOT_FOUND);
    let res = r.get("?service=norel").await;
    assert_eq!(
        (res.status, res.json()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "no_release"})
        )
    );
    *r.fake.read_error.lock().unwrap() = true;
    assert_eq!(r.get("?service=svc").await.status, StatusCode::BAD_GATEWAY);
    let res = get_as(&r.hub.public, "/api/releases?service=svc", None).await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_preview_is_limited_to_thirty_a_minute() {
    let r = Rig::new("rel_preview_limit").await;
    for _ in 0..30 {
        assert_eq!(r.get("?service=svc&fresh=1").await.status, StatusCode::OK);
    }
    assert_eq!(
        r.get("?service=svc&fresh=1").await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    r.clock.advance(MIN);
    assert_eq!(r.get("?service=svc&fresh=1").await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_preview_reads_in_two_rounds() {
    let r = Rig::new("rel_preview_rounds").await;
    *r.fake.delay.lock().unwrap() = Duration::from_millis(50);
    assert_eq!(r.get("?service=svc").await.status, StatusCode::OK);
    let ev = r.fake.events();
    let at = |e: &str| ev.iter().position(|x| x == e).unwrap();
    // Round one: the head and the tags together.
    assert!(at("start tags") < at("end default_head"));
    assert!(at("start default_head") < at("end tags"));
    // Round two: five reads at once, none before the head was read.
    let round2 = [
        "compare",
        "check_runs",
        "ref_statuses",
        "file_at",
        "commits_since",
    ];
    for n in round2 {
        assert!(at(&format!("start {n}")) > at("end default_head"), "{n}");
        assert!(at(&format!("start {n}")) > at("end tags"), "{n}");
        for m in round2 {
            assert!(
                at(&format!("start {n}")) < at(&format!("end {m}")),
                "{n} {m}"
            );
        }
    }
    assert_eq!(r.fake.in_flight.lock().unwrap().1, 5);

    // The time: seven reads of 200 ms took about 1400 ms one after another.
    let r = Rig::new("rel_preview_rounds_time").await;
    *r.fake.delay.lock().unwrap() = Duration::from_millis(200);
    let start = std::time::Instant::now();
    assert_eq!(r.get("?service=svc").await.status, StatusCode::OK);
    let took = start.elapsed();
    eprintln!("preview with 200 ms reads: {took:?}");
    assert!(took < Duration::from_millis(1000), "{took:?}");
}

#[tokio::test]
async fn a_cached_preview_makes_no_read_and_is_not_counted() {
    let r = Rig::new("rel_preview_cached").await;
    let first = r.get("?service=svc").await.json();
    let calls = r.fake.calls();
    for _ in 0..40 {
        let res = r.get("?service=svc").await;
        assert_eq!(res.status, StatusCode::OK);
        assert_eq!(res.json(), first);
    }
    assert_eq!(r.fake.calls(), calls);
    // Only the first read took a slot: 29 more fresh reads, then the limit.
    for _ in 0..29 {
        assert_eq!(r.get("?service=svc&fresh=1").await.status, StatusCode::OK);
    }
    assert_eq!(
        r.get("?service=svc&fresh=1").await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn fresh_skips_the_cache_and_the_cache_ends_after_ten_seconds() {
    let r = Rig::new("rel_preview_fresh").await;
    r.get("?service=svc").await;
    assert_eq!(r.fake.count("default_head"), 1);
    r.get("?service=svc").await;
    assert_eq!(r.fake.count("default_head"), 1);
    r.get("?service=svc&fresh=1").await;
    assert_eq!(r.fake.count("default_head"), 2);
    r.get("?service=svc&version=v1.1.0").await;
    assert_eq!(r.fake.count("default_head"), 3);
    r.get("?service=svc&version=v1.1.0").await;
    assert_eq!(r.fake.count("default_head"), 3);
    r.clock.advance(hub::release::PREVIEW_CACHE_MS - 1);
    r.get("?service=svc").await;
    assert_eq!(r.fake.count("default_head"), 3);
    r.clock.advance(1);
    r.get("?service=svc").await;
    assert_eq!(r.fake.count("default_head"), 4);
}

#[tokio::test]
async fn a_post_empties_the_service_cache() {
    let r = Rig::new("rel_preview_post").await;
    let v = r.get("?service=svc").await.json();
    assert_eq!(v["latest_request"], Value::Null);
    assert_eq!(r.post(&body(1, "v1.1.0")).await.status, StatusCode::CREATED);
    let before = r.fake.count("default_head");
    let v = r.get("?service=svc").await.json();
    assert_eq!(r.fake.count("default_head"), before + 1);
    assert_eq!(v["latest_request"]["tag"], "v1.1.0");
}

#[tokio::test]
async fn a_change_in_the_latest_request_empties_the_cache() {
    let r = unsure("rel_preview_change").await;
    let v = r.get("?service=svc").await.json();
    assert_eq!(v["latest_request"]["state"], "unconfirmed");
    let reads = r.fake.count("default_head");
    r.get("?service=svc").await;
    assert_eq!(r.fake.count("default_head"), reads);
    *r.fake.tag_ref.lock().unwrap() = Some(TagRef {
        sha: "e5".repeat(32),
        kind: "tag".into(),
    });
    r.hub.release.pass(r.now()).await;
    let v = r.get("?service=svc").await.json();
    assert_eq!(r.fake.count("default_head"), reads + 1);
    assert_ne!(v["latest_request"]["state"], "unconfirmed");
}

#[tokio::test]
async fn an_error_is_never_cached() {
    let r = Rig::new("rel_preview_error").await;
    *r.fake.read_error.lock().unwrap() = true;
    assert_eq!(r.get("?service=svc").await.status, StatusCode::BAD_GATEWAY);
    *r.fake.read_error.lock().unwrap() = false;
    let before = r.fake.count("default_head");
    assert_eq!(r.get("?service=svc").await.status, StatusCode::OK);
    assert_eq!(r.fake.count("default_head"), before + 1);
}

#[tokio::test]
async fn the_preview_takes_only_fresh_one_once() {
    let r = Rig::new("rel_preview_fresh_bad").await;
    for q in [
        "?service=svc&fresh=0",
        "?service=svc&fresh=",
        "?service=svc&fresh=1&fresh=1",
        "?service=svc&fresh=true",
    ] {
        assert_eq!(r.get(q).await.status, StatusCode::BAD_REQUEST, "{q}");
    }
    assert_eq!(r.get("?service=svc&fresh=1").await.status, StatusCode::OK);
}

// ---- the tag ----

#[tokio::test]
async fn a_release_reads_checks_signs_and_records_one_audit_row() {
    let r = Rig::new("rel_ok").await;
    let res = r.post(&body(1, "v1.1.0")).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    assert_eq!(
        res.json(),
        json!({
            "request_id": rid(1), "service": "svc", "tag": "v1.1.0", "commit": head(),
            "state": "tagged", "tag_url": "https://github.com/NinjaGoldfinch/svc/releases/tag/v1.1.0",
        })
    );
    assert_eq!(r.state(1).as_deref(), Some("tagged"));
    // The order: reads, then the file at the commit the rules passed, then the tag.
    let calls = r.fake.calls();
    let at = |n: &str| calls.iter().position(|c| c == n).unwrap();
    assert!(at("compare") < at("file_at") && at("file_at") < at("create_signed_tag"));
    assert_eq!(r.fake.files.lock().unwrap()[0].1, "Cargo.toml");
    assert_eq!(r.fake.files.lock().unwrap()[0].2, head());
    let signed = r.fake.signed.lock().unwrap();
    assert_eq!(
        (signed[0].tag(), signed[0].commit()),
        ("v1.1.0", head().as_str())
    );
    let rows = r.audit();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].1.as_str(), rows[0].3), ("allowed", 201));
    assert_eq!(rows[0].4["service"], "svc");
    assert_eq!(rows[0].4["tag"], "v1.1.0");
    assert_eq!(rows[0].4["commit"], head());
}

#[tokio::test]
async fn a_release_needs_a_fresh_step_up() {
    let r = Rig::new("rel_stepup").await;
    r.clock.advance(11 * MIN);
    let res = r.post(&body(1, "v1.1.0")).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.text(), r#"{"error":"step_up_required"}"#);
    assert_eq!(r.fake.count("create_signed_tag"), 0);
    assert!(r.fake.calls().is_empty());
    assert_eq!(r.rows(), 0);
    assert_eq!(r.audit()[0].2.as_deref(), Some("step_up_required"));
}

#[tokio::test]
async fn a_bad_body_is_refused_before_anything_else() {
    let r = Rig::new("rel_body").await;
    let mut cases = vec![
        json!({"service": "svc", "version": "v1.1.0", "request_id": rid(1)}),
        json!({"service": "svc", "version": "v1.1.0", "commit": "main", "request_id": rid(1)}),
        json!({"service": "svc", "version": "v1.1.0", "commit": "A".repeat(40), "request_id": rid(1)}),
        json!({"service": "svc", "version": "v1.1.0", "commit": head(), "request_id": "short"}),
    ];
    let mut extra = body(1, "v1.1.0");
    extra["force"] = json!(true);
    cases.push(extra);
    for c in cases {
        let res = r.post(&c).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{c}");
    }
    assert!(r.fake.calls().is_empty());
    assert_eq!(r.rows(), 0);
}

#[tokio::test]
async fn no_key_or_no_tagger_answers_signing_not_set_and_a_service_with_no_table_cannot_be_released()
 {
    let r = Rig::with("rel_nokey", false, SERVICES).await;
    let res = r.post(&body(1, "v1.1.0")).await;
    assert_eq!(
        (res.status, res.json()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "signing_not_set"})
        )
    );
    assert_eq!(r.audit()[0].1, "refused");
    assert!(r.fake.calls().is_empty());
    let r = Rig::with(
        "rel_notagger",
        true,
        "\n[[service]]\nname = \"svc\"\nrepo = \"NinjaGoldfinch/svc\"\nrelease = {}\n",
    )
    .await;
    assert_eq!(
        r.post(&body(1, "v1.1.0")).await.json()["error"],
        "signing_not_set"
    );
    assert_eq!(r.get("?service=svc").await.json()["signing_set"], false);
    let r = Rig::new("rel_norel").await;
    let mut b = body(1, "v1.1.0");
    b["service"] = json!("norel");
    let res = r.post(&b).await;
    assert_eq!(
        (res.status, res.json()["error"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("no_release"))
    );
    b["service"] = json!("nope");
    assert_eq!(r.post(&b).await.json()["error"], "unknown_service");
    assert!(r.fake.calls().is_empty());
}

#[tokio::test]
async fn each_failed_check_asks_for_no_token_and_stores_no_row() {
    let r = Rig::new("rel_checks").await;
    let refuse = |status: StatusCode, name: &str, res: common::Reply| {
        assert_eq!(res.status, status, "{name}: {}", res.text());
        assert_eq!(res.json()["error"], name);
    };
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "version",
        r.post(&body(1, "1.1.0")).await,
    );
    refuse(
        StatusCode::CONFLICT,
        "tag_exists",
        r.post(&body(2, "v1.0.0")).await,
    );
    refuse(
        StatusCode::CONFLICT,
        "not_higher",
        r.post(&body(3, "v0.9.0")).await,
    );
    *r.fake.compare.lock().unwrap() = Comparison {
        status: CompareStatus::Diverged,
        ahead_by: 1,
        behind_by: 1,
    };
    refuse(
        StatusCode::CONFLICT,
        "not_on_default_branch",
        r.post(&body(4, "v1.1.0")).await,
    );
    *r.fake.compare.lock().unwrap() = Comparison {
        status: CompareStatus::Identical,
        ahead_by: 0,
        behind_by: 0,
    };
    *r.fake.statuses.lock().unwrap() = Some(RefStatuses {
        sha: "b2".repeat(32),
        statuses: vec![],
    });
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "commit",
        r.post(&body(5, "v1.1.0")).await,
    );
    *r.fake.statuses.lock().unwrap() = None;
    *r.fake.runs.lock().unwrap() = vec![CheckRun {
        name: "check".into(),
        status: "queued".into(),
        conclusion: None,
    }];
    refuse(
        StatusCode::CONFLICT,
        "checks_pending",
        r.post(&body(6, "v1.1.0")).await,
    );
    *r.fake.runs.lock().unwrap() = vec![CheckRun {
        name: "check".into(),
        status: "completed".into(),
        conclusion: Some("failure".into()),
    }];
    refuse(
        StatusCode::CONFLICT,
        "checks_failed",
        r.post(&body(7, "v1.1.0")).await,
    );
    *r.fake.runs.lock().unwrap() = vec![CheckRun {
        name: "other".into(),
        status: "completed".into(),
        conclusion: Some("success".into()),
    }];
    refuse(
        StatusCode::CONFLICT,
        "checks_missing",
        r.post(&body(8, "v1.1.0")).await,
    );
    *r.fake.runs.lock().unwrap() = vec![CheckRun {
        name: "check".into(),
        status: "completed".into(),
        conclusion: Some("success".into()),
    }];
    // The version file.
    *r.fake.file.lock().unwrap() = Ok(cargo("1.0.9"));
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "version_mismatch",
        r.post(&body(9, "v1.1.0")).await,
    );
    *r.fake.file.lock().unwrap() = Ok(FileAt::Missing);
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "version_file_missing",
        r.post(&body(10, "v1.1.0")).await,
    );
    *r.fake.file.lock().unwrap() = Ok(FileAt::TooLarge);
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "version_file_too_large",
        r.post(&body(11, "v1.1.0")).await,
    );
    *r.fake.file.lock().unwrap() = Ok(FileAt::Found(b"[package".to_vec()));
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "version_file_unparseable",
        r.post(&body(12, "v1.1.0")).await,
    );
    *r.fake.file.lock().unwrap() = Ok(FileAt::Found(vec![0xff, 0xfe]));
    refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "version_file_not_utf8",
        r.post(&body(13, "v1.1.0")).await,
    );
    *r.fake.file.lock().unwrap() = Err(SourceError::Unavailable("down".into()));
    refuse(
        StatusCode::BAD_GATEWAY,
        "version_file_unread",
        r.post(&body(14, "v1.1.0")).await,
    );
    *r.fake.file.lock().unwrap() = Ok(cargo("1.1.0"));
    *r.fake.read_error.lock().unwrap() = true;
    refuse(
        StatusCode::BAD_GATEWAY,
        "github_unavailable",
        r.post(&body(15, "v1.1.0")).await,
    );
    assert_eq!(
        r.fake.count("create_signed_tag"),
        0,
        "no signature, no token"
    );
    assert_eq!(r.rows(), 0);
    assert!(r.audit().iter().all(|a| a.1 == "refused"));
    assert_eq!(r.audit().len(), 15);
}

#[tokio::test]
async fn each_refusal_by_github_has_its_fixed_answer_and_row() {
    let cases: Vec<(WriteError, StatusCode, &str, &str, &str)> = vec![
        (
            WriteError::AppCannotTag(403),
            StatusCode::SERVICE_UNAVAILABLE,
            "app_cannot_tag",
            "refused",
            "token",
        ),
        (
            WriteError::TokenTooWide,
            StatusCode::BAD_GATEWAY,
            "token_refused",
            "refused",
            "token_scope",
        ),
        (
            WriteError::TokenUnavailable(Some(500)),
            StatusCode::BAD_GATEWAY,
            "github_unavailable",
            "refused",
            "token",
        ),
        (
            WriteError::Refused(422),
            StatusCode::BAD_GATEWAY,
            "tag_refused",
            "refused",
            "tag",
        ),
        (
            WriteError::NotVerified("unknown_key"),
            StatusCode::BAD_GATEWAY,
            "tag_not_verified",
            "refused",
            "verify",
        ),
        (
            WriteError::RefExists,
            StatusCode::CONFLICT,
            "tag_exists",
            "refused",
            "ref",
        ),
        (
            WriteError::RefRefused(403),
            StatusCode::BAD_GATEWAY,
            "ref_refused",
            "refused",
            "ref",
        ),
        (
            WriteError::Unconfirmed {
                tag_object: "e5".repeat(32),
                status: Some(500),
            },
            StatusCode::BAD_GATEWAY,
            "ref_unknown",
            "unconfirmed",
            "ref",
        ),
    ];
    for (i, (err, status, name, state, step)) in cases.into_iter().enumerate() {
        let r = Rig::new(&format!("rel_gh_{i}")).await;
        *r.fake.create.lock().unwrap() = Err(err);
        let res = r.post(&body(1, "v1.1.0")).await;
        assert_eq!(
            (res.status, res.json()["error"].as_str()),
            (status, Some(name)),
            "{name}"
        );
        assert_eq!(r.state(1).as_deref(), Some(state), "{name}");
        let a = &r.audit()[0];
        assert_eq!(a.4["step"], step, "{name}");
        assert_eq!(
            a.2.as_deref(),
            Some(if name == "ref_unknown" || name == "github_unavailable" {
                "unavailable"
            } else {
                "github_refused"
            }),
            "{name}"
        );
        if name == "app_cannot_tag" {
            assert_eq!(
                res.json()["message"],
                "the GitHub App cannot create tags yet"
            );
        }
        if name == "tag_not_verified" {
            assert_eq!(a.4["reason"], "unknown_key");
            assert!(
                res.json()["message"]
                    .as_str()
                    .unwrap()
                    .contains("not registered")
            );
        }
        if name == "ref_unknown" {
            assert_eq!(res.json()["maybe_created"], true);
            let obj: String = r
                .conn()
                .query_row("SELECT tag_object FROM releases", [], |r| r.get(0))
                .unwrap();
            assert_eq!(obj, "e5".repeat(32));
        }
        assert!(serde_json::to_string(&a.4).unwrap().len() < 512);
    }
}

#[tokio::test]
async fn a_repeat_makes_nothing_new_and_other_fields_are_request_id_reused() {
    let r = Rig::new("rel_repeat").await;
    let first = r.post(&body(1, "v1.1.0")).await;
    assert_eq!(first.status, StatusCode::CREATED);
    let again = r.post(&body(1, "v1.1.0")).await;
    assert_eq!(
        (again.status, again.json()),
        (StatusCode::CREATED, first.json())
    );
    assert_eq!(r.fake.count("create_signed_tag"), 1);
    assert_eq!(r.rows(), 1);
    let mut other = body(1, "v1.2.0");
    other["commit"] = json!(head());
    let res = r.post(&other).await;
    assert_eq!(
        (res.status, res.json()["error"].as_str()),
        (StatusCode::CONFLICT, Some("request_id_reused"))
    );
    assert_eq!(r.fake.count("create_signed_tag"), 1);
}

#[tokio::test]
async fn one_live_row_for_a_service_and_the_attempt_limit_is_five_a_minute() {
    let r = Rig::new("rel_live").await;
    *r.fake.create.lock().unwrap() = Err(WriteError::Unconfirmed {
        tag_object: "e5".repeat(32),
        status: None,
    });
    assert_eq!(
        r.post(&body(1, "v1.1.0")).await.status,
        StatusCode::BAD_GATEWAY
    );
    let res = r.post(&body(2, "v1.1.0")).await;
    assert_eq!(
        (res.status, res.json()["error"].as_str()),
        (StatusCode::CONFLICT, Some("under_way"))
    );
    assert_eq!(
        r.fake.count("create_signed_tag"),
        1,
        "the slot was given back and nothing was signed"
    );
    // A repeat of the unsure request gives its stored answer.
    assert_eq!(
        r.post(&body(1, "v1.1.0")).await.json()["error"],
        "ref_unknown"
    );

    let r = Rig::new("rel_limit").await;
    *r.fake.create.lock().unwrap() = Err(WriteError::AppCannotTag(403));
    for n in 1..=5 {
        assert_eq!(
            r.post(&body(n, "v1.1.0")).await.status,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    assert_eq!(
        r.post(&body(6, "v1.1.0")).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(r.fake.count("create_signed_tag"), 5);
    r.clock.advance(MIN);
    assert_eq!(
        r.post(&body(7, "v1.1.0")).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

// ---- notes ----

#[tokio::test]
async fn notes_are_kept_trimmed_capped_and_never_audited() {
    let r = Rig::new("rel_notes_rules").await;
    let mut b = body(1, "v1.1.0");
    b["notes"] = json!(format!("{NOTES_MARK}\nline two  \n\n"));
    assert_eq!(r.post(&b).await.status, StatusCode::CREATED);
    let notes: String = r
        .conn()
        .query_row("SELECT notes FROM releases", [], |r| r.get(0))
        .unwrap();
    assert_eq!(notes, format!("{NOTES_MARK}\nline two"));
    assert_eq!(r.notes_state(1), "pending");
    let audit = serde_json::to_string(&r.audit()).unwrap();
    assert!(!audit.contains(NOTES_MARK));
    assert_eq!(r.audit()[0].4["notes_len"], notes.chars().count());

    let r = Rig::new("rel_notes_cap").await;
    let bad = |n: u32, text: String| {
        let mut b = body(n, "v1.1.0");
        b["notes"] = json!(text);
        b
    };
    for (n, text) in [
        (1, "x".repeat(8001)),
        (2, "a\rb".into()),
        (3, "a\u{0}b".into()),
        (4, format!("{NOTES_MARK}\u{1b}")),
    ] {
        assert_eq!(
            r.post(&bad(n, text)).await.status,
            StatusCode::BAD_REQUEST,
            "{n}"
        );
    }
    assert!(
        !serde_json::to_string(&r.audit())
            .unwrap()
            .contains(NOTES_MARK)
    );
    assert!(r.fake.calls().is_empty());
    // 8,000 four-byte characters fit the body cap.
    assert_eq!(
        r.post(&bad(5, "😀".repeat(8000))).await.status,
        StatusCode::CREATED
    );
    let r2 = Rig::new("rel_notes_empty").await;
    let mut b = body(1, "v1.1.0");
    b["notes"] = json!(" \n\t ");
    assert_eq!(r2.post(&b).await.status, StatusCode::CREATED);
    assert_eq!(r2.notes_state(1), "none");
}

async fn tagged_with_notes(name: &str) -> Rig {
    let r = Rig::new(name).await;
    let mut b = body(1, "v1.1.0");
    b["notes"] = json!(NOTES_MARK);
    assert_eq!(r.post(&b).await.status, StatusCode::CREATED);
    r
}

fn gh(tag: &str, body: &str, draft: bool) -> Option<GhRelease> {
    Some(GhRelease {
        id: 77,
        tag_name: tag.into(),
        draft,
        body: body.into(),
        assets: vec![],
        assets_cut: false,
    })
}

#[tokio::test]
async fn the_follower_adds_the_notes_once_the_release_exists() {
    let r = tagged_with_notes("rel_follow_add").await;
    r.hub.release.pass(r.now()).await;
    assert!(r.fake.patches.lock().unwrap().is_empty(), "no release yet");
    assert_eq!(r.notes_state(1), "pending");
    *r.fake.release.lock().unwrap() = gh("v9.9.9", "x", false);
    r.hub.release.pass(r.now()).await;
    *r.fake.release.lock().unwrap() = gh("v1.1.0", "x", true);
    r.hub.release.pass(r.now()).await;
    assert!(
        r.fake.patches.lock().unwrap().is_empty(),
        "a draft or another tag is not yet"
    );
    *r.fake.release.lock().unwrap() = gh("v1.1.0", "Generated", false);
    r.hub.release.pass(r.now()).await;
    assert_eq!(
        *r.fake.patches.lock().unwrap(),
        vec![(77, format!("{NOTES_MARK}\n\nGenerated"))]
    );
    assert_eq!(r.notes_state(1), "added");
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.fake.patches.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn notes_already_in_the_body_are_added_with_no_request() {
    let r = tagged_with_notes("rel_follow_present").await;
    *r.fake.release.lock().unwrap() = gh("v1.1.0", &format!("{NOTES_MARK}\n\nGenerated"), false);
    r.hub.release.pass(r.now()).await;
    assert!(r.fake.patches.lock().unwrap().is_empty());
    assert_eq!(r.notes_state(1), "added");
}

#[tokio::test]
async fn five_failed_patches_or_a_day_gives_up() {
    let r = tagged_with_notes("rel_follow_fail").await;
    *r.fake.release.lock().unwrap() = gh("v1.1.0", "Generated", false);
    *r.fake.patch.lock().unwrap() = Err(WriteError::Unavailable(Some(500)));
    for _ in 0..8 {
        r.clock.advance(20 * MIN);
        r.hub.release.pass(r.now()).await;
        r.clock.advance(MIN);
    }
    assert_eq!(r.fake.patches.lock().unwrap().len(), 5);
    assert_eq!(r.notes_state(1), "given_up");
    let r = tagged_with_notes("rel_follow_day").await;
    r.clock.advance(DAY + MIN);
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.notes_state(1), "given_up");
    assert!(r.fake.patches.lock().unwrap().is_empty());
}

#[tokio::test]
async fn patches_share_the_attempt_window_with_tags() {
    // The tag took slot 1 at the start of the window.
    let r = tagged_with_notes("rel_follow_window").await;
    *r.fake.create.lock().unwrap() = Err(WriteError::AppCannotTag(403));
    for n in 2..=5 {
        assert_eq!(
            r.post(&body(n, "v1.1.0")).await.status,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    assert_eq!(
        r.post(&body(6, "v1.1.0")).await.status,
        StatusCode::TOO_MANY_REQUESTS,
        "the window is full"
    );
    *r.fake.release.lock().unwrap() = gh("v1.1.0", "Generated", false);
    *r.fake.patch.lock().unwrap() = Ok(());
    r.hub.release.pass(r.now()).await;
    assert!(
        r.fake.patches.lock().unwrap().is_empty(),
        "no patch while the window is full"
    );
    assert_eq!(r.notes_state(1), "pending");
    r.clock.advance(MIN);
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.fake.patches.lock().unwrap().len(), 1);
    assert_eq!(r.notes_state(1), "added");
}

thread_local! {
    /// What this thread's log lines wrote; each test has its own thread.
    static LOG: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct Buf;

impl std::io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        LOG.with(|l| l.borrow_mut().extend_from_slice(b));
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn notes_never_reach_a_log_line() {
    // A global subscriber, not a scoped one: tests running beside this one
    // would otherwise cache "nobody listens" for the callsites. Its writer
    // keeps each thread's lines apart.
    let sub = tracing_subscriber::fmt()
        .with_writer(|| Buf)
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _ = tracing::subscriber::set_global_default(sub);
    LOG.with(|l| l.borrow_mut().clear());
    let r = tagged_with_notes("rel_follow_log").await;
    r.hub.release.pass(r.now()).await;
    *r.fake.release.lock().unwrap() = gh("v1.1.0", "Generated", false);
    *r.fake.patch.lock().unwrap() = Err(WriteError::Unavailable(Some(500)));
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.notes_state(1), "pending");
    *r.fake.patch.lock().unwrap() = Ok(());
    for _ in 0..30 {
        r.clock.advance(MIN);
        r.hub.release.pass(r.now()).await;
        if r.notes_state(1) == "added" {
            break;
        }
    }
    assert_eq!(r.notes_state(1), "added");
    let log = LOG.with(|l| String::from_utf8(l.borrow().clone()).unwrap());
    assert!(log.contains("release notes settled"), "{log}");
    assert!(!log.contains(NOTES_MARK), "{log}");
}

#[test]
fn the_preview_cuts_on_characters_not_bytes() {
    use hub::sources::github::clean_text;
    assert_eq!(clean_text(&"é".repeat(64), 64), ("é".repeat(64), false));
    assert_eq!(
        clean_text(&format!("{}é😀x", "a".repeat(62)), 64),
        (format!("{}é😀", "a".repeat(62)), true)
    );
    let (t, cut) = clean_text(&"😀".repeat(100), 64);
    assert_eq!((t.chars().count(), cut), (64, true));
}

#[tokio::test]
async fn the_preview_keeps_a_multi_byte_version_whole() {
    let r = Rig::new("rel_preview_multibyte").await;
    *r.fake.file.lock().unwrap() = Ok(cargo(&"é".repeat(64)));
    let v = r.get("?service=svc").await.json();
    assert_eq!(v["version_file"]["value"], "é".repeat(64));
    assert_eq!(v["version_file"]["value_cut"], false);
    *r.fake.file.lock().unwrap() = Ok(cargo(&"é".repeat(65)));
    let v = r.get("?service=svc&fresh=1").await.json();
    assert_eq!(v["version_file"]["value"], "é".repeat(64));
    assert_eq!(v["version_file"]["value_cut"], true);
}

// ---- unsure tags ----

async fn unsure(name: &str) -> Rig {
    let r = Rig::new(name).await;
    *r.fake.create.lock().unwrap() = Err(WriteError::Unconfirmed {
        tag_object: "e5".repeat(32),
        status: None,
    });
    let mut b = body(1, "v1.1.0");
    b["notes"] = json!(NOTES_MARK);
    assert_eq!(r.post(&b).await.status, StatusCode::BAD_GATEWAY);
    r
}

#[tokio::test]
async fn an_unsure_tag_becomes_tagged_when_its_ref_appears() {
    let r = unsure("rel_unsure_ok").await;
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.state(1).as_deref(), Some("unconfirmed"));
    *r.fake.tag_ref.lock().unwrap() = Some(TagRef {
        sha: "e5".repeat(32),
        kind: "tag".into(),
    });
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.state(1).as_deref(), Some("tagged"));
    assert_eq!(r.notes_state(1), "pending");
    let again = r.post(&body(1, "v1.1.0")).await;
    assert_eq!(
        (again.status, again.json()["state"].as_str()),
        (StatusCode::CREATED, Some("tagged"))
    );
}

#[tokio::test]
async fn an_unsure_tag_is_lost_when_the_ref_is_elsewhere_or_missing_for_three_passes() {
    let r = unsure("rel_unsure_else").await;
    *r.fake.tag_ref.lock().unwrap() = Some(TagRef {
        sha: "f6".repeat(32),
        kind: "tag".into(),
    });
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.state(1).as_deref(), Some("lost"));
    let r = unsure("rel_unsure_light").await;
    *r.fake.tag_ref.lock().unwrap() = Some(TagRef {
        sha: "e5".repeat(32),
        kind: "commit".into(),
    });
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.state(1).as_deref(), Some("lost"));
    let r = unsure("rel_unsure_none").await;
    for _ in 0..2 {
        r.hub.release.pass(r.now()).await;
        assert_eq!(r.state(1).as_deref(), Some("unconfirmed"));
    }
    r.hub.release.pass(r.now()).await;
    assert_eq!(r.state(1).as_deref(), Some("lost"));
    // A lost row frees the service.
    assert_eq!(
        r.post(&body(2, "v1.1.0")).await.status,
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn a_row_left_in_tagging_is_unconfirmed_after_a_restart_and_lost_with_no_stored_id() {
    let r = Rig::new("rel_restart").await;
    let n = r
        .hub
        .db
        .release_insert(&rid(1), "svc", "v1.1.0", &head(), None, None, T0)
        .unwrap();
    assert!(matches!(n, hub::release::Inserted::New));
    let r2 = r.reopen();
    assert_eq!(r2.state(1).as_deref(), Some("unconfirmed"));
    r2.hub.release.pass(r2.now()).await;
    assert_eq!(r2.state(1).as_deref(), Some("lost"));
    assert_eq!(r2.fake.count("tag_ref"), 1);
}

// ---- alpha builds (the prerelease route, preview and follower) ----

const ALPHA_SERVICES: &str = "\n[release_signing]\ntagger_name = \"ninja-admin-hub\"\ntagger_email = \"tagger@example.com\"\n\
\n[[service]]\nname = \"svc\"\nrepo = \"NinjaGoldfinch/svc\"\nrelease = { required_checks = [\"check\"], prerelease = { workflow = \"ci.yml\", input = \"publish_release\" } }\n";
const BODY_OK: &str =
    r#"{"inputs":{"publish_release":"true"},"ref":"main","return_run_details":true}"#;

fn abody(n: u32) -> Value {
    json!({"service": "svc", "commit": head(), "request_id": rid(n)})
}

fn tag_at(name: &str, sha: &str) -> Tag {
    Tag {
        name: name.into(),
        sha: sha.into(),
    }
}

impl Rig {
    async fn alpha_named(name: &str) -> Rig {
        Rig::with(name, true, ALPHA_SERVICES).await
    }
    async fn post_alpha(&self, body: &Value) -> common::Reply {
        post_as(
            &self.hub.public,
            "/api/releases/prerelease",
            Some(&self.cookie),
            body,
        )
        .await
    }
    fn alpha_audit(&self) -> Vec<(String, Option<String>, i64, Value)> {
        let c = self.conn();
        let mut stmt = c
            .prepare("SELECT outcome, reason, status, summary FROM audit WHERE action = 'prerelease' ORDER BY id")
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
    fn alpha_rows(&self) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM prereleases", [], |r| r.get(0))
            .unwrap()
    }
    fn alpha_row(&self, n: u32) -> (String, Option<String>, Option<String>, i64) {
        self.conn()
            .query_row(
                "SELECT state, tag, run_commit_id, passes FROM prereleases WHERE request_id = ?1",
                [rid(n)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    }
    async fn alpha_outcome(&self) -> Value {
        self.get("?service=svc&fresh=1").await.json()["prerelease"].clone()
    }
}

#[tokio::test]
async fn the_preview_says_whether_an_alpha_may_be_asked_for_and_each_refusal() {
    let r = Rig::alpha_named("alpha_preview").await;
    let p = r.alpha_outcome().await;
    assert_eq!(p["configured"], true);
    assert_eq!(p["outcome"], "allowed");
    assert_eq!(p["declared"], "1.1.0");
    assert_eq!(p["workflow"], "ci.yml");
    assert_eq!(p["newest"], Value::Null);
    assert_eq!(p["latest_request"], Value::Null);
    // The newest alpha of the declared version, by number and not by text.
    r.fake.tags.lock().unwrap().extend([
        tag_at("v1.1.0-alpha.4", &"c3".repeat(32)),
        tag_at("v1.1.0-alpha.12", &head()),
        tag_at("v1.1.0-alpha.9", &"d4".repeat(32)),
        tag_at("v1.2.0-alpha.99", &"e5".repeat(32)),
    ]);
    let p = r.alpha_outcome().await;
    assert_eq!(
        p["newest"],
        json!({"tag": "v1.1.0-alpha.12", "commit": head()})
    );

    // Already released: the declared version is at or below the latest stable.
    r.fake
        .tags
        .lock()
        .unwrap()
        .push(tag_at("v1.1.0", &"b2".repeat(32)));
    assert_eq!(r.alpha_outcome().await["outcome"], "already_released");
    r.fake.tags.lock().unwrap().pop();
    // Commit: the statuses are for another commit.
    *r.fake.statuses.lock().unwrap() = Some(RefStatuses {
        sha: "f6".repeat(32),
        statuses: vec![],
    });
    assert_eq!(r.alpha_outcome().await["outcome"], "commit");
    *r.fake.statuses.lock().unwrap() = None;
    // The checks, as for a stable release.
    let run = |status: &str, conclusion: Option<&str>| {
        vec![CheckRun {
            name: "check".into(),
            status: status.into(),
            conclusion: conclusion.map(str::to_string),
        }]
    };
    *r.fake.runs.lock().unwrap() = run("completed", Some("failure"));
    assert_eq!(r.alpha_outcome().await["outcome"], "checks_failed");
    *r.fake.runs.lock().unwrap() = run("in_progress", None);
    assert_eq!(r.alpha_outcome().await["outcome"], "checks_pending");
    *r.fake.runs.lock().unwrap() = vec![];
    assert_eq!(r.alpha_outcome().await["outcome"], "checks_missing");
    // The version file's own refusals.
    *r.fake.runs.lock().unwrap() = run("completed", Some("success"));
    *r.fake.file.lock().unwrap() = Ok(FileAt::Missing);
    assert_eq!(r.alpha_outcome().await["outcome"], "version_file_missing");
    *r.fake.file.lock().unwrap() = Ok(cargo("1.1"));
    assert_eq!(r.alpha_outcome().await["outcome"], "version");
    // Not configured.
    let r = Rig::new("alpha_preview_off").await;
    let p = r.alpha_outcome().await;
    assert_eq!(
        (p["configured"].clone(), p["outcome"].clone()),
        (json!(false), json!("no_prerelease"))
    );
}

#[tokio::test]
async fn the_alpha_preview_adds_no_github_read() {
    let on = Rig::alpha_named("alpha_reads_on").await;
    let off = Rig::new("alpha_reads_off").await;
    assert_eq!(on.get("?service=svc").await.status, StatusCode::OK);
    assert_eq!(off.get("?service=svc").await.status, StatusCode::OK);
    assert_eq!(on.fake.calls(), off.fake.calls());
}

#[tokio::test]
async fn an_alpha_is_dispatched_on_the_default_branch_and_recorded() {
    let r = Rig::alpha_named("alpha_ok").await;
    let res = r.post_alpha(&abody(1)).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.text());
    assert_eq!(
        res.json(),
        json!({
            "request_id": rid(1), "service": "svc", "commit": head(), "version": "1.1.0",
            "state": "queued", "run_id": 7001,
            "run_url": "https://github.com/NinjaGoldfinch/svc/actions/runs/7001",
        })
    );
    let sent = r.fake.dispatches.lock().unwrap().clone();
    assert_eq!(
        sent,
        vec![(
            "ci.yml".to_string(),
            "main".to_string(),
            BODY_OK.to_string()
        )]
    );
    assert_eq!(r.alpha_row(1).0, "queued");
    // No compare, no tag, no signing.
    assert_eq!(r.fake.count("compare"), 0);
    assert_eq!(r.fake.count("create_signed_tag"), 0);
    let rows = r.alpha_audit();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].2), ("allowed", 202));
    assert_eq!(rows[0].3["service"], "svc");
    assert_eq!(rows[0].3["commit"], head());
    assert_eq!(rows[0].3["version"], "1.1.0");
    // The preview now carries the request.
    let p = r.alpha_outcome().await;
    assert_eq!(p["latest_request"]["state"], "queued");
    assert_eq!(p["latest_request"]["run_id"], 7001);
    // A replay gets the stored answer and starts nothing.
    let again = r.post_alpha(&abody(1)).await;
    assert_eq!(
        (again.status, again.json()["run_id"].clone()),
        (StatusCode::ACCEPTED, json!(7001))
    );
    assert_eq!(r.fake.dispatches.lock().unwrap().len(), 1);
    // The same id with another commit.
    let mut other = abody(1);
    other["commit"] = json!("b3".repeat(32));
    let reused = r.post_alpha(&other).await;
    assert_eq!(
        (reused.status, reused.json()["error"].clone()),
        (StatusCode::CONFLICT, json!("request_id_reused"))
    );
    // Another request while one is live.
    let live = r.post_alpha(&abody(2)).await;
    assert_eq!(
        (live.status, live.json()["error"].clone()),
        (StatusCode::CONFLICT, json!("under_way"))
    );
    assert_eq!(r.alpha_rows(), 1);
}

#[tokio::test]
async fn an_alpha_works_without_the_signing_key() {
    let r = Rig::with("alpha_nokey", false, ALPHA_SERVICES).await;
    let res = r.post_alpha(&abody(1)).await;
    assert_eq!(res.status, StatusCode::ACCEPTED, "{}", res.text());
}

#[tokio::test]
async fn an_alpha_needs_a_fresh_step_up_and_a_good_body() {
    let r = Rig::alpha_named("alpha_stepup").await;
    r.clock.advance(11 * MIN);
    let res = r.post_alpha(&abody(1)).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(res.text(), r#"{"error":"step_up_required"}"#);
    assert!(r.fake.calls().is_empty());
    assert_eq!(r.alpha_rows(), 0);
    let rows = r.alpha_audit();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.as_deref(), Some("step_up_required"));

    let r = Rig::alpha_named("alpha_body").await;
    let mut extra = abody(1);
    extra["version"] = json!("1.1.0");
    let mut short_commit = abody(2);
    short_commit["commit"] = json!("a1b2");
    let mut bad_id = abody(3);
    bad_id["request_id"] = json!("short");
    for b in [extra, short_commit, bad_id, json!({"service": "svc"})] {
        let res = r.post_alpha(&b).await;
        assert_eq!(
            (res.status, res.json()["error"].clone()),
            (StatusCode::BAD_REQUEST, json!("bad_request"))
        );
    }
    assert!(r.fake.calls().is_empty());
}

#[tokio::test]
async fn an_alpha_is_refused_for_each_rule_and_a_moved_head() {
    let r = Rig::alpha_named("alpha_refuse").await;
    // The head is not the asked commit.
    let mut moved = abody(1);
    moved["commit"] = json!("b3".repeat(32));
    let res = r.post_alpha(&moved).await;
    assert_eq!(
        (res.status, res.json()["error"].clone()),
        (StatusCode::CONFLICT, json!("head_moved"))
    );
    assert_eq!(r.alpha_rows(), 0);
    assert_eq!(r.fake.count("dispatch"), 0);
    // The attempt slot was not kept: five more requests are not limited.
    r.fake
        .tags
        .lock()
        .unwrap()
        .push(tag_at("v1.1.0", &"b2".repeat(32)));
    for n in 2..8 {
        let res = r.post_alpha(&abody(n)).await;
        assert_eq!(
            (res.status, res.json()["error"].clone()),
            (StatusCode::CONFLICT, json!("already_released"))
        );
    }
    r.fake.tags.lock().unwrap().pop();
    *r.fake.runs.lock().unwrap() = vec![];
    let res = r.post_alpha(&abody(9)).await;
    assert_eq!(
        (res.status, res.json()["error"].clone()),
        (StatusCode::CONFLICT, json!("checks_missing"))
    );
    *r.fake.runs.lock().unwrap() = vec![CheckRun {
        name: "check".into(),
        status: "completed".into(),
        conclusion: Some("success".into()),
    }];
    *r.fake.file.lock().unwrap() = Ok(cargo("1.1"));
    let res = r.post_alpha(&abody(10)).await;
    assert_eq!(
        (res.status, res.json()["error"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("version"))
    );
    assert_eq!(r.alpha_rows(), 0);
    assert_eq!(r.fake.count("dispatch"), 0);
    assert!(r.alpha_audit().iter().all(|a| a.0 == "refused"));
    // A service with no prerelease key.
    let off = Rig::new("alpha_refuse_off").await;
    let res = off.post_alpha(&abody(1)).await;
    assert_eq!(
        (res.status, res.json()["error"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("no_prerelease"))
    );
    assert!(off.fake.calls().is_empty());
}

#[tokio::test]
async fn each_dispatch_failure_has_its_fixed_answer_and_row() {
    let cases: Vec<(DispatchError, StatusCode, &str, &str)> = vec![
        (
            DispatchError::AppCannotDispatch(403),
            StatusCode::SERVICE_UNAVAILABLE,
            "app_cannot_dispatch",
            "refused",
        ),
        (
            DispatchError::TokenTooWide,
            StatusCode::BAD_GATEWAY,
            "token_refused",
            "refused",
        ),
        (
            DispatchError::TokenUnavailable(Some(500)),
            StatusCode::BAD_GATEWAY,
            "github_unavailable",
            "refused",
        ),
        (
            DispatchError::Refused(422),
            StatusCode::BAD_GATEWAY,
            "dispatch_refused",
            "refused",
        ),
        (
            DispatchError::Unknown(Some(502)),
            StatusCode::BAD_GATEWAY,
            "dispatch_unknown",
            "lost",
        ),
    ];
    for (i, (err, status, name, state)) in cases.into_iter().enumerate() {
        let r = Rig::alpha_named(&format!("alpha_err_{i}")).await;
        *r.fake.dispatch_answer.lock().unwrap() = Err(err);
        let res = r.post_alpha(&abody(1)).await;
        assert_eq!(
            (res.status, res.json()["error"].as_str()),
            (status, Some(name)),
            "{name}"
        );
        assert_eq!(r.alpha_row(1).0, state, "{name}");
        if state == "lost" {
            assert_eq!(res.json()["maybe_started"], true);
        }
        // A final row frees the service and a repeat gets the stored answer.
        let again = r.post_alpha(&abody(1)).await;
        assert_eq!(again.status, status, "{name}");
        assert_eq!(r.fake.dispatches.lock().unwrap().len(), 1, "{name}");
    }
}

/// An alpha request that is queued, with the fake's run answer set.
async fn followed(name: &str, prior: bool) -> Rig {
    let r = Rig::alpha_named(name).await;
    if prior {
        r.fake
            .tags
            .lock()
            .unwrap()
            .push(tag_at("v1.1.0-alpha.5", &head()));
    }
    assert_eq!(r.post_alpha(&abody(1)).await.status, StatusCode::ACCEPTED);
    r
}

fn set_run(r: &Rig, status: &str, conclusion: Option<&str>, sha: Option<&str>) {
    *r.fake.run.lock().unwrap() = Ok(RunInfo {
        status: status.into(),
        conclusion: conclusion.map(str::to_string),
        head_sha: sha.map(str::to_string),
    });
}

#[tokio::test]
async fn the_follower_takes_a_request_from_queued_to_published() {
    let r = followed("alpha_follow", false).await;
    // The preview is cached; a change of the row empties it.
    let before = r.get("?service=svc").await.json();
    assert_eq!(before["prerelease"]["latest_request"]["state"], "queued");
    for (status, state) in [("waiting", "waiting"), ("in_progress", "running")] {
        set_run(&r, status, None, None);
        r.hub.release.prerelease_pass(r.now()).await;
        assert_eq!(r.alpha_row(1).0, state);
        let after = r.get("?service=svc").await.json();
        assert_eq!(after["prerelease"]["latest_request"]["state"], state);
    }
    // Success with no tag yet: it stays, then the tag appears.
    set_run(&r, "completed", Some("success"), Some(&head()));
    r.hub.release.prerelease_pass(r.now()).await;
    let row = r.alpha_row(1);
    assert_eq!((row.0.as_str(), row.3), ("running", 1));
    assert_eq!(row.2.as_deref(), Some(head().as_str()));
    r.fake
        .tags
        .lock()
        .unwrap()
        .push(tag_at("v1.1.0-alpha.7", &head()));
    r.hub.release.prerelease_pass(r.now()).await;
    let row = r.alpha_row(1);
    assert_eq!(
        (row.0.as_str(), row.1.as_deref()),
        ("published", Some("v1.1.0-alpha.7"))
    );
    let p = r.alpha_outcome().await;
    assert_eq!(p["latest_request"]["republished"], false);
    assert_eq!(p["newest"]["tag"], "v1.1.0-alpha.7");
    // A final row frees the service and is not followed again.
    let calls = r.fake.count("run");
    r.hub.release.prerelease_pass(r.now()).await;
    assert_eq!(r.fake.count("run"), calls);
}

#[tokio::test]
async fn the_same_alpha_published_again_is_republished() {
    let r = followed("alpha_republish", true).await;
    set_run(&r, "completed", Some("success"), Some(&head()));
    r.hub.release.prerelease_pass(r.now()).await;
    assert_eq!(r.alpha_row(1).0, "published");
    let p = r.alpha_outcome().await;
    assert_eq!(p["latest_request"]["tag"], "v1.1.0-alpha.5");
    assert_eq!(p["latest_request"]["republished"], true);
}

#[tokio::test]
async fn the_tag_is_looked_for_on_the_commit_the_run_built() {
    let r = followed("alpha_run_commit", false).await;
    let built = "c3".repeat(32);
    r.fake
        .tags
        .lock()
        .unwrap()
        .push(tag_at("v1.1.0-alpha.8", &built));
    set_run(&r, "completed", Some("success"), Some(&built));
    r.hub.release.prerelease_pass(r.now()).await;
    let row = r.alpha_row(1);
    assert_eq!(
        (row.0.as_str(), row.1.as_deref(), row.2.as_deref()),
        ("published", Some("v1.1.0-alpha.8"), Some(built.as_str()))
    );
    let p = r.alpha_outcome().await;
    assert_eq!(p["latest_request"]["commit"], head());
    assert_eq!(p["latest_request"]["run_commit"], built);
}

#[tokio::test]
async fn a_failed_run_a_run_with_no_tag_and_refused_reads_end_apart() {
    let r = followed("alpha_failed", false).await;
    set_run(&r, "completed", Some("failure"), None);
    r.hub.release.prerelease_pass(r.now()).await;
    assert_eq!(r.alpha_row(1).0, "failed");

    let r = followed("alpha_nottag", false).await;
    set_run(&r, "completed", Some("success"), None);
    for _ in 0..2 {
        r.hub.release.prerelease_pass(r.now()).await;
        assert_ne!(r.alpha_row(1).0, "not_published");
    }
    r.hub.release.prerelease_pass(r.now()).await;
    assert_eq!(r.alpha_row(1).0, "not_published");

    let r = followed("alpha_lost", false).await;
    *r.fake.run.lock().unwrap() = Err(SourceError::Unavailable("down".into()));
    for _ in 0..2 {
        r.hub.release.prerelease_pass(r.now()).await;
        assert_eq!(r.alpha_row(1).0, "queued");
    }
    r.hub.release.prerelease_pass(r.now()).await;
    assert_eq!(r.alpha_row(1).0, "lost");

    // A row older than 35 days is given up.
    let r = followed("alpha_old", false).await;
    r.clock.advance(36 * DAY);
    r.hub.release.prerelease_pass(r.now()).await;
    assert_eq!(r.alpha_row(1).0, "lost");
}

#[tokio::test]
async fn with_no_live_row_the_follower_makes_no_call_and_a_dropped_key_loses_the_row() {
    let r = Rig::alpha_named("alpha_idle").await;
    r.hub.release.prerelease_pass(r.now()).await;
    assert!(r.fake.calls().is_empty());
    assert_eq!(r.post_alpha(&abody(1)).await.status, StatusCode::ACCEPTED);
    // The service no longer has the key.
    let r2 = r.reopen();
    r2.hub.release.prerelease_pass(r2.now()).await;
    assert_eq!(r2.alpha_row(1).0, "lost");
    assert_eq!(r2.fake.count("run"), 0);
}

#[tokio::test]
async fn a_row_left_in_dispatching_is_lost_after_a_restart_with_its_answer() {
    let r = Rig::alpha_named("alpha_restart").await;
    let n = r
        .hub
        .db
        .prerelease_insert(&rid(1), "svc", &head(), "1.1.0", None, None, T0)
        .unwrap();
    assert!(matches!(n, hub::release::prerelease::PreInserted::New));
    let r2 = r.reopen();
    assert_eq!(r2.alpha_row(1).0, "lost");
    // A repeat of the request would get this stored answer.
    let (status, body): (i64, String) = r2
        .conn()
        .query_row(
            "SELECT answer_status, answer_body FROM prereleases WHERE request_id = ?1",
            [rid(1)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(status, 502);
    assert!(body.contains("dispatch_unknown") && body.contains("maybe_started"));
}

#[tokio::test]
async fn a_ruleset_refusal_of_the_stable_tag_says_so_in_the_answer_and_the_audit() {
    let r = Rig::new("rel_ruleset").await;
    *r.fake.create.lock().unwrap() = Err(WriteError::RefRuleset(422));
    let res = r.post(&body(1, "v1.1.0")).await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        res.json(),
        json!({"error": "ref_refused", "reason": "ruleset"})
    );
    let a = &r.audit()[0];
    assert_eq!(
        (a.4["step"].clone(), a.4["reason"].clone()),
        (json!("ref"), json!("ruleset"))
    );
    assert_eq!(a.4["github_status"], 422);
    // Another refusal keeps the plain answer.
    let r = Rig::new("rel_ruleset_plain").await;
    *r.fake.create.lock().unwrap() = Err(WriteError::RefRefused(403));
    assert_eq!(
        r.post(&body(1, "v1.1.0")).await.json(),
        json!({"error": "ref_refused"})
    );
}

// ---- following a release (P3-04) ----

const FOLLOW_SERVICES: &str = "\n[release_signing]\ntagger_name = \"ninja-admin-hub\"\ntagger_email = \"tagger@example.com\"\n\
\n[[service]]\nname = \"stg\"\nrepo = \"NinjaGoldfinch/stg\"\nrelease = {}\ndeploy = { workflow = \"deploy.yml\", environments = [\"staging\", \"prod\"] }\n\
\n[[service]]\nname = \"nostg\"\nrepo = \"NinjaGoldfinch/nostg\"\nrelease = { workflow = \"ci.yml\" }\ndeploy = { workflow = \"deploy.yml\", environments = [\"prod\"] }\n\
\n[[service]]\nname = \"nodeploy\"\nrepo = \"NinjaGoldfinch/nodeploy\"\nrelease = {}\n";

const TAG: &str = "v2.14.0";

fn riot_fixtures() -> std::path::PathBuf {
    hub::sources::fake::fixtures_dir().join("github/repos/NinjaGoldfinch/riot-proxy")
}

/// The recorded run list of one commit.
fn recorded_runs(commit: &str) -> Vec<WorkflowRun> {
    let path = riot_fixtures().join(format!("actions/workflows/release.yml/runs/{commit}.json"));
    hub::sources::github::parse_workflow_runs(&std::fs::read(path).unwrap()).unwrap()
}

/// The recorded GitHub release, as the release of `TAG`.
fn recorded_release(file: &str) -> GhRelease {
    let path = riot_fixtures().join(format!("releases/tags/{file}.json"));
    let mut r = hub::sources::github::parse_gh_release(&std::fs::read(path).unwrap()).unwrap();
    r.tag_name = TAG.to_string();
    r
}

impl Rig {
    async fn follow_named(name: &str) -> Rig {
        Rig::with(name, true, FOLLOW_SERVICES).await
    }
    /// A `tagged` row of `service` for `TAG` at `commit`.
    fn tagged(&self, service: &str, tag: &str, commit: &str, n: u32) {
        self.conn()
            .execute(
                "INSERT INTO releases (request_id, service, tag, commit_id, state, created_at_ms, updated_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, 'tagged', ?5, ?5)",
                rusqlite::params![rid(n), service, tag, commit, i64::try_from(T0).unwrap() + i64::from(n)],
            )
            .unwrap();
    }
    /// The board's stored row of `service`, as the collector writes it.
    fn board(&self, service: &str, row: &Value) {
        self.board_text(service, &row.to_string());
    }
    fn board_text(&self, service: &str, text: &str) {
        self.conn()
            .execute(
                "INSERT OR REPLACE INTO snapshots (source, key, body, fetched_at_ms) VALUES ('board', ?1, ?2, 1)",
                rusqlite::params![format!("deploys/{service}"), text],
            )
            .unwrap();
    }
    async fn follow(&self, service: &str) -> Value {
        let v = self
            .get(&format!("?service={service}&fresh=1"))
            .await
            .json();
        v["follow"].clone()
    }
}

fn stage(follow: &Value, name: &str) -> Value {
    follow["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .cloned()
        .unwrap_or(Value::Null)
}

fn states(follow: &Value) -> Vec<(String, String)> {
    follow["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_string(),
                s["state"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn st(follow: &Value, name: &str) -> String {
    stage(follow, name)["state"]
        .as_str()
        .unwrap_or("absent")
        .to_string()
}

/// A board row of a service with staging and prod.
fn board_row(
    staging: Option<&str>,
    smoke: Option<&str>,
    in_progress: Value,
    prod: Option<&str>,
    refusal: Option<&str>,
) -> Value {
    json!({
        "service": "stg", "repo": "NinjaGoldfinch/stg",
        "latest_release": {"tag": TAG, "staging_smoke": smoke},
        "staging": staging.map(|v| json!({"version": v, "sha": "a1".repeat(20), "smoke": smoke})),
        "production": prod.map(|v| json!({"version": v, "sha": "a1".repeat(20)})),
        "in_progress": in_progress,
        "contract_version": null, "behind": false, "mismatch": false,
        "offers": [{"environment": "prod", "version": TAG, "refusal": refusal}],
        "rollback": [],
    })
}

fn run_link(service: &str, id: u64) -> String {
    format!("https://github.com/NinjaGoldfinch/{service}/actions/runs/{id}")
}

#[tokio::test]
async fn no_tagged_row_means_no_follow() {
    let r = Rig::follow_named("follow_none").await;
    assert_eq!(r.follow("nostg").await, Value::Null);
    // A row that is not tagged is not followed.
    r.conn()
        .execute(
            "INSERT INTO releases (request_id, service, tag, commit_id, state, created_at_ms, updated_at_ms) \
             VALUES (?1, 'nostg', ?2, ?3, 'refused', 1, 1)",
            rusqlite::params![rid(1), TAG, "d".repeat(40)],
        )
        .unwrap();
    assert_eq!(r.follow("nostg").await, Value::Null);
    assert_eq!(r.fake.count("workflow_runs"), 0);
}

#[tokio::test]
async fn each_build_state_comes_from_its_recorded_run_list() {
    let r = Rig::follow_named("follow_build").await;
    r.tagged("nostg", TAG, &"a".repeat(40), 1);
    // A service with no staging: the build follows the run exactly.
    for (sha, state, link) in [
        ("a", "not_found_yet", None),
        ("b", "queued", None),
        ("c", "running", None),
        ("d", "success", None),
        ("e", "failed", Some(run_link("nostg", 9005))),
    ] {
        let c = sha.repeat(40);
        r.conn()
            .execute("UPDATE releases SET commit_id = ?1", [&c])
            .unwrap();
        *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
        let f = r.follow("nostg").await;
        assert_eq!(f["tag"], TAG);
        assert_eq!(f["commit"], c);
        let b = stage(&f, "build");
        assert_eq!(b["state"], state, "{sha}");
        assert_eq!(
            b.get("run_url").and_then(Value::as_str).map(str::to_string),
            link
        );
    }
    // No staging, no smoke: build, published and production only.
    let f = r.follow("nostg").await;
    let names: Vec<String> = states(&f).into_iter().map(|s| s.0).collect();
    assert_eq!(names, ["build", "published", "production"]);
}

#[tokio::test]
async fn the_release_workflow_that_is_read_is_the_configured_one() {
    // The release table's `workflow` reaches the backend as given.
    let r = Rig::follow_named("follow_workflow").await;
    let c = "d".repeat(40);
    r.tagged("nostg", TAG, &c, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    assert_eq!(st(&r.follow("nostg").await, "build"), "success");
    assert_eq!(r.fake.count("workflow_runs"), 1);
    // `nostg` sets `ci.yml`; `stg` leaves the default.
    r.tagged("stg", TAG, &c, 2);
    r.follow("stg").await;
    assert_eq!(
        *r.fake.workflow_seen.lock().unwrap(),
        ["ci.yml", "release.yml"]
    );
}

#[tokio::test]
async fn a_run_of_another_branch_or_event_is_not_taken_and_the_highest_id_is() {
    let r = Rig::follow_named("follow_pick").await;
    let f40 = "f".repeat(40);
    r.tagged("nostg", TAG, &f40, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&f40);
    // Same commit, but one run is on `main` and the other is a dispatch.
    assert_eq!(st(&r.follow("nostg").await, "build"), "not_found_yet");
    // A run of another commit in the list is not taken either.
    let mut other = recorded_runs(&"d".repeat(40));
    other[0].head_sha = "9".repeat(40);
    other[0].head_branch = Some(TAG.into());
    *r.fake.workflow_runs.lock().unwrap() = other;
    assert_eq!(st(&r.follow("nostg").await, "build"), "not_found_yet");
    // Two runs of one commit: the higher id (here the later failure).
    let one = "1".repeat(40);
    r.conn()
        .execute("UPDATE releases SET commit_id = ?1", [&one])
        .unwrap();
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&one);
    let b = stage(&r.follow("nostg").await, "build");
    assert_eq!(b["state"], "failed");
    assert_eq!(b["run_url"], run_link("nostg", 9102));
    // A SHA-256 commit matches by its 64 characters.
    let long = "2".repeat(64);
    r.conn()
        .execute("UPDATE releases SET commit_id = ?1", [&long])
        .unwrap();
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&long);
    assert_eq!(st(&r.follow("nostg").await, "build"), "success");
    // A 64-hex run does not match a 40-hex row.
    r.conn()
        .execute("UPDATE releases SET commit_id = ?1", ["2".repeat(40)])
        .unwrap();
    assert_eq!(st(&r.follow("nostg").await, "build"), "not_found_yet");
}

#[tokio::test]
async fn a_draft_release_and_one_with_no_assets_are_not_published() {
    let r = Rig::follow_named("follow_published").await;
    let c = "c".repeat(40);
    r.tagged("nostg", TAG, &c, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    // No release yet.
    assert_eq!(st(&r.follow("nostg").await, "published"), "not_found_yet");
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0-draft"));
    assert_eq!(st(&r.follow("nostg").await, "published"), "draft");
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0-bare"));
    assert_eq!(st(&r.follow("nostg").await, "published"), "no_assets");
    // A release of another tag is not this one.
    let mut other = recorded_release("v2.14.0");
    other.tag_name = "v9.9.9".into();
    *r.fake.release.lock().unwrap() = Some(other);
    assert_eq!(st(&r.follow("nostg").await, "published"), "not_found_yet");
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    let p = stage(&r.follow("nostg").await, "published");
    assert_eq!(p["state"], "published");
    assert_eq!(
        p["files"],
        json!([
            "riot-proxy-linux-amd64",
            "riot-proxy-linux-arm64",
            "sha256sums"
        ])
    );
    assert_eq!(p["files_cut"], false);
}

#[tokio::test]
async fn a_failed_read_is_unknown_and_never_fails_the_preview() {
    let r = Rig::follow_named("follow_unknown").await;
    r.tagged("nostg", TAG, &"d".repeat(40), 1);
    *r.fake.workflow_runs_fail.lock().unwrap() = true;
    let reply = r.get("?service=nostg&fresh=1").await;
    assert_eq!(reply.status, StatusCode::OK);
    let f = reply.json()["follow"].clone();
    assert_eq!(st(&f, "build"), "unknown");
    // A service whose backend reads no run lists is the same.
    assert_eq!(st(&f, "published"), "not_found_yet");
}

#[tokio::test]
async fn a_service_without_staging_has_production_ready_from_its_offer() {
    let r = Rig::follow_named("follow_nostg_prod").await;
    let c = "d".repeat(40);
    r.tagged("nostg", TAG, &c, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    // The board's row has no offer for this tag yet: production waits.
    let f = r.follow("nostg").await;
    assert_eq!(st(&f, "production"), "waiting");
    // A body that does not parse is unknown, not guessed.
    r.board_text("nostg", "not json");
    assert_eq!(st(&r.follow("nostg").await, "production"), "unknown");
    let mut row = board_row(None, None, json!([]), None, None);
    row["offers"] = json!([{"environment": "prod", "version": TAG, "refusal": null}]);
    r.board("nostg", &row);
    let f = r.follow("nostg").await;
    assert_eq!(
        states(&f),
        [
            ("build".to_string(), "success".to_string()),
            ("published".to_string(), "published".to_string()),
            ("production".to_string(), "ready".to_string()),
        ]
    );
    // An offer for another version is not this release's: the board has not
    // caught up, so production waits (and the page keeps reading).
    row["offers"] = json!([{"environment": "prod", "version": "v1.0.0", "refusal": null}]);
    r.board("nostg", &row);
    assert_eq!(st(&r.follow("nostg").await, "production"), "waiting");
    // Live already.
    row["production"] = json!({"version": TAG, "sha": "a1".repeat(20)});
    r.board("nostg", &row);
    assert_eq!(st(&r.follow("nostg").await, "production"), "live");
    // A service with no deploy table has no production stage.
    r.tagged("nodeploy", TAG, &c, 2);
    let f = r.follow("nodeploy").await;
    assert_eq!(st(&f, "production"), "absent");
}

#[tokio::test]
async fn a_service_with_no_staging_shows_a_failed_run_after_publication_as_build_failed() {
    let r = Rig::follow_named("follow_nostg_failed").await;
    let c = "e".repeat(40);
    r.tagged("nostg", TAG, &c, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    let f = r.follow("nostg").await;
    let b = stage(&f, "build");
    assert_eq!(b["state"], "failed");
    assert_eq!(b["run_url"], run_link("nostg", 9005));
    // The release is out and stays shown as published.
    assert_eq!(st(&f, "published"), "published");
}

fn running_run(r: &Rig, commit: &str, conclusion: Option<&str>) {
    let mut runs = recorded_runs(&"c".repeat(40));
    runs[0].head_sha = commit.to_string();
    if let Some(c) = conclusion {
        runs[0].status = "completed".into();
        runs[0].conclusion = Some(c.into());
    }
    *r.fake.workflow_runs.lock().unwrap() = runs;
}

#[tokio::test]
async fn with_staging_the_run_after_publication_belongs_to_staging() {
    let r = Rig::follow_named("follow_staging").await;
    let c = "c".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    running_run(&r, &c, None);
    // Published, the run still running, staging deploying.
    r.board(
        "stg",
        &board_row(
            None,
            None,
            json!([{"environment": "staging", "version": TAG, "state": "in_progress"}]),
            None,
            Some("not_passed_staging"),
        ),
    );
    let f = r.follow("stg").await;
    assert_eq!(
        states(&f),
        [
            ("build".into(), "success".into()),
            ("published".into(), "published".into()),
            ("staging".into(), "deploying".into()),
            ("smoke".into(), "waiting".into()),
            ("production".into(), "refused".into()),
        ]
    );
    assert_eq!(stage(&f, "staging")["version"], TAG);
    assert_eq!(stage(&f, "production")["refusal"], "not_passed_staging");
    // Before publication the build follows the run.
    *r.fake.release.lock().unwrap() = None;
    assert_eq!(st(&r.follow("stg").await, "build"), "running");
}

#[tokio::test]
async fn a_failed_smoke_reads_as_smoke_failed_never_as_build_failed() {
    let r = Rig::follow_named("follow_smoke_failed").await;
    let c = "c".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    running_run(&r, &c, Some("failure"));
    r.board(
        "stg",
        &board_row(
            Some(TAG),
            Some("failure"),
            json!([]),
            None,
            Some("not_passed_staging"),
        ),
    );
    let f = r.follow("stg").await;
    assert_eq!(st(&f, "build"), "success");
    assert_eq!(st(&f, "staging"), "live");
    let s = stage(&f, "smoke");
    assert_eq!(s["state"], "failed");
    assert_eq!(s["run_url"], run_link("stg", 9003));
    // The refusal of production is an answer of its own and is kept.
    assert_eq!(st(&f, "production"), "refused");
    // An error status is a failure too.
    r.board(
        "stg",
        &board_row(
            Some(TAG),
            Some("error"),
            json!([]),
            None,
            Some("not_passed_staging"),
        ),
    );
    assert_eq!(st(&r.follow("stg").await, "smoke"), "failed");
}

#[tokio::test]
async fn a_failed_run_with_staging_not_live_reads_as_staging_failed() {
    let r = Rig::follow_named("follow_staging_failed").await;
    let c = "c".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    running_run(&r, &c, Some("failure"));
    r.board("stg", &board_row(None, None, json!([]), None, None));
    let f = r.follow("stg").await;
    assert_eq!(st(&f, "build"), "success");
    let s = stage(&f, "staging");
    assert_eq!(s["state"], "failed");
    assert_eq!(s["run_url"], run_link("stg", 9003));
    // After the failure, what has no final answer is skipped.
    assert_eq!(st(&f, "smoke"), "skipped");
    assert_eq!(st(&f, "production"), "skipped");
    assert_eq!(st(&f, "published"), "published");
}

#[tokio::test]
async fn a_failed_run_with_staging_live_and_smoke_passed_is_a_build_failure() {
    // For example the step that adds the macOS file after staging.
    let r = Rig::follow_named("follow_late_failure").await;
    let c = "c".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    running_run(&r, &c, Some("failure"));
    r.board(
        "stg",
        &board_row(Some(TAG), Some("success"), json!([]), None, None),
    );
    let f = r.follow("stg").await;
    let b = stage(&f, "build");
    assert_eq!(b["state"], "failed");
    assert_eq!(b["run_url"], run_link("stg", 9003));
    assert_eq!(st(&f, "staging"), "live");
    assert_eq!(st(&f, "smoke"), "passed");
    assert_eq!(st(&f, "published"), "published");
    // Production is not offered after a failure in the run.
    assert_eq!(st(&f, "production"), "skipped");
}

#[tokio::test]
async fn a_run_that_fails_before_publication_skips_everything_after_it() {
    let r = Rig::follow_named("follow_early_failure").await;
    let c = "e".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    r.board("stg", &board_row(None, None, json!([]), None, None));
    let f = r.follow("stg").await;
    assert_eq!(
        states(&f),
        [
            ("build".into(), "failed".into()),
            ("published".into(), "skipped".into()),
            ("staging".into(), "skipped".into()),
            ("smoke".into(), "skipped".into()),
            ("production".into(), "skipped".into()),
        ]
    );
    assert_eq!(stage(&f, "build")["run_url"], run_link("stg", 9005));
    assert!(stage(&f, "published").get("files").is_none());
}

#[tokio::test]
async fn staging_smoke_and_production_ready_come_from_the_board() {
    let r = Rig::follow_named("follow_all_passed").await;
    let c = "d".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    // Smoke pending is "running"; smoke from the staging entry when the
    // latest release is another tag.
    let mut row = board_row(
        Some(TAG),
        Some("pending"),
        json!([]),
        None,
        Some("not_passed_staging"),
    );
    r.board("stg", &row);
    assert_eq!(st(&r.follow("stg").await, "smoke"), "running");
    row["latest_release"] = json!({"tag": "v9.0.0", "staging_smoke": "failure"});
    row["staging"]["smoke"] = json!("success");
    r.board("stg", &row);
    assert_eq!(st(&r.follow("stg").await, "smoke"), "passed");
    row["staging"]["smoke"] = json!("something-new");
    r.board("stg", &row);
    // A status the hub does not know does not parse: nothing is guessed.
    let f = r.follow("stg").await;
    assert_eq!(
        (st(&f, "staging"), st(&f, "smoke"), st(&f, "production")),
        ("unknown".into(), "unknown".into(), "unknown".into())
    );
    let row = board_row(Some(TAG), Some("success"), json!([]), None, None);
    r.board("stg", &row);
    let f = r.follow("stg").await;
    assert_eq!(
        states(&f),
        [
            ("build".into(), "success".into()),
            ("published".into(), "published".into()),
            ("staging".into(), "live".into()),
            ("smoke".into(), "passed".into()),
            ("production".into(), "ready".into()),
        ]
    );
    // A refusal name the hub does not know is unknown; a known one is kept.
    let row = board_row(Some(TAG), Some("success"), json!([]), None, Some("made_up"));
    r.board("stg", &row);
    assert_eq!(st(&r.follow("stg").await, "production"), "unknown");
    // A body that is not JSON at all gives unknown, never an error.
    r.board_text("stg", "not json");
    let reply = r.get("?service=stg&fresh=1").await;
    assert_eq!(reply.status, StatusCode::OK);
    let f = reply.json()["follow"].clone();
    assert_eq!(
        (st(&f, "staging"), st(&f, "smoke"), st(&f, "production")),
        ("unknown".into(), "unknown".into(), "unknown".into())
    );
}

#[tokio::test]
async fn once_the_release_is_final_the_follow_makes_no_more_reads() {
    let r = Rig::follow_named("follow_stop").await;
    let c = "d".repeat(40);
    r.tagged("nostg", TAG, &c, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    let first = r.follow("nostg").await;
    let second = r.follow("nostg").await;
    assert_eq!(first, second);
    assert_eq!(st(&second, "build"), "success");
    assert_eq!(
        stage(&second, "published")["files"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(r.fake.count("workflow_runs"), 1);
    assert_eq!(r.fake.count("release_by_tag"), 1);
    // A newer tag is read again, and replaces the entry.
    r.tagged("nostg", "v2.15.0", &"b".repeat(40), 2);
    let f = r.follow("nostg").await;
    assert_eq!(f["tag"], "v2.15.0");
    assert_eq!(r.fake.count("workflow_runs"), 2);
}

#[tokio::test]
async fn a_failure_is_never_final_so_a_rerun_shows_on_the_next_preview() {
    let r = Rig::follow_named("follow_rerun").await;
    let c = "e".repeat(40);
    r.tagged("nostg", TAG, &c, 1);
    *r.fake.workflow_runs.lock().unwrap() = recorded_runs(&c);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    assert_eq!(st(&r.follow("nostg").await, "build"), "failed");
    assert_eq!(st(&r.follow("nostg").await, "build"), "failed");
    assert_eq!(r.fake.count("workflow_runs"), 2);
    assert_eq!(r.fake.count("release_by_tag"), 2);
    // The same run id, re-run and now green.
    let mut runs = recorded_runs(&c);
    runs[0].conclusion = Some("success".into());
    *r.fake.workflow_runs.lock().unwrap() = runs;
    assert_eq!(st(&r.follow("nostg").await, "build"), "success");
    assert_eq!(st(&r.follow("nostg").await, "build"), "success");
    assert_eq!(r.fake.count("workflow_runs"), 3);
}

#[tokio::test]
async fn a_release_that_is_published_but_whose_run_is_not_done_is_read_again() {
    let r = Rig::follow_named("follow_not_final").await;
    let c = "c".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    *r.fake.release.lock().unwrap() = Some(recorded_release("v2.14.0"));
    running_run(&r, &c, None);
    r.follow("stg").await;
    r.follow("stg").await;
    assert_eq!(r.fake.count("workflow_runs"), 2);
}

#[tokio::test]
async fn when_the_tags_read_fails_no_second_round_read_is_made() {
    let r = Rig::follow_named("follow_tags_fail").await;
    let ok = r.get("?service=stg&fresh=1").await;
    let status = ok.status;
    assert_eq!(status, StatusCode::OK);
    assert!(r.fake.count("compare") > 0);
    // The same answer as a failed default head gives.
    *r.fake.read_error.lock().unwrap() = true;
    let by_head = r.get("?service=stg&fresh=1").await;
    *r.fake.read_error.lock().unwrap() = false;
    *r.fake.tags_fail.lock().unwrap() = true;
    let before = r.fake.calls().len();
    let by_tags = r.get("?service=stg&fresh=1").await;
    assert_eq!(by_tags.status, by_head.status);
    assert_ne!(by_tags.status, StatusCode::OK);
    assert_eq!(by_tags.json(), by_head.json());
    let second_round = [
        "compare",
        "check_runs",
        "ref_statuses",
        "file_at",
        "commits_since",
        "bump_file_at",
    ];
    for c in &r.fake.calls()[before..] {
        assert!(!second_round.contains(&c.as_str()), "{c} was read");
    }
}

#[tokio::test]
async fn a_failed_first_round_starts_no_follow_read() {
    let r = Rig::follow_named("follow_first_fail").await;
    let c = "c".repeat(40);
    r.tagged("stg", TAG, &c, 1);
    // A run still going is not cached, so every preview reads it again.
    running_run(&r, &c, None);
    let f = r.follow("stg").await;
    assert_eq!(st(&f, "build"), "running");
    assert_eq!(r.fake.count("workflow_runs"), 1);
    assert_eq!(r.fake.count("release_by_tag"), 1);
    // The first round fails: a fresh preview makes neither follow read.
    *r.fake.read_error.lock().unwrap() = true;
    let failed = r.get("?service=stg&fresh=1").await;
    assert_ne!(failed.status, StatusCode::OK);
    assert_eq!(r.fake.count("workflow_runs"), 1);
    assert_eq!(r.fake.count("release_by_tag"), 1);
}
