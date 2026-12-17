//! The bump pull request from the panel (P3-05, part 2): `POST
//! /api/releases/bump`, its table, its follower and the preview's `bump`
//! object. All names here are the hub's own and Proposed (docs/ARCHITECTURE.md,
//! "The bump pull request (P3-05)").
//!
//! The hub edits the version file and the service's bump files in memory,
//! then opens a pull request with one short-lived token that can write
//! contents and pull requests on the one repository. It never merges, never
//! deletes and never updates a branch. This module is a child of
//! [`crate::release`] so that it can use that module's private state. Every
//! new error name lives here, not in `release.rs`.
//!
//! No log line, answer, audit row or table row here holds a token, a file's
//! bytes or text from GitHub. The only GitHub text kept is compared, never
//! stored.

use super::*;

use crate::bump_edit::{self, BumpFile};
use crate::release_rules::parse_version;
use crate::sources::github::{BranchRef, CommitTree, PullState};
use crate::sources::github_rest::{
    BumpError, BumpFailure, BumpFileEdit, BumpOpened, BumpStep, BumpWrite, bump_branch_name,
};

/// Rows older than this that are still open are given up as `lost`.
pub const GIVE_UP_MS: u64 = prerelease::GIVE_UP_MS;
/// Refused reads of a pull request in a row before `lost`.
pub const MISSES_MAX: i64 = 3;

const LIVE: &str = "('opening','open')";
const FINAL: &str = "('merged','closed','failed','lost')";

// ---- the refusals ----

/// Why a bump cannot be asked for. It holds no data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BumpRefusal {
    Version,
    BumpFile,
    BumpOpen,
}

impl BumpRefusal {
    pub fn name(self) -> &'static str {
        match self {
            BumpRefusal::Version => "version",
            BumpRefusal::BumpFile => "bump_file",
            BumpRefusal::BumpOpen => "bump_open",
        }
    }

    /// Fixed text. It holds no version, path or number.
    pub fn meaning(self) -> &'static str {
        match self {
            BumpRefusal::Version => "the version file cannot be edited to a higher plain version",
            BumpRefusal::BumpFile => "a bump file is missing, too large or cannot be edited",
            BumpRefusal::BumpOpen => {
                "a bump pull request of this service is already being opened or open"
            }
        }
    }
}

/// Why the edits were refused. The path is from the config.
enum EditFail {
    Version,
    BumpFile(String),
}

/// Edits the version file and each bump file to `new`, in memory. The first
/// path is the version file's.
fn make_edits(
    release: &ReleaseConfig,
    file: Option<&FileAt>,
    bumps: &[FileAt],
    new: Version,
) -> Result<Vec<BumpFileEdit>, EditFail> {
    let kind = release.version_file.kind;
    let Some(FileAt::Found(bytes)) = file else {
        return Err(EditFail::Version);
    };
    let old = version_file::read_version(kind, bytes).map_err(|_| EditFail::Version)?;
    let edited = bump_edit::edit_version_file(kind, bytes, new).map_err(|_| EditFail::Version)?;
    let mut out = vec![BumpFileEdit {
        path: release.version_file.path.as_str().to_string(),
        edited,
    }];
    let name = bump_edit::project_name(bytes);
    for (i, cfg) in release.bump_files.iter().enumerate() {
        let path = cfg.path.as_str().to_string();
        let Some(FileAt::Found(b)) = bumps.get(i) else {
            return Err(EditFail::BumpFile(path));
        };
        match bump_edit::edit_bump_file(cfg.kind, b, &old, new, name.as_deref()) {
            Ok(edited) => out.push(BumpFileEdit { path, edited }),
            Err(_) => return Err(EditFail::BumpFile(path)),
        }
    }
    Ok(out)
}

/// The version the offers start from: the higher of the version file's and
/// the latest stable tag's.
fn offers_from(declared: &Result<String, FileRefusal>, latest: Option<Version>) -> Version {
    let zero = Version {
        major: 0,
        minor: 0,
        patch: 0,
    };
    let file = declared.as_ref().ok().and_then(|t| parse_version(t));
    match (file, latest) {
        (Some(f), Some(l)) => {
            if f > l {
                f
            } else {
                l
            }
        }
        (Some(v), None) | (None, Some(v)) => v,
        (None, None) => zero,
    }
}

// ---- the table ----

/// One row of `bumps`.
#[derive(Debug, Clone)]
pub struct StoredBump {
    pub request_id: String,
    pub service: String,
    pub version: String,
    pub commit_id: String,
    pub branch: String,
    pub state: String,
    pub pr_number: Option<u64>,
    pub bump_commit_id: Option<String>,
    pub failed_step: Option<String>,
    pub branch_left: bool,
    pub checks: Option<String>,
    pub head_changed: bool,
    pub misses: i64,
    pub answer_status: Option<u16>,
    pub answer_body: Option<String>,
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
}

/// What `bump_insert` found.
pub enum BumpInserted {
    New,
    Repeat(Box<StoredBump>),
    /// Another bump of the service is being opened or open.
    Live,
}

const BCOLS: &str = "request_id, service, version, commit_id, branch, state, pr_number, \
                     bump_commit_id, failed_step, branch_left, checks, head_changed, misses, \
                     answer_status, answer_body, created_at_ms, finished_at_ms";

fn bump_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredBump> {
    Ok(StoredBump {
        request_id: r.get(0)?,
        service: r.get(1)?,
        version: r.get(2)?,
        commit_id: r.get(3)?,
        branch: r.get(4)?,
        state: r.get(5)?,
        pr_number: r
            .get::<_, Option<i64>>(6)?
            .and_then(|n| u64::try_from(n).ok()),
        bump_commit_id: r.get(7)?,
        failed_step: r.get(8)?,
        branch_left: r.get::<_, i64>(9)? == 1,
        checks: r.get(10)?,
        head_changed: r.get::<_, i64>(11)? == 1,
        misses: r.get(12)?,
        answer_status: r
            .get::<_, Option<i64>>(13)?
            .and_then(|n| u16::try_from(n).ok()),
        answer_body: r.get(14)?,
        created_at_ms: r.get(15)?,
        finished_at_ms: r.get(16)?,
    })
}

fn bump_rows(db: &Db, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<StoredBump>, String> {
    let conn = db.lock();
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    stmt.query_map(args, bump_row)
        .and_then(|r| r.collect())
        .map_err(|e| e.to_string())
}

fn bump_one(conn: &rusqlite::Connection, request_id: &str) -> Result<Option<StoredBump>, String> {
    match conn.query_row(
        &format!("SELECT {BCOLS} FROM bumps WHERE request_id = ?1"),
        [request_id],
        bump_row,
    ) {
        Ok(r) => Ok(Some(r)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

impl Db {
    pub fn bump_get(&self, request_id: &str) -> Result<Option<StoredBump>, String> {
        bump_one(&self.lock(), request_id)
    }

    /// The newest row of a service.
    pub fn bump_latest(&self, service: &str) -> Result<Option<StoredBump>, String> {
        let mut v = bump_rows(
            self,
            &format!(
                "SELECT {BCOLS} FROM bumps WHERE service = ?1 \
                 ORDER BY created_at_ms DESC, rowid DESC LIMIT 1"
            ),
            &[&service],
        )?;
        Ok(v.pop())
    }

    /// The service's row that is being opened or open.
    pub fn bump_live_for(&self, service: &str) -> Result<Option<StoredBump>, String> {
        let mut v = bump_rows(
            self,
            &format!("SELECT {BCOLS} FROM bumps WHERE service = ?1 AND state IN {LIVE}"),
            &[&service],
        )?;
        Ok(v.pop())
    }

    /// Rows with an open pull request, oldest first.
    pub fn bump_open_rows(&self) -> Result<Vec<StoredBump>, String> {
        bump_rows(
            self,
            &format!("SELECT {BCOLS} FROM bumps WHERE state = 'open' ORDER BY created_at_ms"),
            &[],
        )
    }

    /// Inserts a row in `opening`. The insert is the arbiter. Final rows older
    /// than 90 days or past the newest 1000 are pruned.
    #[allow(clippy::too_many_arguments)]
    pub fn bump_insert(
        &self,
        request_id: &str,
        service: &str,
        version: &str,
        commit_id: &str,
        branch: &str,
        who: Option<i64>,
        now_ms: u64,
    ) -> Result<BumpInserted, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let inserted = tx.execute(
            "INSERT INTO bumps (request_id, service, version, commit_id, branch, who, state, \
             created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'opening', ?7, ?7)",
            params![
                request_id,
                service,
                version,
                commit_id,
                branch,
                who,
                ms(now_ms)
            ],
        );
        match inserted {
            Ok(_) => {
                tx.execute(
                    &format!(
                        "DELETE FROM bumps WHERE state IN {FINAL} AND \
                         (COALESCE(finished_at_ms, updated_at_ms) < ?1 OR request_id NOT IN \
                         (SELECT request_id FROM bumps WHERE state IN {FINAL} \
                          ORDER BY COALESCE(finished_at_ms, updated_at_ms) DESC, created_at_ms DESC \
                          LIMIT ?2))"
                    ),
                    params![ms(now_ms.saturating_sub(RETAIN_MS)), RETAIN_ROWS],
                )
                .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                Ok(BumpInserted::New)
            }
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == ErrorCode::ConstraintViolation =>
            {
                if let Some(row) = bump_one(&tx, request_id)? {
                    return Ok(BumpInserted::Repeat(Box::new(row)));
                }
                if e.extended_code == 2067 {
                    Ok(BumpInserted::Live)
                } else {
                    Err("bump row refused by the table".into())
                }
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Stores the end of the writes. Only a row still `opening` changes.
    #[allow(clippy::too_many_arguments)]
    pub fn bump_answered(
        &self,
        request_id: &str,
        state: &str,
        pr_number: Option<u64>,
        bump_commit: Option<&str>,
        failed_step: Option<&str>,
        branch_left: bool,
        status: u16,
        body: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let finished = (state != "open").then(|| ms(now_ms));
        let n = self
            .lock()
            .execute(
                "UPDATE bumps SET state = ?2, pr_number = ?3, bump_commit_id = ?4, \
                 failed_step = ?5, branch_left = ?6, answer_status = ?7, answer_body = ?8, \
                 updated_at_ms = ?9, finished_at_ms = ?10 \
                 WHERE request_id = ?1 AND state = 'opening'",
                params![
                    request_id,
                    state,
                    pr_number.map(ms),
                    bump_commit,
                    failed_step,
                    i64::from(branch_left),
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
            Err("bump row is not in the expected state".into())
        }
    }

    /// Moves a followed row. Only a row that is `open` changes.
    pub fn bump_follow(
        &self,
        request_id: &str,
        state: &str,
        checks: Option<&str>,
        head_changed: bool,
        now_ms: u64,
    ) -> Result<(), String> {
        let finished = (state != "open").then(|| ms(now_ms));
        self.lock()
            .execute(
                "UPDATE bumps SET state = ?2, checks = COALESCE(?3, checks), head_changed = ?4, \
                 updated_at_ms = ?5, finished_at_ms = ?6 \
                 WHERE request_id = ?1 AND state = 'open'",
                params![
                    request_id,
                    state,
                    checks,
                    i64::from(head_changed),
                    ms(now_ms),
                    finished
                ],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Counts one more refused read of the pull request.
    pub fn bump_miss(&self, request_id: &str) -> Result<i64, String> {
        let conn = self.lock();
        conn.execute(
            "UPDATE bumps SET misses = misses + 1 WHERE request_id = ?1",
            [request_id],
        )
        .map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT misses FROM bumps WHERE request_id = ?1",
            [request_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn bump_clear_misses(&self, request_id: &str) -> Result<(), String> {
        self.lock()
            .execute(
                "UPDATE bumps SET misses = 0 WHERE request_id = ?1 AND misses > 0",
                [request_id],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Rows left `opening` by a stop become `lost`, with the answer a repeat
    /// of the request gets. The branch may exist. It returns how many.
    pub fn bump_recover(&self, now_ms: u64) -> Result<usize, String> {
        self.lock()
            .execute(
                "UPDATE bumps SET state = 'lost', branch_left = 1, answer_status = 502, \
                 answer_body = ?1, updated_at_ms = ?2, finished_at_ms = ?2 \
                 WHERE state = 'opening'",
                params![unknown_bump_body().to_string(), ms(now_ms)],
            )
            .map_err(|e| e.to_string())
    }
}

/// The step is always `unknown`: after a panic or a restart the hub cannot say
/// which step the job had reached. It is never written to `failed_step`.
fn unknown_bump_body() -> Value {
    json!({
        "error": "bump_unknown", "branch_left": true, "step": "unknown",
        "message": "GitHub did not say whether the branch or the pull request was made; \
                    check GitHub and delete the branch by hand if it is not wanted",
    })
}

/// The `409 bump_open` answer, with the open bump's number and, when known, its URL.
fn bump_open_answer(row: &StoredBump, repo: &str, base: Summary) -> Answer {
    let r = BumpRefusal::BumpOpen;
    let mut a = Answer::check_failed(StatusCode::CONFLICT, r.name(), base);
    a.body = json!({"error": r.name(), "message": r.meaning(), "pr_number": row.pr_number});
    if let Some(n) = row.pr_number {
        a.body["pr_url"] = json!(pr_url(repo, n));
    }
    a
}

// ---- the preview ----

fn latest_json(row: Option<StoredBump>) -> Value {
    row.map_or(Value::Null, |r| {
        json!({
            "version": r.version, "branch": r.branch, "state": r.state, "checks": r.checks,
            "head_changed": r.head_changed, "pr_number": r.pr_number,
            "branch_left": r.branch_left,
        })
    })
}

impl Release {
    /// The service's newest bump row as the preview shows it.
    pub(super) async fn latest_bump_json(&self, service: &str) -> Value {
        let name = service.to_string();
        latest_json(
            self.on_db(move |d| d.bump_latest(&name))
                .await
                .ok()
                .flatten(),
        )
    }

    /// The preview's `bump` object, from the reads the preview already made.
    /// It makes no GitHub read and holds only config values, versions written
    /// from numbers, fixed text and the table row.
    pub(super) async fn bump_json(
        &self,
        service: &str,
        release: &ReleaseConfig,
        reads: &Reads,
        declared: &Result<String, FileRefusal>,
        latest: Option<Version>,
    ) -> Value {
        let from = offers_from(declared, latest);
        let offers = [bump(&from, 0), bump(&from, 1), bump(&from, 2)];
        let name = service.to_string();
        let latest_row = self
            .on_db(move |d| d.bump_latest(&name))
            .await
            .ok()
            .flatten();
        let live = latest_row
            .as_ref()
            .is_some_and(|r| r.state == "opening" || r.state == "open");
        let refusal = match make_edits(release, reads.file.as_ref(), &reads.bumps, offers[0]) {
            Err(EditFail::Version) => Some(BumpRefusal::Version),
            Err(EditFail::BumpFile(_)) => Some(BumpRefusal::BumpFile),
            Ok(_) if live => Some(BumpRefusal::BumpOpen),
            Ok(_) => None,
        };
        json!({
            "files": release.bump_files.iter().map(|f| json!({
                "path": f.path.as_str(), "kind": f.kind.name(),
            })).collect::<Vec<_>>(),
            "from": from.text(),
            "offers": {
                "patch": offers[0].text(), "minor": offers[1].text(), "major": offers[2].text(),
            },
            "can_ask": refusal.is_none(),
            "refusal": refusal.map(BumpRefusal::name),
            "message": refusal.map(BumpRefusal::meaning),
            "latest": latest_json(latest_row),
        })
    }
}

// ---- the POST ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BumpBody {
    service: String,
    version: String,
    commit: String,
    request_id: String,
}

struct BumpJob {
    request_id: String,
    repo: String,
    service: String,
    default_branch: String,
    parent: String,
    base_tree: String,
    version: Version,
    branch: String,
    files: Vec<BumpFileEdit>,
    summary: Summary,
    who: Option<i64>,
    now_ms: u64,
}

enum BumpDone {
    Answer(Box<Answer>),
    Repeat(Box<StoredBump>),
}

/// What the fresh reads of a bump gave.
struct BumpReads {
    head: String,
    branch: String,
    tags: Vec<Tag>,
    file: FileAt,
    bumps: Vec<FileAt>,
    tree: CommitTree,
    existing: Option<BranchRef>,
}

fn pr_url(repo: &str, number: u64) -> String {
    format!("https://github.com/{repo}/pull/{number}")
}

fn step_summary(s: Summary, step: BumpStep, code: Option<u16>) -> Summary {
    let s = s.text("step", step.name());
    match code {
        Some(c) => s.int("github_status", i64::from(c)),
        None => s,
    }
}

/// The fixed answer and final state of a stopped bump.
fn failure_answer(err: &BumpError, branch: &str, base: Summary) -> Answer {
    use BumpFailure as F;
    let s = step_summary(base, err.step, err.status).flag("branch_left", err.branch_left);
    let (status, name, message, reason): (StatusCode, &'static str, &'static str, Reason) =
        match err.kind {
            F::AppCannotBump => (
                StatusCode::SERVICE_UNAVAILABLE,
                "app_cannot_bump",
                "the GitHub App cannot write contents and pull requests yet",
                Reason::GithubRefused,
            ),
            F::TokenTooWide => (
                StatusCode::BAD_GATEWAY,
                "token_refused",
                "GitHub granted a wider token than was asked for; nothing was made",
                Reason::GithubRefused,
            ),
            F::Unavailable | F::BadName => (
                StatusCode::BAD_GATEWAY,
                "github_unavailable",
                "GitHub did not answer; nothing was made",
                Reason::Unavailable,
            ),
            F::Refused => (
                StatusCode::BAD_GATEWAY,
                "bump_refused",
                "GitHub refused a write; no branch was made",
                Reason::GithubRefused,
            ),
            F::NotVerified => (
                StatusCode::BAD_GATEWAY,
                "commit_not_verified",
                "GitHub did not verify the commit, or it was not as sent; no branch was made",
                Reason::GithubRefused,
            ),
            F::BranchExists => (
                StatusCode::CONFLICT,
                "branch_exists",
                "the branch already exists; delete it on GitHub or open the pull request from it by hand",
                Reason::GithubRefused,
            ),
            F::BranchRefused { .. } => (
                StatusCode::BAD_GATEWAY,
                "branch_refused",
                "GitHub refused the branch; nothing was retried",
                Reason::GithubRefused,
            ),
            F::BranchUnknown => (
                StatusCode::BAD_GATEWAY,
                "bump_unknown",
                "GitHub did not say whether the branch was made; it may exist",
                Reason::Unavailable,
            ),
            F::Mismatch => (
                StatusCode::BAD_GATEWAY,
                "bump_mismatch",
                "the commit is not what was sent; no pull request was opened",
                Reason::GithubRefused,
            ),
            F::Unknown if err.step == BumpStep::Pull => (
                StatusCode::BAD_GATEWAY,
                "bump_unknown",
                "GitHub did not say whether the pull request was made; it may exist",
                Reason::Unavailable,
            ),
            F::Unknown => (
                StatusCode::BAD_GATEWAY,
                "bump_unknown",
                "the commit could not be read back; no pull request was opened",
                Reason::Unavailable,
            ),
            F::PrRefused => (
                StatusCode::BAD_GATEWAY,
                "pr_refused",
                "GitHub refused the pull request; the branch is left",
                Reason::GithubRefused,
            ),
        };
    let ruleset = matches!(err.kind, F::BranchRefused { ruleset: true });
    let mut body = json!({
        "error": name, "message": message, "step": err.step.name(),
        "branch_left": err.branch_left,
    });
    if err.branch_left || matches!(err.kind, F::BranchExists) {
        body["branch"] = json!(branch);
    }
    if ruleset {
        body["reason"] = json!("ruleset");
    }
    let s = if ruleset { s.flag("ruleset", true) } else { s };
    Answer::refused(status, body, reason, s)
}

pub(super) async fn post_bump(State(r): State<Arc<Release>>, req: Request) -> Response {
    let session = req.extensions().get::<Session>().cloned();
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), 4096).await else {
        return bad_request().into_response();
    };
    r.handle_bump(session, &bytes).await
}

impl Release {
    fn bump_repeat(rec: &StoredBump, service: &Service, b: &BumpBody, base: Summary) -> Answer {
        if rec.service != service.name || rec.version != b.version || rec.commit_id != b.commit {
            return Answer::check_failed(StatusCode::CONFLICT, "request_id_reused", base);
        }
        let under_way = || Answer::check_failed(StatusCode::CONFLICT, "under_way", base.clone());
        if rec.state == "opening" {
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

    /// The version file, the bump files and the branch's tree, branch and tags,
    /// all GETs, in two rounds.
    async fn read_for_bump(
        backend: &dyn Backend,
        service: &Service,
        release: &ReleaseConfig,
        branch_name: &str,
    ) -> Result<BumpReads, SourceError> {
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
        let (file, bumps, tree, existing) = tokio::join!(
            timed(
                "file_at",
                "/repos/{owner}/{repo}/contents/{path}",
                backend.file_at(repo, release.version_file.path.as_str(), &head)
            ),
            Self::read_bump_files(backend, repo, &release.bump_files, &head),
            timed(
                "commit_tree",
                "/repos/{owner}/{repo}/git/commits/{sha}",
                backend.commit_tree(repo, &head)
            ),
            timed(
                "branch_ref",
                "/repos/{owner}/{repo}/git/ref/heads/{branch}",
                backend.branch_ref(repo, branch_name)
            ),
        );
        Ok(BumpReads {
            head,
            branch,
            tags: tags?,
            file: file?,
            bumps: bumps?,
            tree: tree?,
            existing: existing?,
        })
    }

    /// The bump files at a commit, in parallel, in config order.
    pub(super) async fn read_bump_files(
        backend: &dyn Backend,
        repo: &str,
        files: &[BumpFile],
        commit: &str,
    ) -> Result<Vec<FileAt>, SourceError> {
        let one = |i: usize| async move {
            match files.get(i) {
                Some(f) => timed(
                    "bump_file_at",
                    "/repos/{owner}/{repo}/contents/{path}",
                    backend.bump_file_at(repo, f.path.as_str(), commit),
                )
                .await
                .map(Some),
                None => Ok(None),
            }
        };
        let (a, b, c, d) = tokio::join!(one(0), one(1), one(2), one(3));
        Ok([a?, b?, c?, d?].into_iter().flatten().collect())
    }

    async fn handle_bump(self: &Arc<Self>, session: Option<Session>, bytes: &[u8]) -> Response {
        let Ok(b) = serde_json::from_slice::<BumpBody>(bytes) else {
            return bad_request().into_response();
        };
        let version = parse_version(&b.version).filter(|v| v.text() == b.version);
        let (true, true, Some(version)) = (
            valid_request_id(&b.request_id),
            is_full_commit_id(&b.commit),
            version,
        ) else {
            return bad_request().into_response();
        };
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
                Summary::new(),
            )
            .into_response();
        };
        let base = base_summary(service, "", &b.commit)
            .checked("version", Checked::declared(&version))
            .checked("branch", Checked::bump_branch(&version));
        let Some(release) = service.release.as_ref() else {
            return Answer::check_failed(StatusCode::UNPROCESSABLE_ENTITY, "no_release", base)
                .into_response();
        };
        let now = self.clock.now_ms();
        let _forget = Forget::new(self, &service.name);

        let rid = b.request_id.clone();
        match self.on_db(move |d| d.bump_get(&rid)).await {
            Ok(Some(rec)) => {
                return Self::bump_repeat(&rec, service, &b, base).into_response();
            }
            Ok(None) => {}
            Err(()) => return database_unavailable(base).into_response(),
        }

        let branch = bump_branch_name(&version);
        let read = tokio::time::timeout(
            READ_LIMIT,
            Self::read_for_bump(&*backend, service, release, &branch),
        )
        .await;
        let Ok(Ok(reads)) = read else {
            return Answer::refused(
                StatusCode::BAD_GATEWAY,
                json!({"error": "github_unavailable"}),
                Reason::Unavailable,
                base.text("check", "github_unavailable"),
            )
            .into_response();
        };
        // The head as GitHub gave it in this request, never the asked commit.
        if reads.head != b.commit {
            return Answer::check_failed(StatusCode::CONFLICT, "head_moved", base).into_response();
        }
        let files = match make_edits(release, Some(&reads.file), &reads.bumps, version) {
            Ok(f) => f,
            Err(EditFail::Version) => {
                let r = BumpRefusal::Version;
                return Answer::check_failed(StatusCode::UNPROCESSABLE_ENTITY, r.name(), base)
                    .with_message(r.meaning())
                    .into_response();
            }
            Err(EditFail::BumpFile(path)) => {
                let r = BumpRefusal::BumpFile;
                let mut a = Answer::check_failed(StatusCode::UNPROCESSABLE_ENTITY, r.name(), base);
                a.body = json!({"error": r.name(), "message": r.meaning(), "path": path});
                return a.into_response();
            }
        };
        let svc = service.name.clone();
        let live = match self.on_db(move |d| d.bump_live_for(&svc)).await {
            Ok(l) => l,
            Err(()) => return database_unavailable(base).into_response(),
        };
        if let Some(row) = live {
            return bump_open_answer(&row, &service.repo, base).into_response();
        }
        let latest = release_rules::stable_tags(&release.tag_pattern, &reads.tags)
            .first()
            .map(|t| t.version);
        let declared = version_file::version_of(release.version_file.kind, &reads.file);
        let from = offers_from(&declared, latest);
        if !(0..3).any(|k| bump(&from, k) == version) {
            return Answer::check_failed(StatusCode::UNPROCESSABLE_ENTITY, "not_offered", base)
                .with_message("the version is not the next patch, minor or major")
                .into_response();
        }
        if reads.existing.is_some() {
            return Answer::refused(
                StatusCode::CONFLICT,
                json!({
                    "error": "branch_exists", "branch": branch,
                    "message": "the branch already exists; delete it on GitHub or open the \
                                pull request from it by hand",
                }),
                Reason::CheckFailed,
                base.text("check", "branch_exists"),
            )
            .into_response();
        }
        if !self.take_attempt(now) {
            return Answer::refused(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error": "rate_limited"}),
                Reason::RateLimited,
                base,
            )
            .into_response();
        }
        let job = BumpJob {
            request_id: b.request_id.clone(),
            repo: service.repo.clone(),
            service: service.name.clone(),
            default_branch: reads.branch,
            parent: reads.head,
            base_tree: reads.tree.tree,
            version,
            branch,
            files,
            summary: base.clone(),
            who: session.as_ref().map(Session::passkey_id),
            now_ms: now,
        };
        let inserted = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let flag = inserted.clone();
        let handle =
            tokio::spawn(async move { me.insert_and_open_bump(backend, job, &flag).await });
        match handle.await {
            Ok(BumpDone::Answer(answer)) => answer.into_response(),
            Ok(BumpDone::Repeat(rec)) => Self::bump_repeat(&rec, service, &b, base).into_response(),
            Err(_) => {
                if inserted.load(Ordering::SeqCst) {
                    let (rid, now2) = (b.request_id.clone(), self.clock.now_ms());
                    let body = unknown_bump_body().to_string();
                    let _ = self
                        .on_db(move |d| {
                            d.bump_answered(&rid, "lost", None, None, None, true, 502, &body, now2)
                        })
                        .await;
                    self.notify.notify_one();
                } else {
                    self.release_attempt(now);
                }
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    unknown_bump_body(),
                    Reason::Unavailable,
                    base.flag("branch_left", true),
                )
                .into_response()
            }
        }
    }

    async fn insert_and_open_bump(
        &self,
        backend: Arc<dyn Backend>,
        job: BumpJob,
        inserted: &AtomicBool,
    ) -> BumpDone {
        let (rid, svc, commit, version, branch) = (
            job.request_id.clone(),
            job.service.clone(),
            job.parent.clone(),
            job.version.text(),
            job.branch.clone(),
        );
        let (who, now) = (job.who, job.now_ms);
        match self
            .on_db(move |d| d.bump_insert(&rid, &svc, &version, &commit, &branch, who, now))
            .await
        {
            Ok(BumpInserted::New) => {
                inserted.store(true, Ordering::SeqCst);
                BumpDone::Answer(Box::new(self.run_bump(&*backend, job).await))
            }
            Ok(BumpInserted::Repeat(rec)) => {
                self.release_attempt(now);
                BumpDone::Repeat(rec)
            }
            Ok(BumpInserted::Live) => {
                self.release_attempt(now);
                // Lost the race on the one-live index: read the winner again.
                let svc = job.service.clone();
                let answer = match self.on_db(move |d| d.bump_live_for(&svc)).await {
                    Ok(Some(row)) => bump_open_answer(&row, &job.repo, job.summary),
                    Ok(None) | Err(()) => {
                        Answer::check_failed(StatusCode::CONFLICT, "under_way", job.summary)
                    }
                };
                BumpDone::Answer(Box::new(answer))
            }
            Err(()) => {
                self.release_attempt(now);
                BumpDone::Answer(Box::new(database_unavailable(job.summary)))
            }
        }
    }

    /// The writes and the row's end state.
    async fn run_bump(&self, backend: &dyn Backend, job: BumpJob) -> Answer {
        let result = {
            let write = BumpWrite {
                repo: &job.repo,
                default_branch: &job.default_branch,
                parent: &job.parent,
                base_tree: &job.base_tree,
                version: job.version,
                files: &job.files,
            };
            backend.open_bump(&write).await
        };
        let (state, pr, commit, step, left, answer) = match result {
            Ok(BumpOpened {
                bump_commit,
                pr_number,
            }) => {
                let n = i64::try_from(pr_number).unwrap_or(0);
                let answer = Answer {
                    status: StatusCode::CREATED,
                    body: json!({
                        "request_id": job.request_id, "service": job.service,
                        "version": job.version.text(), "commit": job.parent,
                        "branch": job.branch, "state": "open", "pr_number": pr_number,
                        "pr_url": pr_url(&job.repo, pr_number), "bump_commit": bump_commit,
                    }),
                    reason: None,
                    summary: job.summary.clone().int("pr_number", n),
                };
                (
                    "open",
                    Some(pr_number),
                    Some(bump_commit),
                    None,
                    false,
                    answer,
                )
            }
            Err(e) => {
                let answer = failure_answer(&e, &job.branch, job.summary.clone());
                (
                    "failed",
                    None,
                    e.bump_commit.clone(),
                    Some(e.step.name()),
                    e.branch_left,
                    answer,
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
            .on_db(move |d| {
                d.bump_answered(
                    &rid,
                    state,
                    pr,
                    commit.as_deref(),
                    step,
                    left,
                    status,
                    &body,
                    now,
                )
            })
            .await;
        if stored.is_err() {
            tracing::error!("a bump row cannot be updated");
        }
        self.forget(&job.service);
        self.notify.notify_one();
        answer
    }
}

// ---- the follower ----

/// Judges every check run and status of a head with no required names: any
/// failure is `failing`, else any unfinished is `pending`, else none at all is
/// `pending`, else `passing`.
fn judge_checks(runs: &[CheckRun], statuses: &RefStatuses) -> &'static str {
    let run_failed = |r: &CheckRun| {
        r.status == "completed"
            && !matches!(
                r.conclusion.as_deref(),
                Some("success" | "neutral" | "skipped")
            )
    };
    if runs.iter().any(run_failed)
        || statuses
            .statuses
            .iter()
            .any(|s| !matches!(s.state, StatusState::Success | StatusState::Pending))
    {
        return "failing";
    }
    if runs.iter().any(|r| r.status != "completed")
        || statuses
            .statuses
            .iter()
            .any(|s| s.state == StatusState::Pending)
        || (runs.is_empty() && statuses.statuses.is_empty())
    {
        return "pending";
    }
    "passing"
}

impl Release {
    /// One pass over the open pull requests. With none it makes no call. It
    /// runs from the follower loop as its own call.
    pub async fn bump_pass(&self, now_ms: u64) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        let Ok(rows) = self.on_db(|d| d.bump_open_rows()).await else {
            tracing::error!("bump requests cannot be read");
            return;
        };
        for row in rows {
            if self.paused(now_ms) {
                return;
            }
            self.follow_bump(&*backend, &row, now_ms).await;
        }
    }

    async fn move_bump(
        &self,
        row: &StoredBump,
        state: &'static str,
        checks: Option<&'static str>,
        head_changed: bool,
        now_ms: u64,
    ) {
        let rid = row.request_id.clone();
        let _ = self
            .on_db(move |d| d.bump_follow(&rid, state, checks, head_changed, now_ms))
            .await;
        self.forget(&row.service);
        tracing::info!(service = %row.service, state, "a bump request moved");
    }

    /// Counts a refused read; the third in a row is `lost`.
    async fn bump_missed(&self, row: &StoredBump, now_ms: u64) {
        let rid = row.request_id.clone();
        let n = self.on_db(move |d| d.bump_miss(&rid)).await.unwrap_or(0);
        if n >= MISSES_MAX {
            self.move_bump(row, "lost", None, row.head_changed, now_ms)
                .await;
        }
    }

    async fn follow_bump(&self, backend: &dyn Backend, row: &StoredBump, now_ms: u64) {
        let service = self.services.iter().find(|s| s.name == row.service);
        let age = now_ms.saturating_sub(u64::try_from(row.created_at_ms).unwrap_or(0));
        let (Some(service), Some(number), true) = (service, row.pr_number, age <= GIVE_UP_MS)
        else {
            self.move_bump(row, "lost", None, row.head_changed, now_ms)
                .await;
            return;
        };
        let pull: PullState = match backend.pull(&service.repo, number).await {
            Ok(p) => p,
            Err(e) => {
                self.pause_for(&e, now_ms);
                if !matches!(e, SourceError::RateLimited { .. }) {
                    self.bump_missed(row, now_ms).await;
                }
                return;
            }
        };
        if row.misses > 0 {
            let rid = row.request_id.clone();
            let _ = self.on_db(move |d| d.bump_clear_misses(&rid)).await;
        }
        let changed = row.bump_commit_id.as_deref() != Some(pull.head_sha.as_str());
        if pull.merged {
            return self.move_bump(row, "merged", None, changed, now_ms).await;
        }
        if !pull.open {
            return self.move_bump(row, "closed", None, changed, now_ms).await;
        }
        // The checks of the head the pull request has now.
        let (runs, statuses) = tokio::join!(
            backend.check_runs(&service.repo, &pull.head_sha),
            backend.ref_statuses(&service.repo, &pull.head_sha),
        );
        let (runs, statuses) = match (runs, statuses) {
            (Ok(r), Ok(s)) => (r, s),
            (a, b) => {
                for e in [a.err(), b.err()].into_iter().flatten() {
                    self.pause_for(&e, now_ms);
                    if matches!(e, SourceError::RateLimited { .. }) {
                        return;
                    }
                }
                self.bump_missed(row, now_ms).await;
                return;
            }
        };
        let checks = judge_checks(&runs, &statuses);
        if row.checks.as_deref() != Some(checks) || row.head_changed != changed {
            self.move_bump(row, "open", Some(checks), changed, now_ms)
                .await;
        }
    }
}
