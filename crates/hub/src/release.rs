//! Releases from the panel (P3-03): a read-only preview, `POST /api/releases`
//! that makes a signed tag, and a follower that confirms an unsure tag and adds
//! the owner's notes to the GitHub release.
//!
//! The handler checks everything before it signs, in this order: the body and
//! request id, the App, the key and tagger, the service and its `release`
//! table, a repeat of the request id, the notes rule, fresh reads,
//! [`release_rules::check`], the version file at `allowed.commit()` and
//! [`version_file::check`], the attempt limit and the table insert. Only a
//! [`version_file::Matched`] reaches [`signing::sign_tag`]. The contents token
//! is made inside the transport for one step and dropped there.
//!
//! The notes are the owner's text: they go to the table and to GitHub and
//! nowhere else. No log line, error, audit row or `Debug` here holds the key,
//! a token, the notes, a body or a URL from GitHub. Nothing here reads the
//! system clock: the clock is injected.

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
use axum::routing::{get, post};
use rusqlite::{ErrorCode, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use crate::audit::{Checked, Note, Reason, Routes, StepUp, Summary, Writes, noted};
use crate::auth::Session;
use crate::db::Db;
use crate::registry::{ReleaseConfig, Service};
use crate::release_rules::{self, Candidate, Refusal, Version};
use crate::signing::{SignedTag, SigningKey, Tagger, sign_tag};
use crate::sources::SourceError;
use crate::sources::github::{
    BranchHead, BranchRef, CheckRun, CommitTree, CommitsSince, Comparison, FileAt, GhRelease,
    GitHub, PullState, RefStatuses, ReleaseReads, StatusState, Tag, TagRef, WorkflowRun,
    clean_text, is_full_commit_id,
};
use crate::sources::github_app::GitHubApp;
use crate::sources::github_rest::{
    BumpError, BumpOpened, BumpWrite, DispatchError, DispatchRequest, DispatchedRun, RestGitHub,
    RunInfo, Runs, TagMade, WriteError,
};
use crate::sources::https::HttpsTransport;
use crate::stream::Clock;
use crate::version_file::{self, FileRefusal, Matched};

#[path = "bump.rs"]
pub mod bump;
#[path = "release_follow.rs"]
pub mod follow;
#[path = "prerelease.rs"]
pub mod prerelease;

pub const PREVIEWS_PER_MINUTE: usize = 30;
/// Write-token requests a minute for the whole hub: tags, notes and alpha
/// dispatches.
pub const ATTEMPTS_PER_MINUTE: usize = 5;
pub const NOTES_MAX: usize = 8000;
pub const BODY_MAX: usize = 64 * 1024;
pub const READ_LIMIT: Duration = Duration::from_secs(20);
pub const FOLLOW_EVERY: Duration = Duration::from_secs(60);
pub const NOTES_PATCHES_MAX: i64 = 5;
pub const NOTES_GIVE_UP_MS: u64 = 24 * 60 * 60 * 1000;
pub const RELEASE_BODY_MAX: usize = 125_000;
pub const UNCONFIRMED_PASSES: i64 = 3;
pub const RETAIN_MS: u64 = 90 * 24 * 60 * 60 * 1000;
pub const RETAIN_ROWS: i64 = 1000;
pub const VALUE_MAX: usize = 64;
pub const NAME_MAX: usize = 100;
pub const NOT_GREEN_MAX: usize = 50;
pub const NO_TAGS: &str = "the GitHub App cannot create tags yet";
pub const NOT_VERIFIED: &str = "GitHub did not verify the tag's signature; no tag was made";

/// How long a good preview is reused.
pub const PREVIEW_CACHE_MS: u64 = 10_000;

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Everything the handlers and the follower ask of GitHub. The real one is
/// [`RealBackend`]; a test gives its own.
pub trait Backend: Send + Sync {
    fn default_head<'a>(&'a self, repo: &'a str) -> Fut<'a, Result<BranchHead, SourceError>>;
    fn tags<'a>(&'a self, repo: &'a str) -> Fut<'a, Result<Vec<Tag>, SourceError>>;
    fn compare<'a>(
        &'a self,
        repo: &'a str,
        base: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<Comparison, SourceError>>;
    fn check_runs<'a>(
        &'a self,
        repo: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<Vec<CheckRun>, SourceError>>;
    fn ref_statuses<'a>(
        &'a self,
        repo: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<RefStatuses, SourceError>>;
    fn file_at<'a>(
        &'a self,
        repo: &'a str,
        path: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>>;
    fn commits_since<'a>(
        &'a self,
        repo: &'a str,
        base_tag: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<CommitsSince, SourceError>>;
    fn release_by_tag<'a>(
        &'a self,
        repo: &'a str,
        tag: &'a str,
    ) -> Fut<'a, Result<Option<GhRelease>, SourceError>>;
    fn tag_ref<'a>(
        &'a self,
        repo: &'a str,
        tag: &'a str,
    ) -> Fut<'a, Result<Option<TagRef>, SourceError>>;
    /// The push runs of one workflow file for one commit (P3-04), on the read
    /// client. The default is an error, so that a backend that never follows a
    /// release shows the build as unknown.
    fn workflow_runs<'a>(
        &'a self,
        _repo: &'a str,
        _workflow: &'a str,
        _commit: &'a str,
    ) -> Fut<'a, Result<Vec<WorkflowRun>, SourceError>> {
        Box::pin(async { Err(SourceError::Unavailable("not read".into())) })
    }
    fn create_signed_tag<'a>(
        &'a self,
        repo: &'a str,
        signed: &'a SignedTag,
    ) -> Fut<'a, Result<TagMade, WriteError>>;
    fn patch_release_body<'a>(
        &'a self,
        repo: &'a str,
        release_id: u64,
        body: &'a str,
    ) -> Fut<'a, Result<(), WriteError>>;
    /// One run, on the read client.
    fn run<'a>(&'a self, repo: &'a str, id: u64) -> Fut<'a, Result<RunInfo, SourceError>>;
    /// One dispatch with a token made for it alone, on the write transport.
    fn dispatch<'a>(
        &'a self,
        req: &'a DispatchRequest<'a>,
    ) -> Fut<'a, Result<DispatchedRun, DispatchError>>;
    /// A bump file at a commit, capped at 1 MiB, on the read client.
    fn bump_file_at<'a>(
        &'a self,
        repo: &'a str,
        path: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>>;
    /// The tree of a commit, on the read client.
    fn commit_tree<'a>(
        &'a self,
        repo: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<CommitTree, SourceError>>;
    /// A branch, on the read client; `None` is no such branch.
    fn branch_ref<'a>(
        &'a self,
        repo: &'a str,
        branch: &'a str,
    ) -> Fut<'a, Result<Option<BranchRef>, SourceError>>;
    /// A pull request, on the read client.
    fn pull<'a>(&'a self, repo: &'a str, number: u64) -> Fut<'a, Result<PullState, SourceError>>;
    /// The whole bump with one token made for it, on the write transport.
    fn open_bump<'a>(&'a self, write: &'a BumpWrite<'a>) -> Fut<'a, Result<BumpOpened, BumpError>>;
}

/// The real backend: the hub's shared read transport (its token cache and ETag
/// store, also used by the GitHub collector) and its own write transport. Write
/// tokens are made per action and never stored with the read ones.
pub struct RealBackend {
    read: RestGitHub<Arc<HttpsTransport>>,
    write: HttpsTransport,
}

impl RealBackend {
    pub fn new(read: Arc<HttpsTransport>, app: GitHubApp) -> RealBackend {
        RealBackend {
            read: RestGitHub::new(read),
            write: HttpsTransport::new(app),
        }
    }
}

impl Backend for RealBackend {
    fn default_head<'a>(&'a self, repo: &'a str) -> Fut<'a, Result<BranchHead, SourceError>> {
        Box::pin(self.read.default_head(repo))
    }
    fn tags<'a>(&'a self, repo: &'a str) -> Fut<'a, Result<Vec<Tag>, SourceError>> {
        Box::pin(self.read.tags(repo))
    }
    fn compare<'a>(
        &'a self,
        repo: &'a str,
        base: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<Comparison, SourceError>> {
        Box::pin(self.read.compare(repo, base, commit))
    }
    fn check_runs<'a>(
        &'a self,
        repo: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<Vec<CheckRun>, SourceError>> {
        Box::pin(self.read.check_runs(repo, commit))
    }
    fn ref_statuses<'a>(
        &'a self,
        repo: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<RefStatuses, SourceError>> {
        Box::pin(GitHub::ref_statuses(&self.read, repo, commit))
    }
    fn file_at<'a>(
        &'a self,
        repo: &'a str,
        path: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>> {
        Box::pin(self.read.file_at(repo, path, commit))
    }
    fn commits_since<'a>(
        &'a self,
        repo: &'a str,
        base_tag: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<CommitsSince, SourceError>> {
        Box::pin(self.read.commits_since(repo, base_tag, commit))
    }
    fn release_by_tag<'a>(
        &'a self,
        repo: &'a str,
        tag: &'a str,
    ) -> Fut<'a, Result<Option<GhRelease>, SourceError>> {
        Box::pin(self.read.release_by_tag(repo, tag))
    }
    fn tag_ref<'a>(
        &'a self,
        repo: &'a str,
        tag: &'a str,
    ) -> Fut<'a, Result<Option<TagRef>, SourceError>> {
        Box::pin(self.read.tag_ref(repo, tag))
    }
    fn workflow_runs<'a>(
        &'a self,
        repo: &'a str,
        workflow: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<Vec<WorkflowRun>, SourceError>> {
        Box::pin(self.read.workflow_runs(repo, workflow, commit))
    }
    fn create_signed_tag<'a>(
        &'a self,
        repo: &'a str,
        signed: &'a SignedTag,
    ) -> Fut<'a, Result<TagMade, WriteError>> {
        Box::pin(self.write.create_signed_tag(repo, signed))
    }
    fn patch_release_body<'a>(
        &'a self,
        repo: &'a str,
        release_id: u64,
        body: &'a str,
    ) -> Fut<'a, Result<(), WriteError>> {
        Box::pin(self.write.patch_release_body(repo, release_id, body))
    }
    fn run<'a>(&'a self, repo: &'a str, id: u64) -> Fut<'a, Result<RunInfo, SourceError>> {
        Box::pin(self.read.run(repo, id))
    }
    fn dispatch<'a>(
        &'a self,
        req: &'a DispatchRequest<'a>,
    ) -> Fut<'a, Result<DispatchedRun, DispatchError>> {
        Box::pin(self.write.dispatch(req))
    }
    fn bump_file_at<'a>(
        &'a self,
        repo: &'a str,
        path: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<FileAt, SourceError>> {
        Box::pin(self.read.bump_file_at(repo, path, commit))
    }
    fn commit_tree<'a>(
        &'a self,
        repo: &'a str,
        commit: &'a str,
    ) -> Fut<'a, Result<CommitTree, SourceError>> {
        Box::pin(self.read.commit_tree(repo, commit))
    }
    fn branch_ref<'a>(
        &'a self,
        repo: &'a str,
        branch: &'a str,
    ) -> Fut<'a, Result<Option<BranchRef>, SourceError>> {
        Box::pin(self.read.branch_ref(repo, branch))
    }
    fn pull<'a>(&'a self, repo: &'a str, number: u64) -> Fut<'a, Result<PullState, SourceError>> {
        Box::pin(self.read.pull(repo, number))
    }
    fn open_bump<'a>(&'a self, write: &'a BumpWrite<'a>) -> Fut<'a, Result<BumpOpened, BumpError>> {
        Box::pin(self.write.open_bump(write))
    }
}

// ---- the table ----

/// One row of `releases`. `notes` is the owner's text: no `Debug`.
pub struct StoredRelease {
    pub request_id: String,
    pub service: String,
    pub tag: String,
    pub commit_id: String,
    pub state: String,
    pub tag_object: Option<String>,
    pub notes: Option<String>,
    pub notes_state: String,
    pub notes_attempts: i64,
    pub notes_next_at_ms: i64,
    pub passes: i64,
    pub answer_status: Option<u16>,
    pub answer_body: Option<String>,
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
}

/// What `release_insert` found.
pub enum Inserted {
    New,
    Repeat(Box<StoredRelease>),
    /// Another release of the service is `tagging` or `unconfirmed`.
    Live,
}

const COLS: &str = "request_id, service, tag, commit_id, state, tag_object, notes, notes_state, \
                    notes_attempts, notes_next_at_ms, passes, answer_status, answer_body, \
                    created_at_ms, finished_at_ms";

fn stored(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredRelease> {
    Ok(StoredRelease {
        request_id: r.get(0)?,
        service: r.get(1)?,
        tag: r.get(2)?,
        commit_id: r.get(3)?,
        state: r.get(4)?,
        tag_object: r.get(5)?,
        notes: r.get(6)?,
        notes_state: r.get(7)?,
        notes_attempts: r.get(8)?,
        notes_next_at_ms: r.get(9)?,
        passes: r.get(10)?,
        answer_status: r
            .get::<_, Option<i64>>(11)?
            .and_then(|n| u16::try_from(n).ok()),
        answer_body: r.get(12)?,
        created_at_ms: r.get(13)?,
        finished_at_ms: r.get(14)?,
    })
}

fn get_row(conn: &rusqlite::Connection, request_id: &str) -> Result<Option<StoredRelease>, String> {
    match conn.query_row(
        &format!("SELECT {COLS} FROM releases WHERE request_id = ?1"),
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

fn rows(db: &Db, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<StoredRelease>, String> {
    let conn = db.lock();
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    stmt.query_map(args, stored)
        .and_then(|r| r.collect())
        .map_err(|e| e.to_string())
}

impl Db {
    pub fn release_get(&self, request_id: &str) -> Result<Option<StoredRelease>, String> {
        get_row(&self.lock(), request_id)
    }

    /// The newest row of a service.
    pub fn release_latest(&self, service: &str) -> Result<Option<StoredRelease>, String> {
        let mut v = rows(
            self,
            &format!(
                "SELECT {COLS} FROM releases WHERE service = ?1 \
                 ORDER BY created_at_ms DESC, rowid DESC LIMIT 1"
            ),
            &[&service],
        )?;
        Ok(v.pop())
    }

    /// The newest row of a service that is `tagged`.
    pub fn release_latest_tagged(&self, service: &str) -> Result<Option<StoredRelease>, String> {
        let mut v = rows(
            self,
            &format!(
                "SELECT {COLS} FROM releases WHERE service = ?1 AND state = 'tagged' \
                 ORDER BY created_at_ms DESC, rowid DESC LIMIT 1"
            ),
            &[&service],
        )?;
        Ok(v.pop())
    }

    /// Inserts a row in `tagging`. The insert is the arbiter.
    #[allow(clippy::too_many_arguments)]
    pub fn release_insert(
        &self,
        request_id: &str,
        service: &str,
        tag: &str,
        commit_id: &str,
        who: Option<i64>,
        notes: Option<&str>,
        now_ms: u64,
    ) -> Result<Inserted, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let inserted = tx.execute(
            "INSERT INTO releases (request_id, service, tag, commit_id, who, state, notes, \
             created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, 'tagging', ?6, ?7, ?7)",
            params![request_id, service, tag, commit_id, who, notes, ms(now_ms)],
        );
        match inserted {
            Ok(_) => {
                let final_sql = "state IN ('tagged','refused','lost') AND notes_state <> 'pending'";
                tx.execute(
                    &format!(
                        "DELETE FROM releases WHERE {final_sql} AND \
                         (COALESCE(finished_at_ms, updated_at_ms) < ?1 OR request_id NOT IN \
                         (SELECT request_id FROM releases WHERE {final_sql} \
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
                    return Ok(Inserted::Repeat(Box::new(row)));
                }
                if e.extended_code == 2067 {
                    Ok(Inserted::Live)
                } else {
                    Err("release row refused by the table".into())
                }
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Stores the end of the tag work. Only a row still in `tagging` changes.
    pub fn release_answered(
        &self,
        request_id: &str,
        state: &str,
        tag_object: Option<&str>,
        status: u16,
        body: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        self.release_move(
            request_id, "tagging", state, tag_object, status, body, now_ms,
        )
    }

    /// Moves an `unconfirmed` row to `tagged` or `lost`.
    pub fn release_resolved(
        &self,
        request_id: &str,
        state: &str,
        status: u16,
        body: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        self.release_move(request_id, "unconfirmed", state, None, status, body, now_ms)
    }

    #[allow(clippy::too_many_arguments)]
    fn release_move(
        &self,
        request_id: &str,
        from: &str,
        state: &str,
        tag_object: Option<&str>,
        status: u16,
        body: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let finished = (state != "unconfirmed").then(|| ms(now_ms));
        let n = self
            .lock()
            .execute(
                "UPDATE releases SET state = ?3, tag_object = COALESCE(?4, tag_object), \
                 answer_status = ?5, answer_body = ?6, updated_at_ms = ?7, finished_at_ms = ?8, \
                 notes_state = CASE WHEN ?3 = 'tagged' AND notes IS NOT NULL \
                 THEN 'pending' ELSE notes_state END \
                 WHERE request_id = ?1 AND state = ?2",
                params![
                    request_id,
                    from,
                    state,
                    tag_object,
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
            Err("release row is not in the expected state".into())
        }
    }

    /// Counts one more pass that found no ref for an `unconfirmed` row.
    pub fn release_pass(&self, request_id: &str) -> Result<i64, String> {
        let conn = self.lock();
        conn.execute(
            "UPDATE releases SET passes = passes + 1 WHERE request_id = ?1",
            [request_id],
        )
        .map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT passes FROM releases WHERE request_id = ?1",
            [request_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn releases_unconfirmed(&self) -> Result<Vec<StoredRelease>, String> {
        rows(
            self,
            &format!(
                "SELECT {COLS} FROM releases WHERE state = 'unconfirmed' ORDER BY created_at_ms"
            ),
            &[],
        )
    }

    /// Tagged rows whose notes are pending and due.
    pub fn releases_notes_due(&self, now_ms: u64) -> Result<Vec<StoredRelease>, String> {
        rows(
            self,
            &format!(
                "SELECT {COLS} FROM releases WHERE state = 'tagged' AND notes_state = 'pending' \
                 AND notes_next_at_ms <= ?1 ORDER BY created_at_ms"
            ),
            &[&ms(now_ms)],
        )
    }

    /// Sets the notes state of a tagged row.
    pub fn release_notes_set(
        &self,
        request_id: &str,
        notes_state: &str,
        attempts: i64,
        next_at_ms: u64,
        now_ms: u64,
    ) -> Result<(), String> {
        self.lock()
            .execute(
                "UPDATE releases SET notes_state = ?2, notes_attempts = ?3, notes_next_at_ms = ?4, \
                 updated_at_ms = ?5 WHERE request_id = ?1 AND state = 'tagged' \
                 AND notes_state = 'pending'",
                params![
                    request_id,
                    notes_state,
                    attempts,
                    ms(next_at_ms),
                    ms(now_ms)
                ],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Rows left in `tagging` by a stop become `unconfirmed`: the follower
    /// looks for the ref. It returns how many.
    pub fn release_recover(&self, now_ms: u64) -> Result<usize, String> {
        self.lock()
            .execute(
                "UPDATE releases SET state = 'unconfirmed', updated_at_ms = ?1 \
                 WHERE state = 'tagging'",
                [ms(now_ms)],
            )
            .map_err(|e| e.to_string())
    }
}

// ---- answers ----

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

    fn check_failed(status: StatusCode, check: &'static str, asked: Summary) -> Answer {
        Answer::refused(
            status,
            json!({"error": check}),
            Reason::CheckFailed,
            asked.text("check", check),
        )
    }

    fn with_message(mut self, message: &'static str) -> Answer {
        self.body = json!({"error": self.body["error"].clone(), "message": message});
        self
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

fn valid_request_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn tag_url(repo: &str, tag: &str) -> String {
    format!("https://github.com/{repo}/releases/tag/{tag}")
}

/// 422 for a refusal about the request, 409 for one about the repository's
/// state.
pub fn refusal_status(r: Refusal) -> StatusCode {
    match r {
        Refusal::NoRelease | Refusal::Version | Refusal::Commit => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::CONFLICT,
    }
}

fn reason_message(reason: &str) -> &'static str {
    match reason {
        "gpgverify_error" | "gpgverify_unavailable" => {
            "GitHub could not check the signature just now; try again"
        }
        "unknown_key" => "the signing key is not registered on GitHub as a Signing key",
        "bad_email" | "unverified_email" | "no_user" => {
            "the tagger email is not a verified email of the account that holds the signing key"
        }
        _ => NOT_VERIFIED,
    }
}

/// The notes rule: at most [`NOTES_MAX`] characters, no control character
/// but a line feed and a tab; white space at the end goes; empty is none.
fn clean_notes(text: &str) -> Result<Option<String>, ()> {
    if text.chars().count() > NOTES_MAX
        || text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(());
    }
    let t = text.trim_end();
    Ok((!t.is_empty()).then(|| t.to_string()))
}

// ---- the state ----

pub struct Release {
    db: Db,
    clock: Arc<dyn Clock>,
    services: Vec<Service>,
    backend: Option<Arc<dyn Backend>>,
    key: Option<Arc<SigningKey>>,
    tagger: Option<Tagger>,
    attempts: Mutex<VecDeque<u64>>,
    previews: Mutex<VecDeque<u64>>,
    cache: Mutex<PreviewCache>,
    /// The last success-final follow of each service (P3-04), in memory.
    follow_final: Mutex<HashMap<String, follow::FinalFollow>>,
    pause_until_ms: Mutex<u64>,
    notify: Notify,
}

/// Empties a service's cached previews when made and again when dropped, so
/// every way out of the POST leaves none.
struct Forget<'a>(&'a Release, &'a str);

impl<'a> Forget<'a> {
    fn new(r: &'a Release, service: &'a str) -> Forget<'a> {
        r.forget(service);
        Forget(r, service)
    }
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.forget(self.1);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    service: String,
    version: String,
    commit: String,
    request_id: String,
    notes: Option<String>,
}

struct Job {
    request_id: String,
    repo: String,
    service: String,
    matched: Matched,
    notes: Option<String>,
    summary: Summary,
    who: Option<i64>,
    now_ms: u64,
}

enum Done {
    Answer(Box<Answer>),
    Repeat(Box<StoredRelease>),
}

/// What the fresh reads gave.
struct Reads {
    branch: String,
    head: String,
    tags: Vec<Tag>,
    runs: Vec<CheckRun>,
    statuses: RefStatuses,
    on_default: bool,
    /// The version file and the commits since the latest stable tag, read
    /// only for a preview.
    file: Option<FileAt>,
    since: Option<CommitsSince>,
    /// The bump files at the head, read only for a preview and only when the
    /// service has `bump_files`.
    bumps: Vec<FileAt>,
}

/// One GitHub read, with its time in a debug line. `read` is the fixed name of
/// the backend method and holds no value, and `shape` is a fixed path template:
/// no token, ref, version or query value is ever logged.
async fn timed<T>(
    read: &'static str,
    shape: &'static str,
    fut: Fut<'_, Result<T, SourceError>>,
) -> Result<T, SourceError> {
    let start = tokio::time::Instant::now();
    let r = fut.await;
    tracing::debug!(
        read,
        path = shape,
        ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        ok = r.is_ok(),
        "github read"
    );
    r
}

/// The preview's answers kept for [`PREVIEW_CACHE_MS`].
#[derive(Default)]
struct PreviewCache {
    /// (service, version asked) to (when, generation, body).
    entries: HashMap<(String, Option<String>), (u64, u64, Value)>,
    gens: HashMap<String, u64>,
}

impl Release {
    pub fn new(
        db: Db,
        clock: Arc<dyn Clock>,
        services: Vec<Service>,
        backend: Option<Arc<dyn Backend>>,
        key: Option<Arc<SigningKey>>,
        tagger: Option<Tagger>,
    ) -> Arc<Release> {
        Arc::new(Release {
            db,
            clock,
            services,
            backend,
            key,
            tagger,
            attempts: Mutex::new(VecDeque::new()),
            previews: Mutex::new(VecDeque::new()),
            cache: Mutex::new(PreviewCache::default()),
            follow_final: Mutex::new(HashMap::new()),
            pause_until_ms: Mutex::new(0),
            notify: Notify::new(),
        })
    }

    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    /// Whether releases can be made: the App, the key and the tagger.
    pub fn signing_set(&self) -> bool {
        self.backend.is_some() && self.key.is_some() && self.tagger.is_some()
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

    fn window(list: &Mutex<VecDeque<u64>>, now_ms: u64, max: usize) -> bool {
        let mut list = lock(list);
        while list
            .front()
            .is_some_and(|t| now_ms.saturating_sub(*t) >= 60_000)
        {
            list.pop_front();
        }
        if list.len() >= max {
            return false;
        }
        list.push_back(now_ms);
        true
    }

    fn take_attempt(&self, now_ms: u64) -> bool {
        Self::window(&self.attempts, now_ms, ATTEMPTS_PER_MINUTE)
    }

    fn release_attempt(&self, now_ms: u64) {
        let mut list = lock(&self.attempts);
        if let Some(i) = list.iter().rposition(|t| *t == now_ms) {
            list.remove(i);
        }
    }

    /// The reads both the preview and the POST make, for one commit (`None`:
    /// the head of the default branch). All of them are GETs. They run in two
    /// rounds: the default head with the tags, then the rest, which need the
    /// head and the branch. When either of the first two fails, no read of the
    /// second round is made. With `preview` the version file and the commits
    /// since the latest stable tag are read in the second round too. Errors
    /// are taken in the order a one-by-one read would meet them.
    async fn read_for(
        backend: &dyn Backend,
        service: &Service,
        commit: Option<&str>,
        preview: Option<&ReleaseConfig>,
    ) -> Result<Reads, SourceError> {
        let repo = service.repo.as_str();
        let (head, tags) = tokio::join!(
            timed(
                "default_head",
                "/repos/{owner}/{repo}/branches/{branch}",
                backend.default_head(repo)
            ),
            timed("tags", "/repos/{owner}/{repo}/tags", backend.tags(repo)),
        );
        let BranchHead {
            branch,
            commit: head,
        } = head?;
        let commit = commit.map_or_else(|| head.clone(), str::to_string);
        // The tags error is taken here, before the second round makes any read.
        let tags = tags?;
        let latest = preview.and_then(|p| {
            release_rules::stable_tags(&p.tag_pattern, &tags)
                .first()
                .map(|t| t.name.clone())
        });
        let (compared, runs, statuses, file, since, bumps) = tokio::join!(
            timed(
                "compare",
                "/repos/{owner}/{repo}/compare/{base}...{head}",
                backend.compare(repo, &branch, &commit)
            ),
            timed(
                "check_runs",
                "/repos/{owner}/{repo}/commits/{ref}/check-runs",
                backend.check_runs(repo, &commit)
            ),
            timed(
                "ref_statuses",
                "/repos/{owner}/{repo}/commits/{ref}/status",
                backend.ref_statuses(repo, &commit)
            ),
            async {
                match preview {
                    Some(p) => timed(
                        "file_at",
                        "/repos/{owner}/{repo}/contents/{path}",
                        backend.file_at(repo, p.version_file.path.as_str(), &commit),
                    )
                    .await
                    .map(Some),
                    None => Ok(None),
                }
            },
            async {
                match &latest {
                    Some(t) => timed(
                        "commits_since",
                        "/repos/{owner}/{repo}/compare/{base}...{head}",
                        backend.commits_since(repo, t, &commit),
                    )
                    .await
                    .map(Some),
                    None => Ok(None),
                }
            },
            async {
                match preview {
                    Some(p) if !p.bump_files.is_empty() => {
                        Self::read_bump_files(backend, repo, &p.bump_files, &commit).await
                    }
                    _ => Ok(Vec::new()),
                }
            },
        );
        Ok(Reads {
            branch,
            head: commit,
            tags,
            runs: runs?,
            statuses: statuses?,
            on_default: compared?.head_in_base(),
            file: file?,
            since: since?,
            bumps: bumps?,
        })
    }

    fn candidate(r: &Reads) -> Candidate<'_> {
        Candidate {
            commit: &r.head,
            on_default_branch: r.on_default,
            check_runs: &r.runs,
            statuses: &r.statuses,
        }
    }

    fn repeat(&self, rec: &StoredRelease, service: &Service, b: &Body) -> Answer {
        let base = base_summary(service, &b.version, &b.commit);
        if rec.service != b.service || rec.tag != b.version || rec.commit_id != b.commit {
            return Answer::check_failed(StatusCode::CONFLICT, "request_id_reused", base);
        }
        let under_way = || Answer::check_failed(StatusCode::CONFLICT, "under_way", base.clone());
        if rec.state == "tagging" || rec.state == "unconfirmed" && rec.answer_body.is_none() {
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
            return Answer {
                status,
                body,
                reason: None,
                summary: base.flag("repeat", true),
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
        if !valid_request_id(&b.request_id) || !is_full_commit_id(&b.commit) {
            return bad_request().into_response();
        }
        let unavailable = |check: &'static str| {
            Answer::refused(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": check}),
                Reason::Unavailable,
                Summary::new().text("check", check),
            )
            .into_response()
        };
        let Some(backend) = self.backend.clone() else {
            return unavailable("github_not_set");
        };
        let (Some(key), Some(tagger)) = (self.key.clone(), self.tagger.clone()) else {
            return unavailable("signing_not_set");
        };
        let Some(service) = self.services.iter().find(|s| s.name == b.service) else {
            return Answer::check_failed(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_service",
                Summary::new(),
            )
            .into_response();
        };
        // Never `unwrap_or_default()`: a service with no table cannot be released.
        let Some(release) = service.release.as_ref() else {
            return Answer::check_failed(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_release",
                base_summary(service, "", &b.commit),
            )
            .into_response();
        };
        let base = base_summary_for(service, release, &b.version, &b.commit);
        let now = self.clock.now_ms();
        let _forget = Forget::new(self, &service.name);

        let rid = b.request_id.clone();
        match self.on_db(move |d| d.release_get(&rid)).await {
            Ok(Some(rec)) => return self.repeat(&rec, service, &b).into_response(),
            Ok(None) => {}
            Err(()) => return database_unavailable(base).into_response(),
        }

        let Ok(notes) = clean_notes(b.notes.as_deref().unwrap_or("")) else {
            return Answer::refused(
                StatusCode::BAD_REQUEST,
                json!({"error": "bad_request"}),
                Reason::BadRequest,
                base.int("notes_len", len_i64(b.notes.as_deref())),
            )
            .into_response();
        };
        let base = match &notes {
            Some(n) => base.int("notes_len", i64::try_from(n.chars().count()).unwrap_or(0)),
            None => base,
        };

        let read = tokio::time::timeout(
            READ_LIMIT,
            Self::read_for(&*backend, service, Some(&b.commit), None),
        )
        .await;
        let reads = match read {
            Ok(Ok(r)) => r,
            _ => {
                return Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "github_unavailable"}),
                    Reason::Unavailable,
                    base.text("check", "github_unavailable"),
                )
                .into_response();
            }
        };
        let allowed = match release_rules::check(
            service,
            &Self::candidate(&reads),
            &reads.tags,
            &b.version,
        ) {
            Ok(a) => a,
            Err(r) => {
                return Answer::check_failed(refusal_status(r), r.name(), base)
                    .with_message(r.meaning())
                    .into_response();
            }
        };
        let base = match Checked::allowed_tag(&allowed) {
            Some(t) => base.checked("tag", t),
            None => base,
        };

        // The file is read now, at the commit the rules passed, never from the
        // preview.
        let path = release.version_file.path.as_str();
        let file = match tokio::time::timeout(
            READ_LIMIT,
            backend.file_at(&service.repo, path, allowed.commit()),
        )
        .await
        {
            Ok(Ok(f)) => f,
            _ => {
                return Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({
                        "error": "version_file_unread",
                        "message": "the version file could not be read; nothing was tagged",
                    }),
                    Reason::Unavailable,
                    base.text("check", "version_file_unread"),
                )
                .into_response();
            }
        };
        let matched = match version_file::version_of(release.version_file.kind, &file)
            .and_then(|v| version_file::check(&allowed, &v))
        {
            Ok(m) => m,
            Err(fr) => {
                return Answer::check_failed(StatusCode::UNPROCESSABLE_ENTITY, fr.name(), base)
                    .with_message(fr.meaning())
                    .into_response();
            }
        };

        if !self.take_attempt(now) {
            return Answer::refused(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error": "rate_limited"}),
                Reason::RateLimited,
                base,
            )
            .into_response();
        }
        let job = Job {
            request_id: b.request_id.clone(),
            repo: service.repo.clone(),
            service: service.name.clone(),
            matched,
            notes,
            summary: base.clone(),
            who: session.as_ref().map(Session::passkey_id),
            now_ms: now,
        };
        let inserted = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let flag = inserted.clone();
        let handle =
            tokio::spawn(
                async move { me.insert_and_tag(backend, &key, &tagger, job, &flag).await },
            );
        match handle.await {
            Ok(Done::Answer(answer)) => answer.into_response(),
            Ok(Done::Repeat(rec)) => self.repeat(&rec, service, &b).into_response(),
            Err(_) => {
                if inserted.load(Ordering::SeqCst) {
                    let (rid, now2) = (b.request_id.clone(), self.clock.now_ms());
                    let body = unknown_body().to_string();
                    let _ = self
                        .on_db(move |d| {
                            d.release_answered(&rid, "unconfirmed", None, 502, &body, now2)
                        })
                        .await;
                    self.notify.notify_one();
                } else {
                    self.release_attempt(now);
                }
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    unknown_body(),
                    Reason::Unavailable,
                    base.flag("maybe_created", true),
                )
                .into_response()
            }
        }
    }

    async fn insert_and_tag(
        &self,
        backend: Arc<dyn Backend>,
        key: &SigningKey,
        tagger: &Tagger,
        job: Job,
        inserted: &AtomicBool,
    ) -> Done {
        let (rid, svc, tag, commit) = (
            job.request_id.clone(),
            job.service.clone(),
            job.matched.tag().to_string(),
            job.matched.commit().to_string(),
        );
        let (who, now, notes) = (job.who, job.now_ms, job.notes.clone());
        match self
            .on_db(move |d| d.release_insert(&rid, &svc, &tag, &commit, who, notes.as_deref(), now))
            .await
        {
            Ok(Inserted::New) => {
                inserted.store(true, Ordering::SeqCst);
                Done::Answer(Box::new(self.run_tag(&*backend, key, tagger, job).await))
            }
            Ok(Inserted::Repeat(rec)) => {
                self.release_attempt(now);
                Done::Repeat(rec)
            }
            Ok(Inserted::Live) => {
                self.release_attempt(now);
                Done::Answer(Box::new(Answer::check_failed(
                    StatusCode::CONFLICT,
                    "under_way",
                    job.summary,
                )))
            }
            Err(()) => {
                self.release_attempt(now);
                Done::Answer(Box::new(database_unavailable(job.summary)))
            }
        }
    }

    /// The signature, the tag and the row's end state.
    async fn run_tag(
        &self,
        backend: &dyn Backend,
        key: &SigningKey,
        tagger: &Tagger,
        job: Job,
    ) -> Answer {
        let signed = sign_tag(&job.matched, key, tagger, self.clock.now_ms() / 1000);
        let result = backend.create_signed_tag(&job.repo, &signed).await;
        let s = job.summary.clone();
        let step = |step: &'static str, code: Option<u16>, s: Summary| {
            let s = s.text("step", step);
            match code {
                Some(c) => s.int("github_status", i64::from(c)),
                None => s,
            }
        };
        let github = |status: StatusCode, body: Value, s: Summary| {
            Answer::refused(status, body, Reason::GithubRefused, s)
        };
        let down = |s: Summary| {
            Answer::refused(
                StatusCode::BAD_GATEWAY,
                json!({"error": "github_unavailable"}),
                Reason::Unavailable,
                s,
            )
        };
        let tag = signed.tag().to_string();
        let (state, object, answer) = match result {
            Ok(made) => (
                "tagged",
                Some(made.tag_object),
                Answer {
                    status: StatusCode::CREATED,
                    body: json!({
                        "request_id": job.request_id, "service": job.service,
                        "tag": tag, "commit": signed.commit(), "state": "tagged",
                        "tag_url": tag_url(&job.repo, &tag),
                    }),
                    reason: None,
                    summary: s,
                },
            ),
            Err(WriteError::AppCannotTag(code)) => (
                "refused",
                None,
                github(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error": "app_cannot_tag", "message": NO_TAGS}),
                    step("token", Some(code), s),
                ),
            ),
            Err(WriteError::TokenTooWide) => (
                "refused",
                None,
                github(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "token_refused"}),
                    step("token_scope", None, s),
                ),
            ),
            Err(WriteError::TokenUnavailable(code)) => {
                ("refused", None, down(step("token", code, s)))
            }
            Err(WriteError::Refused(code)) => (
                "refused",
                None,
                github(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "tag_refused"}),
                    step("tag", Some(code), s),
                ),
            ),
            Err(WriteError::Unavailable(code)) => ("refused", None, down(step("tag", code, s))),
            Err(WriteError::BadName) => ("refused", None, down(step("tag", None, s))),
            Err(WriteError::NotVerified(reason)) => (
                "refused",
                None,
                github(
                    StatusCode::BAD_GATEWAY,
                    json!({
                        "error": "tag_not_verified", "message": reason_message(reason),
                        "reason": reason,
                    }),
                    step("verify", None, s).text("reason", reason),
                ),
            ),
            Err(WriteError::RefExists) => (
                "refused",
                None,
                github(
                    StatusCode::CONFLICT,
                    json!({"error": "tag_exists"}),
                    step("ref", None, s),
                ),
            ),
            Err(WriteError::RefRuleset(code)) => (
                "refused",
                None,
                github(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "ref_refused", "reason": "ruleset"}),
                    step("ref", Some(code), s).text("reason", "ruleset"),
                ),
            ),
            Err(WriteError::RefRefused(code)) => (
                "refused",
                None,
                github(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "ref_refused"}),
                    step("ref", Some(code), s),
                ),
            ),
            Err(WriteError::Unconfirmed { tag_object, status }) => (
                "unconfirmed",
                Some(tag_object),
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({
                        "error": "ref_unknown", "maybe_created": true,
                        "message": "GitHub did not say whether the tag was made; the hub will look",
                    }),
                    Reason::Unavailable,
                    step("ref", status, s).flag("maybe_created", true),
                ),
            ),
        };
        let now = self.clock.now_ms();
        let (rid, body, status) = (
            job.request_id.clone(),
            answer.body.to_string(),
            answer.status.as_u16(),
        );
        let stored = self
            .on_db(move |d| d.release_answered(&rid, state, object.as_deref(), status, &body, now))
            .await;
        if stored.is_err() {
            tracing::error!("a release row cannot be updated");
        }
        self.notify.notify_one();
        answer
    }
}

fn unknown_body() -> Value {
    json!({
        "error": "ref_unknown", "maybe_created": true,
        "message": "GitHub did not say whether the tag was made; the hub will look",
    })
}

fn len_i64(text: Option<&str>) -> i64 {
    i64::try_from(text.map_or(0, |t| t.chars().count())).unwrap_or(i64::MAX)
}

fn database_unavailable(asked: Summary) -> Answer {
    Answer::refused(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error": "unavailable"}),
        Reason::Unavailable,
        asked.text("check", "database"),
    )
}

/// The service and the commit, as `Checked` values.
fn base_summary(service: &Service, _version: &str, commit: &str) -> Summary {
    let mut s = Summary::new();
    if let Some(c) = Checked::service(service) {
        s = s.checked("service", c);
    }
    if let Some(c) = Checked::commit(commit) {
        s = s.checked("commit", c);
    }
    s
}

/// [`base_summary`] and the version, when the service's pattern accepts it.
fn base_summary_for(
    service: &Service,
    release: &ReleaseConfig,
    version: &str,
    commit: &str,
) -> Summary {
    let s = base_summary(service, version, commit);
    match Checked::pattern_tag(&release.tag_pattern, version) {
        Some(t) => s.checked("tag", t),
        None => s,
    }
}

async fn post_release(State(r): State<Arc<Release>>, req: Request) -> Response {
    let session = req.extensions().get::<Session>().cloned();
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), BODY_MAX).await else {
        return bad_request().into_response();
    };
    r.handle(session, &bytes).await
}

// ---- the preview ----

fn plain_param(v: &str, max: usize) -> bool {
    (1..=max).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `service`, `version` and `fresh` from the raw query. `fresh` is only `1`,
/// once at most. `None` is a refusal.
fn parse_query(query: Option<&str>) -> Option<(String, Option<String>, bool)> {
    let (mut service, mut version, mut fresh) = (None, None, None);
    for part in query?.split('&') {
        let (k, v) = part.split_once('=')?;
        let slot = match k {
            "service" => &mut service,
            "version" => &mut version,
            "fresh" if v != "1" => return None,
            "fresh" => &mut fresh,
            _ => return None,
        };
        if slot.is_some() || !plain_param(v, 64) {
            return None;
        }
        *slot = Some(v.to_string());
    }
    Some((service?, version, fresh.is_some()))
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut res = (status, axum::Json(body.clone())).into_response();
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    res
}

fn error(status: StatusCode, name: &'static str) -> Response {
    json_response(status, &json!({"error": name}))
}

fn not_green(runs: &[CheckRun], statuses: &RefStatuses) -> (Vec<Value>, bool) {
    let mut out = Vec::new();
    let mut add = |name: &str, kind: &str, state: &str| {
        let (name, _) = clean_text(name, NAME_MAX);
        out.push(json!({"name": name, "kind": kind, "state": state}));
    };
    for r in runs {
        if r.status != "completed" {
            add(&r.name, "check_run", "pending");
        } else if !matches!(
            r.conclusion.as_deref(),
            Some("success" | "neutral" | "skipped")
        ) {
            add(&r.name, "check_run", "failed");
        }
    }
    for s in &statuses.statuses {
        match s.state {
            StatusState::Success => {}
            StatusState::Pending => add(&s.context, "status", "pending"),
            _ => add(&s.context, "status", "failed"),
        }
    }
    let cut = out.len() > NOT_GREEN_MAX;
    out.truncate(NOT_GREEN_MAX);
    (out, cut)
}

fn bump(v: &Version, kind: u8) -> Version {
    match kind {
        0 => Version {
            major: v.major,
            minor: v.minor,
            patch: v.patch + 1,
        },
        1 => Version {
            major: v.major,
            minor: v.minor + 1,
            patch: 0,
        },
        _ => Version {
            major: v.major + 1,
            minor: 0,
            patch: 0,
        },
    }
}

/// The outcome of one asked version: `allowed` or a refusal name, and its
/// fixed meaning.
fn outcome(
    service: &Service,
    cand: &Candidate<'_>,
    tags: &[Tag],
    tag: &str,
    file: &Result<String, FileRefusal>,
) -> (&'static str, &'static str) {
    match release_rules::check(service, cand, tags, tag) {
        Err(r) => (r.name(), r.meaning()),
        Ok(allowed) => match file {
            Err(f) => (f.name(), f.meaning()),
            Ok(v) => match version_file::check(&allowed, v) {
                Ok(_) => ("allowed", "the release may be made"),
                Err(f) => (f.name(), f.meaning()),
            },
        },
    }
}

impl Release {
    /// The service's newest request as the preview shows it.
    async fn latest_request_json(&self, service: &str) -> Value {
        let name = service.to_string();
        self.on_db(move |d| d.release_latest(&name))
            .await
            .ok()
            .flatten()
            .map(|r| {
                json!({
                    "request_id": r.request_id, "tag": r.tag, "state": r.state,
                    "notes_state": r.notes_state,
                })
            })
            .unwrap_or(Value::Null)
    }

    /// Empties the service's cached previews and makes a read that began
    /// earlier unable to store its answer.
    fn forget(&self, service: &str) {
        let mut c = lock(&self.cache);
        c.entries.retain(|(s, _), _| s != service);
        *c.gens.entry(service.to_string()).or_insert(0) += 1;
    }

    fn generation(&self, service: &str) -> u64 {
        lock(&self.cache).gens.get(service).copied().unwrap_or(0)
    }

    /// A cached body young enough, whose `latest_request` is still what the
    /// table says. A body that is out of date is dropped.
    async fn cached(&self, service: &str, asked: &Option<String>) -> Option<Value> {
        let key = (service.to_string(), asked.clone());
        let now = self.clock.now_ms();
        let body = {
            let c = lock(&self.cache);
            let (at, _, body) = c.entries.get(&key)?;
            if now.saturating_sub(*at) >= PREVIEW_CACHE_MS {
                return None;
            }
            body.clone()
        };
        if body.get("latest_request") == Some(&self.latest_request_json(service).await)
            && body.pointer("/prerelease/latest_request")
                == Some(&self.latest_prerelease_json(service).await)
            && body.pointer("/bump/latest") == Some(&self.latest_bump_json(service).await)
        {
            Some(body)
        } else {
            self.forget(service);
            None
        }
    }

    /// Keeps a good body, unless the service was forgotten since `epoch`.
    fn store(&self, service: &str, asked: Option<String>, epoch: u64, at: u64, body: &Value) {
        let mut c = lock(&self.cache);
        if c.gens.get(service).copied().unwrap_or(0) != epoch {
            return;
        }
        c.entries
            .retain(|_, (t, _, _)| at.saturating_sub(*t) < PREVIEW_CACHE_MS);
        c.entries
            .insert((service.to_string(), asked), (at, epoch, body.clone()));
    }

    async fn preview(
        &self,
        service: &Service,
        release: &ReleaseConfig,
        asked: Option<String>,
    ) -> Result<Value, SourceError> {
        let backend = self
            .backend
            .clone()
            .ok_or_else(|| SourceError::Unavailable("no backend".into()))?;
        // The follow reads run beside the other reads, never after them. When
        // those fail the follow is dropped, so a read of it that has not yet
        // started is never made.
        let (reads, follow) = tokio::try_join!(
            Self::read_for(&*backend, service, None, Some(release)),
            async { Ok::<Value, SourceError>(self.follow_json(&*backend, service, release).await) },
        )?;
        let pattern = &release.tag_pattern;
        let stable = release_rules::stable_tags(pattern, &reads.tags);
        let latest = stable.first();
        let path = release.version_file.path.as_str();
        let file = reads
            .file
            .as_ref()
            .ok_or_else(|| SourceError::Unavailable("no file".into()))?;
        let value = version_file::version_of(release.version_file.kind, file);
        let since = &reads.since;

        let from = latest.map_or(
            Version {
                major: 0,
                minor: 0,
                patch: 0,
            },
            |t| t.version,
        );
        let proposals: Vec<String> = (0..3).map(|k| pattern.tag_for(&bump(&from, k))).collect();
        // The tag of the version file's own version, so that a merged bump can
        // be released from the card: plain, above the latest stable tag and
        // not one of the three.
        let file_tag = value
            .as_ref()
            .ok()
            .and_then(|t| release_rules::parse_version(t))
            .filter(|v| *v > from)
            .map(|v| pattern.tag_for(&v))
            .filter(|t| !proposals.contains(t));
        let asked_tags = match &asked {
            Some(a) => vec![a.clone()],
            None => proposals.iter().cloned().chain(file_tag.clone()).collect(),
        };
        let cand = Self::candidate(&reads);
        let results: Vec<Value> = asked_tags
            .iter()
            .map(|t| {
                let (name, message) = outcome(service, &cand, &reads.tags, t, &value);
                let fm = value
                    .as_ref()
                    .ok()
                    .map(|v| version_file::matches(pattern, t, v));
                json!({"version": t, "outcome": name, "message": message, "file_matches": fm})
            })
            .collect();
        // `file` is there only when the version file's own tag is offered too.
        let mut proposals_json =
            json!({"patch": proposals[0], "minor": proposals[1], "major": proposals[2]});
        if let Some(t) = &file_tag {
            proposals_json["file"] = json!(t);
        }
        let (green, green_cut) = not_green(&reads.runs, &reads.statuses);
        let (shown, value_cut, refusal) = match &value {
            Ok(v) => {
                let (t, cut) = clean_text(v, VALUE_MAX);
                (Value::String(t), cut, Value::Null)
            }
            Err(f) => (Value::Null, false, json!(f.name())),
        };
        let (commits, total, commits_cut) = match since {
            Some(c) => (
                json!(
                    c.commits
                        .iter()
                        .map(|l| json!({"sha": l.sha, "title": l.title}))
                        .collect::<Vec<_>>()
                ),
                json!(c.total),
                c.total > c.commits.len() as u64,
            ),
            None => (Value::Null, Value::Null, false),
        };
        let latest_request = self.latest_request_json(&service.name).await;
        let prerelease = self.prerelease_json(service, release, &reads, &value).await;
        let bump = self
            .bump_json(
                &service.name,
                release,
                &reads,
                &value,
                latest.map(|t| t.version),
            )
            .await;
        Ok(json!({
            "service": service.name,
            "repo": service.repo,
            "signing_set": self.signing_set(),
            "default_branch": reads.branch,
            "commit": reads.head,
            "latest_stable": latest.map(|t| t.name.clone()),
            "commits": commits,
            "commits_total": total,
            "commits_cut": commits_cut,
            "checks": {"not_green": green, "not_green_cut": green_cut},
            "version_file": {
                "path": path,
                "kind": match release.version_file.kind {
                    version_file::VersionKind::Cargo => "cargo",
                    version_file::VersionKind::Npm => "npm",
                    version_file::VersionKind::Pyproject => "pyproject",
                },
                "value": shown, "value_cut": value_cut, "refusal": refusal,
            },
            "proposals": proposals_json,
            "results": results,
            "latest_request": latest_request,
            "prerelease": prerelease,
            "bump": bump,
            "follow": follow,
        }))
    }
}

async fn get_preview(State(r): State<Arc<Release>>, req: Request) -> Response {
    let Some((name, asked, fresh)) = parse_query(req.uri().query()) else {
        return error(StatusCode::BAD_REQUEST, "bad_request");
    };
    let Some(service) = r.services.iter().find(|s| s.name == name) else {
        return error(StatusCode::NOT_FOUND, "unknown_service");
    };
    let Some(release) = service.release.as_ref() else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "no_release");
    };
    if r.backend.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "github_not_set");
    }
    let start = tokio::time::Instant::now();
    let done = |res: Response, cached: bool| {
        tracing::debug!(
            service = %service.name,
            ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            cached,
            status = res.status().as_u16(),
            "release preview"
        );
        res
    };
    if !fresh && let Some(body) = r.cached(&service.name, &asked).await {
        return done(json_response(StatusCode::OK, &body), true);
    }
    if !Release::window(&r.previews, r.clock.now_ms(), PREVIEWS_PER_MINUTE) {
        return done(error(StatusCode::TOO_MANY_REQUESTS, "rate_limited"), false);
    }
    let epoch = r.generation(&service.name);
    let res =
        match tokio::time::timeout(READ_LIMIT, r.preview(service, release, asked.clone())).await {
            Ok(Ok(body)) => {
                r.store(&service.name, asked, epoch, r.clock.now_ms(), &body);
                json_response(StatusCode::OK, &body)
            }
            _ => error(StatusCode::BAD_GATEWAY, "github_unavailable"),
        };
    done(res, false)
}

/// `GET /api/releases` (the preview, not audited) and `POST /api/releases`
/// (a declared write, step-up always).
pub fn router(r: Arc<Release>) -> (Router, Writes) {
    let (writes_router, writes) = Routes::new()
        .write(
            "/api/releases",
            "release",
            StepUp::Required,
            post(post_release),
        )
        .write(
            "/api/releases/prerelease",
            "prerelease",
            StepUp::Required,
            post(prerelease::post_prerelease),
        )
        .write(
            "/api/releases/bump",
            "bump",
            StepUp::Required,
            post(bump::post_bump),
        )
        .with_state(r.clone())
        .into_parts();
    let reads = Router::new()
        .route("/api/releases", get(get_preview))
        .with_state(r);
    (writes_router.merge(reads), writes)
}

// ---- the follower ----

impl Release {
    /// Rows left in `tagging` by a stop become `unconfirmed`.
    pub fn resume(&self, now_ms: u64) -> Result<usize, String> {
        let lost = self.db.prerelease_recover(now_ms)?;
        if lost > 0 {
            tracing::warn!(lost, "alpha requests interrupted by a stop are marked lost");
        }
        let lost = self.db.bump_recover(now_ms)?;
        if lost > 0 {
            tracing::warn!(lost, "bump requests interrupted by a stop are marked lost");
        }
        let n = self.db.release_recover(now_ms)?;
        if n > 0 {
            tracing::warn!(n, "releases interrupted by a stop are checked on GitHub");
        }
        Ok(n)
    }

    fn paused(&self, now_ms: u64) -> bool {
        *lock(&self.pause_until_ms) > now_ms
    }

    fn pause_for(&self, err: &SourceError, now_ms: u64) {
        if let SourceError::RateLimited { retry_after } = err {
            let wait = retry_after.unwrap_or(Duration::from_secs(60)).as_millis();
            *lock(&self.pause_until_ms) = now_ms + u64::try_from(wait).unwrap_or(60_000);
        }
    }

    /// One pass: each unsure tag is looked for, and each pending note is added
    /// when its release exists. With nothing to do it makes no call.
    pub async fn pass(&self, now_ms: u64) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        let Ok(unsure) = self.on_db(|d| d.releases_unconfirmed()).await else {
            tracing::error!("releases cannot be read");
            return;
        };
        for row in unsure {
            if self.paused(now_ms) {
                return;
            }
            self.confirm(&*backend, &row, now_ms).await;
        }
        let Ok(due) = self.on_db(move |d| d.releases_notes_due(now_ms)).await else {
            tracing::error!("releases cannot be read");
            return;
        };
        for row in due {
            if self.paused(now_ms) {
                return;
            }
            self.add_notes(&*backend, &row, now_ms).await;
        }
    }

    fn repo_of(&self, row: &StoredRelease) -> Option<String> {
        self.services
            .iter()
            .find(|s| s.name == row.service)
            .map(|s| s.repo.clone())
    }

    async fn confirm(&self, backend: &dyn Backend, row: &StoredRelease, now_ms: u64) {
        let Some(repo) = self.repo_of(row) else {
            return;
        };
        let rid = row.request_id.clone();
        let lost = |why: &'static str| json!({"error": "tag_lost", "message": why}).to_string();
        let read = backend.tag_ref(&repo, &row.tag).await;
        let (state, status, body) = match read {
            Err(e) => {
                self.pause_for(&e, now_ms);
                return;
            }
            Ok(Some(r)) if row.tag_object.as_deref() == Some(r.sha.as_str()) && r.kind == "tag" => {
                let body = json!({
                    "request_id": row.request_id, "service": row.service, "tag": row.tag,
                    "commit": row.commit_id, "state": "tagged",
                    "tag_url": tag_url(&repo, &row.tag),
                })
                .to_string();
                ("tagged", 201, body)
            }
            Ok(Some(_)) => ("lost", 409, lost("the tag points at something else")),
            Ok(None) if row.tag_object.is_none() => ("lost", 502, lost("no tag was found")),
            Ok(None) => {
                let rid2 = rid.clone();
                let n = self
                    .on_db(move |d| d.release_pass(&rid2))
                    .await
                    .unwrap_or(0);
                if n < UNCONFIRMED_PASSES {
                    return;
                }
                ("lost", 502, lost("no tag was found"))
            }
        };
        let stored = self
            .on_db(move |d| d.release_resolved(&rid, state, status, &body, now_ms))
            .await;
        if stored.is_ok() {
            tracing::info!(service = %row.service, state, "an unsure release was settled");
        }
    }

    async fn add_notes(&self, backend: &dyn Backend, row: &StoredRelease, now_ms: u64) {
        let Some(repo) = self.repo_of(row) else {
            return;
        };
        let Some(notes) = row.notes.clone() else {
            return;
        };
        let len = notes_len(&notes);
        let rid = row.request_id.clone();
        let attempts = row.notes_attempts;
        let set = |state: &'static str, attempts: i64, next: u64| {
            let rid = rid.clone();
            async move {
                let _ = self
                    .on_db(move |d| d.release_notes_set(&rid, state, attempts, next, now_ms))
                    .await;
                if state != "pending" {
                    tracing::info!(state, notes_len = len, "release notes settled");
                }
            }
        };
        let age =
            now_ms.saturating_sub(u64::try_from(row.finished_at_ms.unwrap_or(0)).unwrap_or(0));
        if attempts >= NOTES_PATCHES_MAX || age > NOTES_GIVE_UP_MS {
            set("given_up", attempts, now_ms).await;
            return;
        }
        let existing = match backend.release_by_tag(&repo, &row.tag).await {
            Err(e) => {
                self.pause_for(&e, now_ms);
                return;
            }
            Ok(None) => return,
            Ok(Some(rel)) if rel.tag_name != row.tag || rel.draft => return,
            Ok(Some(rel)) => rel,
        };
        if existing.body.starts_with(&notes) {
            set("added", attempts, now_ms).await;
            return;
        }
        let combined = format!("{notes}\n\n{}", existing.body);
        if combined.chars().count() > RELEASE_BODY_MAX {
            set("given_up", attempts, now_ms).await;
            return;
        }
        if !self.take_attempt(now_ms) {
            return;
        }
        match backend
            .patch_release_body(&repo, existing.id, &combined)
            .await
        {
            Ok(()) => set("added", attempts, now_ms).await,
            Err(_) => {
                let n = attempts + 1;
                if n >= NOTES_PATCHES_MAX {
                    set("given_up", n, now_ms).await;
                } else {
                    let backoff = 60_000u64 << u32::try_from(n.min(10)).unwrap_or(10);
                    set("pending", n, now_ms + backoff).await;
                }
            }
        }
    }
}

fn notes_len(notes: &str) -> usize {
    notes.chars().count()
}

pub async fn run_follower(r: Arc<Release>, mut stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow() {
            return;
        }
        r.pass(r.clock.now_ms()).await;
        r.prerelease_pass(r.clock.now_ms()).await;
        r.bump_pass(r.clock.now_ms()).await;
        tokio::select! {
            () = tokio::time::sleep(FOLLOW_EVERY) => {}
            () = r.notify.notified() => {}
            c = stop.changed() => {
                if c.is_err() || *stop.borrow() {
                    return;
                }
            }
        }
    }
}
