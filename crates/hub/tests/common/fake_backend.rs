//! A scripted GitHub for the dispatcher and the follower: no network.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hub::dispatch::{Backend, Fut};
use hub::sources::SourceError;
use hub::sources::github::{CommitStatus, RefStatuses, StatusState};
use hub::sources::github_rest::{
    Annotation, DispatchError, DispatchInputs, DispatchRequest, DispatchedRun, RunInfo, RunJob,
};
use tokio::sync::Notify;

/// One dispatch as the fake saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub repo: String,
    pub workflow: String,
    pub git_ref: String,
    pub env: String,
    pub version: String,
    pub break_glass: Option<String>,
}

pub struct FakeBackend {
    pub seen: Mutex<Vec<Seen>>,
    pub dispatch_answer: Mutex<Result<DispatchedRun, DispatchError>>,
    /// When set, a dispatch signals `entered` and waits for `release`.
    pub hold: Mutex<bool>,
    /// When set, a dispatch panics inside its future (all locks released).
    pub panic: Mutex<bool>,
    pub entered: Notify,
    pub release: Notify,
    pub statuses: Mutex<Result<RefStatuses, SourceError>>,
    pub status_calls: AtomicUsize,
    pub run: Mutex<Result<RunInfo, SourceError>>,
    pub pending: Mutex<Result<usize, SourceError>>,
    pub jobs: Mutex<Result<Vec<RunJob>, SourceError>>,
    pub annotations: Mutex<Result<Vec<Annotation>, SourceError>>,
    pub run_calls: AtomicUsize,
    pub pending_calls: AtomicUsize,
    pub jobs_calls: AtomicUsize,
    pub annotation_calls: AtomicUsize,
}

pub fn status(state: StatusState) -> CommitStatus {
    CommitStatus {
        context: "x".into(),
        state,
        updated_at: "2026-12-15T10:00:00Z".into(),
    }
}

pub fn statuses_of(smoke: Option<StatusState>) -> RefStatuses {
    let mut statuses = Vec::new();
    if let Some(s) = smoke {
        let mut c = status(s);
        c.context = "staging/smoke".into();
        statuses.push(c);
    }
    RefStatuses {
        sha: "a".repeat(40),
        statuses,
    }
}

impl FakeBackend {
    pub fn new() -> Arc<FakeBackend> {
        Arc::new(FakeBackend {
            seen: Mutex::new(Vec::new()),
            dispatch_answer: Mutex::new(Ok(DispatchedRun { run_id: 7000 })),
            hold: Mutex::new(false),
            panic: Mutex::new(false),
            entered: Notify::new(),
            release: Notify::new(),
            statuses: Mutex::new(Ok(statuses_of(Some(StatusState::Success)))),
            status_calls: AtomicUsize::new(0),
            run: Mutex::new(Ok(RunInfo {
                status: "queued".into(),
                conclusion: None,
                head_sha: None,
            })),
            pending: Mutex::new(Ok(1)),
            jobs: Mutex::new(Ok(Vec::new())),
            annotations: Mutex::new(Ok(Vec::new())),
            run_calls: AtomicUsize::new(0),
            pending_calls: AtomicUsize::new(0),
            jobs_calls: AtomicUsize::new(0),
            annotation_calls: AtomicUsize::new(0),
        })
    }

    pub fn dispatches(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub fn set_run(&self, status: &str, conclusion: Option<&str>) {
        *self.run.lock().unwrap() = Ok(RunInfo {
            status: status.into(),
            conclusion: conclusion.map(str::to_string),
            head_sha: None,
        });
    }

    pub fn calls(&self) -> usize {
        [
            &self.run_calls,
            &self.pending_calls,
            &self.jobs_calls,
            &self.annotation_calls,
            &self.status_calls,
        ]
        .iter()
        .map(|c| c.load(Ordering::SeqCst))
        .sum::<usize>()
            + self.seen.lock().unwrap().len()
    }
}

fn bump(c: &AtomicUsize) {
    c.fetch_add(1, Ordering::SeqCst);
}

impl Backend for FakeBackend {
    fn ref_statuses<'a>(
        &'a self,
        _repo: &'a str,
        _tag: &'a str,
    ) -> Fut<'a, Result<RefStatuses, SourceError>> {
        bump(&self.status_calls);
        let a = self.statuses.lock().unwrap().clone();
        Box::pin(async move { a })
    }

    fn dispatch<'a>(
        &'a self,
        req: &'a DispatchRequest<'a>,
    ) -> Fut<'a, Result<DispatchedRun, DispatchError>> {
        let DispatchInputs::Deploy {
            env,
            version,
            break_glass,
        } = req.inputs
        else {
            panic!("the deploy fake got a flag dispatch");
        };
        self.seen.lock().unwrap().push(Seen {
            repo: req.repo.into(),
            workflow: req.workflow.into(),
            git_ref: req.git_ref.into(),
            env: env.into(),
            version: version.into(),
            break_glass: break_glass.map(str::to_string),
        });
        let hold = *self.hold.lock().unwrap();
        let a = *self.dispatch_answer.lock().unwrap();
        let boom = *self.panic.lock().unwrap();
        Box::pin(async move {
            assert!(!boom, "the fake dispatch panics on request");
            if hold {
                self.entered.notify_one();
                self.release.notified().await;
            }
            a
        })
    }

    fn run<'a>(&'a self, _repo: &'a str, _id: u64) -> Fut<'a, Result<RunInfo, SourceError>> {
        bump(&self.run_calls);
        let a = self.run.lock().unwrap().clone();
        Box::pin(async move { a })
    }

    fn pending_deployments<'a>(
        &'a self,
        _repo: &'a str,
        _id: u64,
    ) -> Fut<'a, Result<usize, SourceError>> {
        bump(&self.pending_calls);
        let a = self.pending.lock().unwrap().clone();
        Box::pin(async move { a })
    }

    fn run_jobs<'a>(
        &'a self,
        _repo: &'a str,
        _id: u64,
    ) -> Fut<'a, Result<Vec<RunJob>, SourceError>> {
        bump(&self.jobs_calls);
        let a = self.jobs.lock().unwrap().clone();
        Box::pin(async move { a })
    }

    fn annotations<'a>(
        &'a self,
        _repo: &'a str,
        _id: u64,
    ) -> Fut<'a, Result<Vec<Annotation>, SourceError>> {
        bump(&self.annotation_calls);
        let a = self.annotations.lock().unwrap().clone();
        Box::pin(async move { a })
    }
}

// ---- a hub over the fake ----

use std::path::PathBuf;

use hub::config::Config;
use serde_json::{Value, json};

use super::{
    FakeRandom, Reply, T0, TestClock, auth_config_text, config_text, post_as,
    secrets_with_setup_code, sign_in,
};

pub const RIOT: &str = "NinjaGoldfinch/riot-proxy";
pub const ADMIN: &str = "NinjaGoldfinch/ninja-admin";
pub const SERVICES: &str = "\n[[service]]\nname = \"riot-proxy\"\nrepo = \"NinjaGoldfinch/riot-proxy\"\n\
deploy = { workflow = \"deploy.yml\", environments = [\"staging\", \"prod\"] }\n\
\n[[service]]\nname = \"ninja-admin\"\nrepo = \"NinjaGoldfinch/ninja-admin\"\n\
deploy = { workflow = \"deploy.yml\", environments = [\"prod\"] }\n\
\n[[service]]\nname = \"plain\"\nrepo = \"NinjaGoldfinch/plain\"\n";

pub struct Rig {
    pub hub: hub::Hub,
    pub clock: Arc<TestClock>,
    pub backend: Arc<FakeBackend>,
    pub path: PathBuf,
    pub cookie: String,
}

/// An id that passes the request id rule.
pub fn rid(n: u32) -> String {
    format!("req-{n:016}")
}

pub fn start_hub(
    path: &std::path::Path,
    clock: &Arc<TestClock>,
    backend: &Arc<FakeBackend>,
    services: &str,
) -> hub::Hub {
    start_hub_with_secrets(path, clock, backend, services, &secrets_with_setup_code())
}

pub fn start_hub_with_secrets(
    path: &std::path::Path,
    clock: &Arc<TestClock>,
    backend: &Arc<FakeBackend>,
    services: &str,
    secrets: &hub::secrets::Secrets,
) -> hub::Hub {
    let text = config_text(path) + &auth_config_text() + services;
    let config = Config::parse(&text, "t").unwrap();
    let b: Arc<dyn Backend> = backend.clone();
    hub::startup_with_backend(&config, secrets, clock.clone(), FakeRandom::new(), Some(b)).unwrap()
}

impl Rig {
    pub async fn new(name: &str) -> Rig {
        Rig::with_secrets(name, &secrets_with_setup_code()).await
    }

    /// A rig whose hub starts with the given secrets (they must hold the
    /// test's setup code, so that sign-in works).
    pub async fn with_secrets(name: &str, secrets: &hub::secrets::Secrets) -> Rig {
        let path = super::test_dir(name).join("hub.sqlite3");
        let clock = TestClock::new(T0);
        let backend = FakeBackend::new();
        let hub = start_hub_with_secrets(&path, &clock, &backend, SERVICES, secrets);
        let cookie = sign_in(&hub).await;
        let rig = Rig {
            hub,
            clock,
            backend,
            path,
            cookie,
        };
        rig.seed(T0);
        rig
    }

    /// A new hub on the same file and clock, as after a restart.
    pub fn reopen(&self, backend: &Arc<FakeBackend>, services: &str) -> Rig {
        self.reopen_with(backend, services, &secrets_with_setup_code())
    }

    /// [`reopen`](Self::reopen) with the given secrets.
    pub fn reopen_with(
        &self,
        backend: &Arc<FakeBackend>,
        services: &str,
        secrets: &hub::secrets::Secrets,
    ) -> Rig {
        Rig {
            hub: start_hub_with_secrets(&self.path, &self.clock, backend, services, secrets),
            clock: self.clock.clone(),
            backend: backend.clone(),
            path: self.path.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// The snapshots a fresh board has: the board rows, the deployments and
    /// the repositories, all read at `at`.
    pub fn seed(&self, at: u64) {
        let at = i64::try_from(at).unwrap();
        let put = |source: &str, key: &str, body: &Value| {
            self.hub
                .db
                .put_snapshot(source, key, &body.to_string(), at)
                .unwrap();
        };
        put(
            "github",
            "repos",
            &json!([
                {"full_name": RIOT, "default_branch": "main"},
                {"full_name": ADMIN, "default_branch": "main"},
            ]),
        );
        for (name, repo, envs) in [
            ("riot-proxy", RIOT, vec!["staging", "prod"]),
            ("ninja-admin", ADMIN, vec!["prod"]),
        ] {
            for env in envs {
                put("github", &format!("deployments/{repo}/{env}"), &json!([]));
            }
            put("board", &format!("deploys/{name}"), &board_row(name, repo));
        }
    }

    pub async fn post(&self, body: &Value) -> Reply {
        post_as(&self.hub.public, "/api/deploys", Some(&self.cookie), body).await
    }

    pub fn conn(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.path).unwrap()
    }

    /// Every audit row, oldest first: (action, outcome, reason, status, summary).
    pub fn audit(&self) -> Vec<(String, String, Option<String>, i64, Value)> {
        let c = self.conn();
        let mut stmt = c
            .prepare("SELECT action, outcome, reason, status, summary FROM audit ORDER BY id")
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

    /// The `deploy` rows only.
    pub fn deploy_rows(&self) -> Vec<(String, Option<String>, i64, Value)> {
        self.audit()
            .into_iter()
            .filter(|r| r.0 == "deploy")
            .map(|r| (r.1, r.2, r.3, r.4))
            .collect()
    }

    /// The state of a dispatch row.
    pub fn state_of(&self, request_id: &str) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT state FROM dispatches WHERE request_id = ?1",
                [request_id],
                |r| r.get(0),
            )
            .ok()
    }
}

pub fn board_row(name: &str, repo: &str) -> Value {
    json!({
        "service": name, "repo": repo, "latest_release": null, "staging": null,
        "production": null, "in_progress": [], "contract_version": null,
        "behind": false, "mismatch": false,
    })
}

pub fn deploy_body(service: &str, env: &str, version: &str, n: u32) -> Value {
    json!({"service": service, "env": env, "version": version, "request_id": rid(n)})
}
