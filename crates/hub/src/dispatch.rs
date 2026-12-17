//! Dispatch and follow (P2-03): `POST /api/deploys` starts a service's deploy
//! workflow, and a follower reports the run's state on the `deploys` topic.
//!
//! The handler checks everything before it calls GitHub, in this order: the
//! body, the request id, the GitHub App, the service, a repeat of the request
//! id, the stale-data rule, the live commit statuses (production on a service
//! with staging), [`deploy_checks::check`], the attempt limit and the table
//! insert. From the insert to the row's final state the work runs in its own
//! task, so a client that goes away cannot leave a dispatch half recorded.
//!
//! The token that can start a workflow is made for one dispatch inside
//! [`HttpsTransport::dispatch`] and dropped there. Nothing here holds, logs or
//! stores it, or the break-glass reason, a request id, a body or a URL from
//! GitHub. Nothing here reads the system clock: the clock is injected.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use rusqlite::{ErrorCode, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use crate::audit::{Checked, Note, Reason, Routes, StepUp, Summary, Writes, noted};
use crate::auth::{self, Session};
use crate::board::{DeployRow, PROD, STAGING};
use crate::collectors::github::{self, ReleaseStatuses};
use crate::db::{Db, Snapshot};
use crate::deploy_checks::{self, Gate, Refusal, is_release_tag};
use crate::registry::Service;
use crate::sources::SourceError;
use crate::sources::github::GitHub;
use crate::sources::github::RefStatuses;
use crate::sources::github_app::GitHubApp;
use crate::sources::github_rest::{
    Annotation, DispatchError, DispatchInputs, DispatchRequest, DispatchedRun, RestGitHub, RunInfo,
    RunJob, Runs, check_ref,
};
use crate::sources::https::HttpsTransport;
use crate::stream::{Clock, is_stale};

/// The source of the run snapshots.
pub const SOURCE: &str = "runs";
/// A run snapshot's key is `run/{service}/{env}`.
pub const KEY_PREFIX: &str = "run/";
/// The one annotation title the hub reads as "ninja-deploy rolled back".
pub const ROLLBACK_TITLE: &str = "ninja-deploy rolled back";

const BODY_MAX: usize = 4096;
/// Token requests for the whole hub in one minute (the hub's own value).
pub const ATTEMPTS_PER_MINUTE: usize = 10;
/// How often the follower looks at a live run.
pub const FOLLOW_EVERY: Duration = Duration::from_secs(5);
const STATUS_READ_LIMIT: Duration = Duration::from_secs(10);
/// A run snapshot is written again at least this often.
const REPUT_MS: u64 = 60_000;
const DAY_MS: u64 = 86_400_000;
/// Final rows older than this are pruned (the hub's own value).
pub const RETAIN_MS: u64 = 90 * DAY_MS;
/// Final rows past the newest this many are pruned (the hub's own value).
pub const RETAIN_ROWS: i64 = 1000;
/// A live row older than this becomes `lost`.
const MAX_LIVE_AGE_MS: u64 = 35 * DAY_MS;
/// Answers in a row that make a run `lost` or an annotation read give up.
const STREAK: u8 = 3;
const NO_WORKFLOWS: &str = "the GitHub App cannot start workflows yet";

// ---- states ----

/// The hub's own state of a dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Dispatching,
    Queued,
    Waiting,
    Deploying,
    Live,
    Failed,
    RolledBack,
    Refused,
    Lost,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Dispatching => "dispatching",
            RunState::Queued => "queued",
            RunState::Waiting => "waiting",
            RunState::Deploying => "deploying",
            RunState::Live => "live",
            RunState::Failed => "failed",
            RunState::RolledBack => "rolled_back",
            RunState::Refused => "refused",
            RunState::Lost => "lost",
        }
    }

    pub fn parse(text: &str) -> Option<RunState> {
        [
            RunState::Dispatching,
            RunState::Queued,
            RunState::Waiting,
            RunState::Deploying,
            RunState::Live,
            RunState::Failed,
            RunState::RolledBack,
            RunState::Refused,
            RunState::Lost,
        ]
        .into_iter()
        .find(|s| s.as_str() == text)
    }

    pub fn is_final(self) -> bool {
        !matches!(
            self,
            RunState::Dispatching | RunState::Queued | RunState::Waiting | RunState::Deploying
        )
    }
}

// ---- the backend ----

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Everything the handler and the follower ask of GitHub. The real one is
/// [`RealBackend`]; a test gives its own.
pub trait Backend: Send + Sync {
    fn ref_statuses<'a>(
        &'a self,
        repo: &'a str,
        tag: &'a str,
    ) -> Fut<'a, Result<RefStatuses, SourceError>>;
    fn dispatch<'a>(
        &'a self,
        req: &'a DispatchRequest<'a>,
    ) -> Fut<'a, Result<DispatchedRun, DispatchError>>;
    fn run<'a>(&'a self, repo: &'a str, id: u64) -> Fut<'a, Result<RunInfo, SourceError>>;
    fn pending_deployments<'a>(
        &'a self,
        repo: &'a str,
        id: u64,
    ) -> Fut<'a, Result<usize, SourceError>>;
    fn run_jobs<'a>(&'a self, repo: &'a str, id: u64) -> Fut<'a, Result<Vec<RunJob>, SourceError>>;
    fn annotations<'a>(
        &'a self,
        repo: &'a str,
        check_run_id: u64,
    ) -> Fut<'a, Result<Vec<Annotation>, SourceError>>;
}

/// The real backend: its own read client (its own transport, with the read
/// token from the unchanged read sign-in) and its own transport for dispatches.
pub struct RealBackend {
    read: RestGitHub<HttpsTransport>,
    write: HttpsTransport,
}

impl RealBackend {
    pub fn new(app: GitHubApp) -> RealBackend {
        RealBackend {
            read: RestGitHub::new(HttpsTransport::new(app.clone())),
            write: HttpsTransport::new(app),
        }
    }
}

impl Backend for RealBackend {
    fn ref_statuses<'a>(
        &'a self,
        repo: &'a str,
        tag: &'a str,
    ) -> Fut<'a, Result<RefStatuses, SourceError>> {
        Box::pin(self.read.ref_statuses(repo, tag))
    }
    fn dispatch<'a>(
        &'a self,
        req: &'a DispatchRequest<'a>,
    ) -> Fut<'a, Result<DispatchedRun, DispatchError>> {
        Box::pin(self.write.dispatch(req))
    }
    fn run<'a>(&'a self, repo: &'a str, id: u64) -> Fut<'a, Result<RunInfo, SourceError>> {
        Box::pin(self.read.run(repo, id))
    }
    fn pending_deployments<'a>(
        &'a self,
        repo: &'a str,
        id: u64,
    ) -> Fut<'a, Result<usize, SourceError>> {
        Box::pin(self.read.pending_deployments(repo, id))
    }
    fn run_jobs<'a>(&'a self, repo: &'a str, id: u64) -> Fut<'a, Result<Vec<RunJob>, SourceError>> {
        Box::pin(self.read.run_jobs(repo, id))
    }
    fn annotations<'a>(
        &'a self,
        repo: &'a str,
        check_run_id: u64,
    ) -> Fut<'a, Result<Vec<Annotation>, SourceError>> {
        Box::pin(self.read.annotations(repo, check_run_id))
    }
}

// ---- the table ----

/// One row of `dispatches`, as far as the hub reads it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDispatch {
    pub request_id: String,
    pub service: String,
    pub env: String,
    pub version: String,
    pub state: String,
    pub run_id: Option<u64>,
    pub answer_status: Option<u16>,
    pub answer_body: Option<String>,
    pub created_at_ms: i64,
}

/// What `dispatch_set_final` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetFinal {
    /// The row changed state.
    pub changed: bool,
    /// The row changed, but its line could not be queued.
    pub line_failed: bool,
}

/// What `dispatch_insert` found.
#[derive(Debug)]
pub enum Inserted {
    New,
    /// The request id is already there.
    Repeat(StoredDispatch),
    /// Another dispatch for the service and environment is live.
    Live,
}

const FINAL_SQL: &str = "('live','failed','rolled_back','refused','lost')";
const LIVE_SQL: &str = "('dispatching','queued','waiting','deploying')";
const COLS: &str = "request_id, service, env, version, state, run_id, answer_status, \
                    answer_body, created_at_ms";

fn stored(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredDispatch> {
    Ok(StoredDispatch {
        request_id: r.get(0)?,
        service: r.get(1)?,
        env: r.get(2)?,
        version: r.get(3)?,
        state: r.get(4)?,
        run_id: r
            .get::<_, Option<i64>>(5)?
            .and_then(|n| u64::try_from(n).ok()),
        answer_status: r
            .get::<_, Option<i64>>(6)?
            .and_then(|n| u16::try_from(n).ok()),
        answer_body: r.get(7)?,
        created_at_ms: r.get(8)?,
    })
}

fn get_row(
    conn: &rusqlite::Connection,
    request_id: &str,
) -> Result<Option<StoredDispatch>, String> {
    match conn.query_row(
        &format!("SELECT {COLS} FROM dispatches WHERE request_id = ?1"),
        [request_id],
        stored,
    ) {
        Ok(r) => Ok(Some(r)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn ms(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl Db {
    pub fn dispatch_get(&self, request_id: &str) -> Result<Option<StoredDispatch>, String> {
        get_row(&self.lock(), request_id)
    }

    /// Inserts a row in `dispatching`. The insert is the arbiter: a conflict on
    /// the request id gives the row that is there; a conflict on the one-live
    /// index gives `Live`. Final rows past the retention are pruned in the
    /// same transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_insert(
        &self,
        request_id: &str,
        service: &str,
        env: &str,
        version: &str,
        who: Option<i64>,
        now_ms: u64,
    ) -> Result<Inserted, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let inserted = tx.execute(
            "INSERT INTO dispatches (request_id, service, env, version, who, state, \
             created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, 'dispatching', ?6, ?6)",
            params![request_id, service, env, version, who, ms(now_ms)],
        );
        match inserted {
            Ok(_) => {
                tx.execute(
                    &format!(
                        "DELETE FROM dispatches WHERE state IN {FINAL_SQL} AND \
                         (COALESCE(finished_at_ms, updated_at_ms) < ?1 OR request_id NOT IN \
                         (SELECT request_id FROM dispatches WHERE state IN {FINAL_SQL} \
                          ORDER BY COALESCE(finished_at_ms, updated_at_ms) DESC, created_at_ms DESC \
                          LIMIT ?2))"
                    ),
                    params![ms(now_ms.saturating_sub(RETAIN_MS)), RETAIN_ROWS],
                )
                .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                Ok(Inserted::New)
            }
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == ErrorCode::ConstraintViolation =>
            {
                if let Some(row) = get_row(&tx, request_id)? {
                    return Ok(Inserted::Repeat(row));
                }
                // SQLITE_CONSTRAINT_UNIQUE: the one-live index.
                if e.extended_code == 2067 {
                    Ok(Inserted::Live)
                } else {
                    Err("dispatch row refused by the table".into())
                }
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Stores the answer to the call and the state it leaves the row in. Only a
    /// row still in `dispatching` changes.
    pub fn dispatch_answered(
        &self,
        request_id: &str,
        state: RunState,
        run_id: Option<u64>,
        status: u16,
        body: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let finished = state.is_final().then(|| ms(now_ms));
        let n = self
            .lock()
            .execute(
                "UPDATE dispatches SET state = ?2, run_id = ?3, answer_status = ?4, \
                 answer_body = ?5, updated_at_ms = ?6, finished_at_ms = ?7 \
                 WHERE request_id = ?1 AND state = 'dispatching'",
                params![
                    request_id,
                    state.as_str(),
                    run_id.map(ms),
                    i64::from(status),
                    body,
                    ms(now_ms),
                    finished
                ],
            )
            .map_err(|e| e.to_string())?;
        if n == 1 {
            Ok(())
        } else {
            Err("dispatch row is not in dispatching".into())
        }
    }

    pub fn dispatch_set_state(
        &self,
        request_id: &str,
        state: RunState,
        now_ms: u64,
    ) -> Result<(), String> {
        let finished = state.is_final().then(|| ms(now_ms));
        self.lock()
            .execute(
                &format!(
                    "UPDATE dispatches SET state = ?2, updated_at_ms = ?3, finished_at_ms = ?4 \
                     WHERE request_id = ?1 AND state IN {LIVE_SQL}"
                ),
                params![request_id, state.as_str(), ms(now_ms), finished],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// [`dispatch_set_state`](Self::dispatch_set_state) for a final state with
    /// a Discord line: one transaction holds the guarded UPDATE and, only when
    /// exactly one row changed, the outbox INSERT, keyed by request id and
    /// state (a conflict adds nothing). The state change wins: when the INSERT
    /// fails the UPDATE is still committed and the result says so.
    pub fn dispatch_set_final(
        &self,
        request_id: &str,
        state: RunState,
        now_ms: u64,
        line: &str,
    ) -> Result<SetFinal, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let n = tx
            .execute(
                &format!(
                    "UPDATE dispatches SET state = ?2, updated_at_ms = ?3, finished_at_ms = ?3 \
                     WHERE request_id = ?1 AND state IN {LIVE_SQL}"
                ),
                params![request_id, state.as_str(), ms(now_ms)],
            )
            .map_err(|e| e.to_string())?;
        let line_failed = n == 1
            && tx
                .execute(
                    "INSERT INTO discord_outbox (request_id, state, body, queued_at_ms, \
                     next_at_ms) VALUES (?1, ?2, ?3, ?4, ?4) \
                     ON CONFLICT (request_id, state) DO NOTHING",
                    params![request_id, state.as_str(), line, ms(now_ms)],
                )
                .is_err();
        tx.commit().map_err(|e| e.to_string())?;
        Ok(SetFinal {
            changed: n == 1,
            line_failed,
        })
    }

    /// Every row that is not final, oldest first.
    pub fn dispatch_live(&self) -> Result<Vec<StoredDispatch>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {COLS} FROM dispatches WHERE state IN {LIVE_SQL} ORDER BY created_at_ms"
            ))
            .map_err(|e| e.to_string())?;
        stmt.query_map([], stored)
            .and_then(|r| r.collect())
            .map_err(|e| e.to_string())
    }

    /// Rows a dispatch was started for and that did not end in `refused`,
    /// newest first.
    pub fn dispatch_started(&self) -> Result<Vec<StoredDispatch>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {COLS} FROM dispatches WHERE state <> 'refused' \
                 ORDER BY created_at_ms DESC, rowid DESC"
            ))
            .map_err(|e| e.to_string())?;
        stmt.query_map([], stored)
            .and_then(|r| r.collect())
            .map_err(|e| e.to_string())
    }

    /// Rows left in `dispatching` by a stop mid-call become `lost`, with the
    /// answer a repeat of the request gets. It returns how many.
    pub fn dispatch_recover(&self, now_ms: u64) -> Result<usize, String> {
        self.lock()
            .execute(
                "UPDATE dispatches SET state = 'lost', answer_status = 502, answer_body = ?1, \
                 updated_at_ms = ?2, finished_at_ms = ?2 WHERE state = 'dispatching'",
                params![unknown_body(false).to_string(), ms(now_ms)],
            )
            .map_err(|e| e.to_string())
    }
}

// ---- answers ----

/// An answer and the audit note that goes with it.
struct Answer {
    status: StatusCode,
    body: Value,
    reason: Option<Reason>,
    summary: Summary,
}

impl Answer {
    fn into_response(self) -> Response {
        let note = Note {
            who: None,
            reason: self.reason,
            summary: self.summary,
        };
        let mut res = (self.status, axum::Json(self.body)).into_response();
        res.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        noted(res, note)
    }

    fn refused(status: StatusCode, body: Value, reason: Reason, summary: Summary) -> Answer {
        Answer {
            status,
            body,
            reason: Some(reason),
            summary,
        }
    }

    /// A refusal by a check, named by `check` in the body and the row.
    fn check_failed(status: StatusCode, check: &'static str, asked: Summary) -> Answer {
        Answer::refused(
            status,
            json!({"error": check}),
            Reason::CheckFailed,
            asked.text("check", check),
        )
    }
}

fn unknown_body(no_id: bool) -> Value {
    let message = if no_id {
        "GitHub did not say which run it started; check Actions before trying again"
    } else {
        "GitHub did not answer; check Actions before trying again"
    };
    json!({"error": "dispatch_unknown", "message": message})
}

pub(crate) fn run_url(repo: &str, run_id: u64) -> String {
    format!("https://github.com/{repo}/actions/runs/{run_id}")
}

fn valid_request_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The summary of what was asked, as far as it was validated: the service when
/// it resolved, the environment when it is one of the two, the version when it
/// is a release tag. Never the raw text of a field that failed.
fn asked(service: Option<&Service>, env: &str, version: &str) -> Summary {
    let mut s = Summary::new();
    if let Some(c) = service.and_then(Checked::service) {
        s = s.checked("service", c);
    }
    if env == STAGING {
        s = s.text("env", STAGING);
    } else if env == PROD {
        s = s.text("env", PROD);
    }
    if let Some(c) = Checked::version(version) {
        s = s.checked("version", c);
    }
    s
}

fn gate_name(gate: &Gate) -> &'static str {
    match gate {
        Gate::NoGate => "no_gate",
        Gate::Passed => "passed",
        Gate::NoStaging => "no_staging",
        Gate::BreakGlass(_) => "break_glass",
    }
}

pub fn refusal_status(r: Refusal) -> StatusCode {
    match r {
        Refusal::NoDeploy
        | Refusal::Environment
        | Refusal::Version
        | Refusal::NoGate
        | Refusal::BreakGlassReason => StatusCode::UNPROCESSABLE_ENTITY,
        Refusal::AlreadyLive
        | Refusal::UnderWay
        | Refusal::NotPassedStaging
        | Refusal::StatusesUnknown => StatusCode::CONFLICT,
        // The handler answers this one with `auth::step_up_required()`.
        Refusal::StepUpRequired => StatusCode::FORBIDDEN,
    }
}

// ---- the state ----

#[derive(Default)]
struct FollowState {
    /// Answers in a row refused for one run, by request id.
    refused: HashMap<String, u8>,
    /// Passes in a row that could not read a failed run's annotations.
    unread: HashMap<String, u8>,
    pause_until_ms: u64,
    last_put_ms: u64,
    /// The (request id, state) last published for each (service, env).
    published: HashMap<(String, String), (String, String)>,
}

/// The dispatcher and the follower share this.
pub struct Dispatch {
    db: Db,
    clock: Arc<dyn Clock>,
    services: Vec<Service>,
    backend: Option<Arc<dyn Backend>>,
    notify: Notify,
    attempts: Mutex<VecDeque<u64>>,
    follow: Mutex<FollowState>,
    /// Woken after a Discord line is queued. `None`: no webhook, no lines.
    lines: Option<Arc<Notify>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    service: String,
    env: String,
    version: String,
    request_id: String,
    break_glass_reason: Option<String>,
}

/// Everything the dispatch task needs, owned.
struct Job {
    request_id: String,
    repo: String,
    workflow: String,
    git_ref: String,
    service: String,
    env: String,
    version: String,
    break_glass: Option<String>,
    summary: Summary,
    who: Option<i64>,
    /// The `now` the slot was taken with; the give-back must use the same value.
    now_ms: u64,
}

/// What the spawned task gives back.
enum Done {
    Answer(Answer),
    /// The table already had the request id: the handler builds the answer.
    Repeat(Box<StoredDispatch>),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Dispatch {
    pub fn new(
        db: Db,
        clock: Arc<dyn Clock>,
        services: Vec<Service>,
        backend: Option<Arc<dyn Backend>>,
    ) -> Arc<Dispatch> {
        Dispatch::with_lines(db, clock, services, backend, None)
    }

    /// [`new`](Self::new) with the Discord sender's wake. With it, a run that
    /// reaches `live`, `failed` or `rolled_back` queues one line.
    pub fn with_lines(
        db: Db,
        clock: Arc<dyn Clock>,
        services: Vec<Service>,
        backend: Option<Arc<dyn Backend>>,
        lines: Option<Arc<Notify>>,
    ) -> Arc<Dispatch> {
        Arc::new(Dispatch {
            db,
            clock,
            services,
            backend,
            notify: Notify::new(),
            attempts: Mutex::new(VecDeque::new()),
            follow: Mutex::new(FollowState::default()),
            lines,
        })
    }

    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    async fn on_db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> Result<T, String> + Send + 'static,
    ) -> Result<T, ()> {
        let db = self.db.clone();
        match tokio::task::spawn_blocking(move || f(&db)).await {
            Ok(Ok(v)) => Ok(v),
            _ => Err(()),
        }
    }

    fn unavailable(asked: Summary) -> Answer {
        Answer::refused(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "unavailable"}),
            Reason::Unavailable,
            asked.text("check", "database"),
        )
    }

    /// The board row, the default branch and the checks on their freshness. An
    /// `Err` is the fixed name of the refusal.
    fn read_inputs(
        db: &Db,
        service: &Service,
        env: &str,
        now_ms: u64,
    ) -> Result<(DeployRow, String), &'static str> {
        let interval = u64::try_from(github::INTERVAL.as_millis()).unwrap_or(u64::MAX);
        let fresh = |snap: Result<Option<Snapshot>, String>| -> Option<String> {
            let s = snap.ok()??;
            let at = s.fetched_at_ms?;
            let body = s.body?;
            (!is_stale(at, now_ms, interval)).then_some(body)
        };
        let board = fresh(db.snapshot("board", &format!("deploys/{}", service.name)))
            .and_then(|b| serde_json::from_str::<DeployRow>(&b).ok())
            .ok_or("board_stale")?;
        // The board stores the oldest time of its inputs, or "now" when it has
        // none: a row with no GitHub deployments read is not a read row.
        fresh(db.snapshot(
            github::SOURCE,
            &format!("deployments/{}/{env}", service.repo),
        ))
        .ok_or("board_stale")?;
        let repos = fresh(db.snapshot(github::SOURCE, "repos")).ok_or("board_stale")?;
        let branch = serde_json::from_str::<Value>(&repos)
            .ok()
            .and_then(|v| {
                v.as_array()?
                    .iter()
                    .find(|r| r.get("full_name").and_then(Value::as_str) == Some(&service.repo))?
                    .get("default_branch")?
                    .as_str()
                    .map(str::to_string)
            })
            .filter(|b| check_ref(b).is_ok())
            .ok_or("board_stale")?;
        Ok((board, branch))
    }

    /// Gives a reserved slot back (one timestamp equal to `now_ms`).
    fn release_attempt(&self, now_ms: u64) {
        let mut list = lock(&self.attempts);
        if let Some(i) = list.iter().rposition(|t| *t == now_ms) {
            list.remove(i);
        }
    }

    /// Checks the window and takes a slot in one step, so requests that run
    /// at the same time cannot pass the limit together.
    fn take_attempt(&self, now_ms: u64) -> bool {
        let mut list = lock(&self.attempts);
        while list
            .front()
            .is_some_and(|t| now_ms.saturating_sub(*t) >= 60_000)
        {
            list.pop_front();
        }
        if list.len() >= ATTEMPTS_PER_MINUTE {
            return false;
        }
        list.push_back(now_ms);
        true
    }

    /// The answer to a request id the table already has.
    fn repeat(&self, rec: &StoredDispatch, service: &Service, b: &Body) -> Answer {
        let base = asked(Some(service), &b.env, &b.version);
        if rec.service != b.service || rec.env != b.env || rec.version != b.version {
            return Answer::check_failed(StatusCode::CONFLICT, "request_id_reused", base);
        }
        let under_way = || Answer::check_failed(StatusCode::CONFLICT, "under_way", base.clone());
        if rec.state == RunState::Dispatching.as_str() {
            return under_way();
        }
        let (Some(status), Some(body)) = (rec.answer_status, rec.answer_body.as_deref()) else {
            return under_way();
        };
        let (Ok(status), Ok(body)) = (StatusCode::from_u16(status), serde_json::from_str(body))
        else {
            return under_way();
        };
        if status.is_success() {
            let mut s = base.flag("repeat", true);
            if let Some(id) = rec.run_id {
                s = s.int("run_id", i64::try_from(id).unwrap_or(0));
            }
            return Answer {
                status,
                body,
                reason: None,
                summary: s,
            };
        }
        let reason = if status.as_u16() >= 500 {
            Reason::Unavailable
        } else {
            Reason::Other
        };
        Answer::refused(status, body, reason, base.flag("repeat", true))
    }

    async fn handle(self: &Arc<Self>, session: Option<Session>, bytes: &[u8]) -> Response {
        let Ok(b) = serde_json::from_slice::<Body>(bytes) else {
            return bad_request().into_response();
        };
        if !valid_request_id(&b.request_id) {
            return bad_request().into_response();
        }
        let Some(backend) = self.backend.clone() else {
            return Answer::refused(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "github_not_set"}),
                Reason::Unavailable,
                Summary::new().text("check", "github_not_set"),
            )
            .into_response();
        };
        let Some(service) = self.services.iter().find(|s| s.name == b.service) else {
            return Answer::check_failed(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_service",
                asked(None, &b.env, &b.version),
            )
            .into_response();
        };
        let base = asked(Some(service), &b.env, &b.version);
        let now = self.clock.now_ms();

        let rid = b.request_id.clone();
        match self.on_db(move |d| d.dispatch_get(&rid)).await {
            Ok(Some(rec)) => return self.repeat(&rec, service, &b).into_response(),
            Ok(None) => {}
            Err(()) => return Self::unavailable(base).into_response(),
        }

        let deploy = service.deploy.as_ref();
        let env_ok = (b.env == STAGING || b.env == PROD)
            && deploy.is_some_and(|d| d.environments.contains(&b.env));
        let has_staging = deploy.is_some_and(|d| d.environments.iter().any(|e| e == STAGING));
        let mut row = DeployRow {
            service: service.name.clone(),
            repo: service.repo.clone(),
            latest_release: None,
            staging: None,
            production: None,
            in_progress: Vec::new(),
            contract_version: None,
            behind: false,
            mismatch: false,
        };
        let mut branch = String::new();
        let mut statuses: Vec<ReleaseStatuses> = Vec::new();
        // With a bad environment or version `check` refuses first and reads
        // nothing of the row, so nothing is read for it.
        if env_ok && is_release_tag(&b.version) {
            let (svc, env) = (service.clone(), b.env.clone());
            match self
                .on_db(move |d| Ok(Self::read_inputs(d, &svc, &env, now)))
                .await
            {
                Ok(Ok(read)) => (row, branch) = read,
                Err(()) => return Self::unavailable(base).into_response(),
                Ok(Err(_)) => {
                    return Answer::check_failed(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "board_stale",
                        base,
                    )
                    .into_response();
                }
            }
            if b.env == PROD && has_staging {
                let asked_for = backend.ref_statuses(&service.repo, &b.version);
                match tokio::time::timeout(STATUS_READ_LIMIT, asked_for).await {
                    Ok(Ok(s)) => statuses.push(ReleaseStatuses {
                        tag: b.version.clone(),
                        staging_smoke: s.get("staging/smoke").cloned(),
                        prod_deployed: s.get("prod/deployed").cloned(),
                        sha: s.sha,
                    }),
                    _ => {
                        return Answer::check_failed(
                            StatusCode::BAD_GATEWAY,
                            "statuses_unread",
                            base,
                        )
                        .into_response();
                    }
                }
            }
        }

        let step_up_fresh = session
            .as_ref()
            .is_some_and(|s| s.step_up_fresh(i64::try_from(now).unwrap_or(i64::MAX)));
        let request = deploy_checks::Request {
            environment: &b.env,
            version: &b.version,
            step_up_fresh,
            break_glass: b.break_glass_reason.as_deref(),
        };
        let allowed = match deploy_checks::check(service, &row, &statuses, &request) {
            Ok(a) => a,
            Err(Refusal::StepUpRequired) => {
                let note = Note {
                    who: None,
                    reason: Some(Reason::StepUpRequired),
                    summary: base.text("check", Refusal::StepUpRequired.name()),
                };
                return noted(auth::step_up_required(), note);
            }
            Err(r) => {
                let mut a = Answer::check_failed(refusal_status(r), r.name(), base);
                a.body = json!({"error": r.name(), "message": r.meaning()});
                return a.into_response();
            }
        };

        let mut summary = base.text("gate", gate_name(&allowed.gate));
        let mut break_glass = None;
        if let Gate::BreakGlass(reason) = &allowed.gate {
            let (text, cut) = Checked::break_glass(reason);
            summary = summary.checked("reason", text);
            if cut {
                summary = summary.flag("reason_cut", true);
            }
            break_glass = Some(reason.as_str().to_string());
        }
        // Reserve the slot before the insert. The task gives it back when the
        // table refuses the row or the insert fails, so no token request
        // follows.
        if !self.take_attempt(now) {
            return Answer::refused(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error": "rate_limited"}),
                Reason::RateLimited,
                summary,
            )
            .into_response();
        }

        let job = Job {
            request_id: b.request_id.clone(),
            repo: service.repo.clone(),
            workflow: deploy.map(|d| d.workflow.clone()).unwrap_or_default(),
            git_ref: branch,
            service: service.name.clone(),
            env: allowed.environment,
            version: allowed.version,
            break_glass,
            summary: summary.clone(),
            who: session.as_ref().map(Session::passkey_id),
            now_ms: now,
        };
        // The insert and everything after it run in a task that outlives the
        // request: a dropped request cannot leave a row in `dispatching` or
        // lose the slot's give-back.
        let inserted = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let flag = inserted.clone();
        let handle = tokio::spawn(async move { me.insert_and_dispatch(backend, job, &flag).await });
        match handle.await {
            Ok(Done::Answer(answer)) => answer.into_response(),
            Ok(Done::Repeat(rec)) => self.repeat(&rec, service, &b).into_response(),
            Err(_) => {
                if inserted.load(Ordering::SeqCst) {
                    // The task died after it inserted the row: store the end
                    // state. A token may have been asked for, so the slot stays.
                    let (rid, now2) = (b.request_id.clone(), self.clock.now_ms());
                    let body = unknown_body(false).to_string();
                    let _ = self
                        .on_db(move |d| {
                            d.dispatch_answered(&rid, RunState::Lost, None, 502, &body, now2)
                        })
                        .await;
                    self.notify.notify_one();
                } else {
                    // No row of ours and no token request.
                    self.release_attempt(now);
                }
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    unknown_body(false),
                    Reason::Unavailable,
                    summary.flag("maybe_started", true),
                )
                .into_response()
            }
        }
    }

    /// The insert, the slot's give-back when the table refuses the row, and on
    /// a new row the dispatch.
    async fn insert_and_dispatch(
        &self,
        backend: Arc<dyn Backend>,
        job: Job,
        inserted: &AtomicBool,
    ) -> Done {
        let (rid, svc, env, ver) = (
            job.request_id.clone(),
            job.service.clone(),
            job.env.clone(),
            job.version.clone(),
        );
        let (who, now) = (job.who, job.now_ms);
        match self
            .on_db(move |d| d.dispatch_insert(&rid, &svc, &env, &ver, who, now))
            .await
        {
            Ok(Inserted::New) => {
                inserted.store(true, Ordering::SeqCst);
                Done::Answer(self.run_dispatch(backend, job).await)
            }
            Ok(Inserted::Repeat(rec)) => {
                self.release_attempt(now);
                Done::Repeat(Box::new(rec))
            }
            Ok(Inserted::Live) => {
                self.release_attempt(now);
                Done::Answer(Answer::check_failed(
                    StatusCode::CONFLICT,
                    "under_way",
                    job.summary,
                ))
            }
            Err(()) => {
                self.release_attempt(now);
                Done::Answer(Self::unavailable(job.summary))
            }
        }
    }

    /// The token request, the dispatch and the row's final state.
    async fn run_dispatch(&self, backend: Arc<dyn Backend>, job: Job) -> Answer {
        let request = DispatchRequest {
            repo: &job.repo,
            workflow: &job.workflow,
            git_ref: &job.git_ref,
            inputs: DispatchInputs::Deploy {
                env: &job.env,
                version: &job.version,
                break_glass: job.break_glass.as_deref(),
            },
        };
        let result = backend.dispatch(&request).await;
        let s = job.summary.clone();
        let step = |step: &'static str, code: Option<u16>, s: Summary| {
            let s = s.text("step", step);
            match code {
                Some(c) => s.int("github_status", i64::from(c)),
                None => s,
            }
        };
        let (state, run_id, answer) = match result {
            Ok(run) => {
                let id = i64::try_from(run.run_id).unwrap_or(0);
                let body = json!({
                    "request_id": job.request_id, "service": job.service, "env": job.env,
                    "version": job.version, "run_id": run.run_id,
                    "run_url": run_url(&job.repo, run.run_id),
                });
                (
                    RunState::Queued,
                    Some(run.run_id),
                    Answer {
                        status: StatusCode::ACCEPTED,
                        body,
                        reason: None,
                        summary: s.int("run_id", id),
                    },
                )
            }
            Err(DispatchError::AppCannotDispatch(code)) => (
                RunState::Refused,
                None,
                Answer::refused(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error": "app_cannot_dispatch", "message": NO_WORKFLOWS}),
                    Reason::GithubRefused,
                    step("token", Some(code), s),
                ),
            ),
            Err(DispatchError::TokenTooWide) => (
                RunState::Refused,
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "token_refused"}),
                    Reason::GithubRefused,
                    step("token_scope", None, s),
                ),
            ),
            Err(DispatchError::TokenUnavailable(code)) => (
                RunState::Refused,
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "github_unavailable"}),
                    Reason::Unavailable,
                    step("token", code, s),
                ),
            ),
            Err(DispatchError::BadName) => (
                RunState::Refused,
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "github_unavailable"}),
                    Reason::Unavailable,
                    step("dispatch", None, s),
                ),
            ),
            Err(DispatchError::Refused(code)) => (
                RunState::Refused,
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({
                        "error": "dispatch_refused",
                        "message": "GitHub refused the dispatch; nothing was retried",
                    }),
                    Reason::GithubRefused,
                    step("dispatch", Some(code), s),
                ),
            ),
            Err(DispatchError::Unknown(code)) => {
                let no_id = code.is_some_and(|c| (200..300).contains(&c));
                (
                    RunState::Lost,
                    None,
                    Answer::refused(
                        StatusCode::BAD_GATEWAY,
                        unknown_body(no_id),
                        Reason::Unavailable,
                        step("dispatch", code, s).flag("maybe_started", true),
                    ),
                )
            }
        };
        let now = self.clock.now_ms();
        let (rid, body, status) = (
            job.request_id.clone(),
            answer.body.to_string(),
            answer.status.as_u16(),
        );
        let stored = self
            .on_db(move |d| d.dispatch_answered(&rid, state, run_id, status, &body, now))
            .await;
        if stored.is_err() {
            tracing::error!("a dispatch row cannot be updated");
        }
        self.notify.notify_one();
        answer
    }
}

fn bad_request() -> Answer {
    Answer::refused(
        StatusCode::BAD_REQUEST,
        json!({"error": "bad_request"}),
        Reason::BadRequest,
        Summary::new(),
    )
}

async fn post_deploy(State(d): State<Arc<Dispatch>>, req: Request) -> Response {
    let session = req.extensions().get::<Session>().cloned();
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), BODY_MAX).await else {
        return bad_request().into_response();
    };
    d.handle(session, &bytes).await
}

/// `POST /api/deploys`, a declared write route. The board's `GET /api/deploys`
/// shares the path: axum joins the two methods, and the guard looks a route up
/// in the writes only for methods other than GET and HEAD, so a GET is never
/// audited. A fresh passkey check is asked for by the handler, for production
/// only, so the route is not marked step-up.
pub fn router(d: Arc<Dispatch>) -> (Router, Writes) {
    Routes::new()
        .write("/api/deploys", "deploy", StepUp::No, post(post_deploy))
        .with_state(d)
        .into_parts()
}

// ---- the follower ----

/// The decision that reads a rollback: a failure annotation with the one fixed
/// title. Nothing else of an annotation is read.
pub fn is_rollback(annotations: &[Annotation]) -> bool {
    annotations.iter().any(|a| {
        a.title.as_deref() == Some(ROLLBACK_TITLE) && a.level.as_deref() == Some("failure")
    })
}

enum Step {
    Same,
    To(RunState),
    Paused,
}

impl Dispatch {
    /// Turns the rows left in `dispatching` into `lost`. Call it once at start,
    /// before the follower runs. It returns how many rows are not final.
    pub fn resume(&self, now_ms: u64) -> Result<usize, String> {
        let lost = self.db.dispatch_recover(now_ms)?;
        if lost > 0 {
            tracing::warn!(lost, "dispatches interrupted by a stop are marked lost");
        }
        Ok(self.db.dispatch_live()?.len())
    }

    /// One pass of the follower: each live row is read once, state changes are
    /// stored, and the snapshots are published when something changed or 60
    /// seconds have passed. With no live row it makes no GitHub call.
    pub async fn pass(&self, now_ms: u64) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        let Ok(rows) = self.on_db(|d| d.dispatch_live()).await else {
            tracing::error!("live dispatches cannot be read");
            return;
        };
        let mut changed = false;
        for row in rows {
            if lock(&self.follow).pause_until_ms > now_ms {
                break;
            }
            let next = self.follow_one(&*backend, &row, now_ms).await;
            if let Step::To(state) = next {
                let rid = row.request_id.clone();
                let line = self.line_for(&row, state);
                let queued = line.is_some();
                let stored = self
                    .on_db(move |d| match line {
                        Some(text) => d
                            .dispatch_set_final(&rid, state, now_ms, &text)
                            .map(|r| r.line_failed),
                        None => d.dispatch_set_state(&rid, state, now_ms).map(|()| false),
                    })
                    .await;
                if let Ok(line_failed) = stored {
                    if line_failed {
                        tracing::error!("a Discord line cannot be queued");
                    } else if queued && let Some(wake) = &self.lines {
                        wake.notify_one();
                    }
                    changed = true;
                    if state.is_final() {
                        let mut f = lock(&self.follow);
                        f.refused.remove(&row.request_id);
                        f.unread.remove(&row.request_id);
                    }
                    tracing::info!(
                        service = %row.service, env = %row.env, version = %row.version,
                        state = state.as_str(), "a dispatched run changed state"
                    );
                }
            }
        }
        self.publish(now_ms, changed).await;
    }

    /// The Discord line for a row that reaches `state`, when lines are on, the
    /// state is `live`, `failed` or `rolled_back`, and every part checks.
    fn line_for(&self, row: &StoredDispatch, state: RunState) -> Option<String> {
        self.lines.as_ref()?;
        let service = self.services.iter().find(|s| {
            s.name == row.service
                && s.deploy
                    .as_ref()
                    .is_some_and(|d| d.environments.contains(&row.env))
        })?;
        let url = run_url(&service.repo, row.run_id?);
        crate::notify::line(&service.name, &row.env, &row.version, state, &url)
    }

    fn service_repo(&self, row: &StoredDispatch) -> Option<&str> {
        self.services
            .iter()
            .find(|s| {
                s.name == row.service
                    && s.deploy
                        .as_ref()
                        .is_some_and(|d| d.environments.contains(&row.env))
            })
            .map(|s| s.repo.as_str())
    }

    async fn follow_one(&self, backend: &dyn Backend, row: &StoredDispatch, now_ms: u64) -> Step {
        let age = now_ms.saturating_sub(u64::try_from(row.created_at_ms).unwrap_or(0));
        // A dispatch in flight belongs to its handler, which stores the answer;
        // only `resume` turns a row left in `dispatching` by a stop into `lost`.
        if row.state == RunState::Dispatching.as_str() {
            return Step::Same;
        }
        let (Some(repo), Some(run_id)) = (self.service_repo(row), row.run_id) else {
            return Step::To(RunState::Lost);
        };
        if age > MAX_LIVE_AGE_MS {
            return Step::To(RunState::Lost);
        }
        let current = RunState::parse(&row.state);
        let info = match backend.run(repo, run_id).await {
            Ok(i) => {
                lock(&self.follow).refused.remove(&row.request_id);
                i
            }
            Err(SourceError::Refused(_)) => {
                let mut f = lock(&self.follow);
                let n = f.refused.entry(row.request_id.clone()).or_insert(0);
                *n += 1;
                return if *n >= STREAK {
                    Step::To(RunState::Lost)
                } else {
                    Step::Same
                };
            }
            Err(SourceError::RateLimited { retry_after }) => {
                let wait = retry_after
                    .unwrap_or(Duration::from_secs(60))
                    .min(Duration::from_secs(3600));
                lock(&self.follow).pause_until_ms =
                    now_ms.saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
                return Step::Paused;
            }
            Err(_) => return Step::Same,
        };
        let next = match (info.status.as_str(), info.conclusion.as_deref()) {
            ("queued" | "requested" | "pending", _) => RunState::Queued,
            ("waiting", _) => {
                // Waiting is waiting whether this read fails or is empty.
                let _ = backend.pending_deployments(repo, run_id).await;
                RunState::Waiting
            }
            ("in_progress", _) => RunState::Deploying,
            ("completed", Some("success")) => RunState::Live,
            ("completed", Some(_)) => {
                match self.failed_or_rolled_back(backend, row, repo, run_id).await {
                    Some(s) => s,
                    None => return Step::Same,
                }
            }
            _ => return Step::Same,
        };
        if Some(next) == current {
            Step::Same
        } else {
            Step::To(next)
        }
    }

    /// `failed` or `rolled_back` for a run that ended without success. `None`
    /// means the failed job's annotations could not be read yet.
    async fn failed_or_rolled_back(
        &self,
        backend: &dyn Backend,
        row: &StoredDispatch,
        repo: &str,
        run_id: u64,
    ) -> Option<RunState> {
        let read = async {
            let jobs = backend.run_jobs(repo, run_id).await?;
            for job in jobs
                .iter()
                .filter(|j| j.conclusion.as_deref() == Some("failure"))
            {
                if let Some(id) = job.check_run_id
                    && is_rollback(&backend.annotations(repo, id).await?)
                {
                    return Ok::<_, SourceError>(RunState::RolledBack);
                }
            }
            Ok(RunState::Failed)
        };
        match read.await {
            Ok(s) => Some(s),
            Err(_) => {
                let mut f = lock(&self.follow);
                let n = f.unread.entry(row.request_id.clone()).or_insert(0);
                *n += 1;
                (*n >= STREAK).then_some(RunState::Failed)
            }
        }
    }

    /// Puts the latest dispatch of each service and environment in the
    /// `runs` source when it changed, and every 60 seconds whatever changed.
    async fn publish(&self, now_ms: u64, changed: bool) {
        let due = {
            let f = lock(&self.follow);
            changed || now_ms.saturating_sub(f.last_put_ms) >= REPUT_MS || now_ms < f.last_put_ms
        };
        let Ok(rows) = self.on_db(|d| d.dispatch_started()).await else {
            return;
        };
        let mut latest: Vec<&StoredDispatch> = Vec::new();
        for r in &rows {
            let known = self.service_repo(r).is_some();
            if known
                && !latest
                    .iter()
                    .any(|l| l.service == r.service && l.env == r.env)
            {
                latest.push(r);
            }
        }
        let mut puts = Vec::new();
        {
            let mut f = lock(&self.follow);
            for r in &latest {
                let key = (r.service.clone(), r.env.clone());
                let now = (r.request_id.clone(), r.state.clone());
                if due || f.published.get(&key) != Some(&now) {
                    puts.push((*r).clone());
                    f.published.insert(key, now);
                }
            }
            if due {
                f.last_put_ms = now_ms;
            }
        }
        let keys: Vec<String> = latest
            .iter()
            .map(|r| format!("{KEY_PREFIX}{}/{}", r.service, r.env))
            .collect();
        let bodies: Vec<(String, String)> = puts
            .iter()
            .filter_map(|r| {
                let repo = self.service_repo(r)?;
                let id = r.run_id;
                let body = json!({
                    "service": r.service, "env": r.env, "version": r.version,
                    "state": r.state, "run_id": id,
                    "run_url": id.map(|i| run_url(repo, i)),
                    "request_id": r.request_id,
                });
                Some((
                    format!("{KEY_PREFIX}{}/{}", r.service, r.env),
                    body.to_string(),
                ))
            })
            .collect();
        let at = ms(now_ms);
        let stored = self
            .on_db(move |d| {
                for (key, body) in &bodies {
                    d.put_snapshot(SOURCE, key, body, at)?;
                }
                d.prune_snapshots(SOURCE, &keys).map(|_| ())
            })
            .await;
        if stored.is_err() {
            tracing::error!("run snapshots cannot be stored");
        }
    }
}

/// Follows live runs until `stop` turns true: one pass, then a wait of 5
/// seconds or a new dispatch.
pub async fn run_follower(d: Arc<Dispatch>, mut stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow() {
            return;
        }
        d.pass(d.clock.now_ms()).await;
        tokio::select! {
            () = tokio::time::sleep(FOLLOW_EVERY) => {}
            () = d.notify.notified() => {}
            r = stop.changed() => {
                if r.is_err() || *stop.borrow() {
                    return;
                }
            }
        }
    }
}
