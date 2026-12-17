//! Alpha builds from the panel: `POST /api/releases/prerelease`, its table, its
//! follower and the preview's `prerelease` object. All names here are the
//! hub's own and Proposed (docs/ARCHITECTURE.md, "Alpha builds from the
//! panel").
//!
//! The hub never makes a pre-release tag. It asks the service's own workflow
//! (`release.prerelease` in the config) to run on the default branch with one
//! boolean input set to true, with a token made for that one dispatch, and it
//! follows the run. The workflow picks the alpha's name; the hub finds the tag
//! it made on the commit the run built. This module is a child of
//! [`crate::release`] so that it can use that module's private state.
//!
//! No log line, answer, audit row or table row here holds a token, a key, a
//! body or text from GitHub. The only GitHub text kept is a tag name that
//! passed [`release_rules::prereleases_of`].

use super::*;

use crate::release_rules::{PreTag, parse_version};
use crate::sources::github_rest::{DispatchError, DispatchInputs, DispatchRequest};

/// Rows older than this that are still live are given up as `lost`.
pub const GIVE_UP_MS: u64 = 35 * 24 * 60 * 60 * 1000;
/// Passes that find a successful run with no tag before `not_published`.
pub const NO_TAG_PASSES: i64 = 3;
/// Refused reads of a run in a row before `lost`.
pub const MISSES_MAX: i64 = 3;

const LIVE: &str = "('dispatching','queued','waiting','running')";
const FINAL: &str = "('published','not_published','failed','refused','lost')";

// ---- the refusals ----

/// Why an alpha cannot be asked for. It holds no data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrereleaseRefusal {
    NoPrerelease,
    /// The version file could not be read or has no usable version.
    File(FileRefusal),
    Version,
    AlreadyReleased,
    Commit,
    ChecksFailed,
    ChecksPending,
    ChecksMissing,
}

impl PrereleaseRefusal {
    pub fn name(self) -> &'static str {
        match self {
            PrereleaseRefusal::NoPrerelease => "no_prerelease",
            PrereleaseRefusal::File(f) => f.name(),
            PrereleaseRefusal::Version => "version",
            PrereleaseRefusal::AlreadyReleased => "already_released",
            PrereleaseRefusal::Commit => "commit",
            PrereleaseRefusal::ChecksFailed => "checks_failed",
            PrereleaseRefusal::ChecksPending => "checks_pending",
            PrereleaseRefusal::ChecksMissing => "checks_missing",
        }
    }

    /// Fixed text. It holds no version, tag, commit or check name.
    pub fn meaning(self) -> &'static str {
        match self {
            PrereleaseRefusal::NoPrerelease => {
                "this service has not been switched on for alpha builds"
            }
            PrereleaseRefusal::File(f) => f.meaning(),
            PrereleaseRefusal::Version => {
                "the declared version must be three plain numbers, such as 0.1.0"
            }
            PrereleaseRefusal::AlreadyReleased => {
                "the declared version is already a stable release; declare the next version first"
            }
            PrereleaseRefusal::Commit => {
                "the default branch head is not the commit the checks are for"
            }
            PrereleaseRefusal::ChecksFailed => "a check on the commit has failed",
            PrereleaseRefusal::ChecksPending => "a check on the commit has not finished",
            PrereleaseRefusal::ChecksMissing => {
                "a required check has not reported, or no check has run"
            }
        }
    }

    /// 422 for a refusal about the request or the file, 409 for the state of
    /// the repository.
    pub fn status(self) -> StatusCode {
        match self {
            PrereleaseRefusal::NoPrerelease
            | PrereleaseRefusal::File(_)
            | PrereleaseRefusal::Version
            | PrereleaseRefusal::Commit => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::CONFLICT,
        }
    }
}

/// The rules for an alpha of the default branch head. The first refusal wins.
/// `declared` is the version file's value at the head. It needs no compare:
/// the commit is the head.
pub fn check_prerelease(
    release: &ReleaseConfig,
    head: &str,
    tags: &[Tag],
    runs: &[CheckRun],
    statuses: &RefStatuses,
    declared: &Result<String, FileRefusal>,
) -> Result<Version, PrereleaseRefusal> {
    if release.prerelease.is_none() {
        return Err(PrereleaseRefusal::NoPrerelease);
    }
    let text = declared.as_ref().map_err(|f| PrereleaseRefusal::File(*f))?;
    let version = parse_version(text).ok_or(PrereleaseRefusal::Version)?;
    let stable = release_rules::stable_tags(&release.tag_pattern, tags);
    if stable.first().is_some_and(|t| version <= t.version) {
        return Err(PrereleaseRefusal::AlreadyReleased);
    }
    if !is_full_commit_id(head) || statuses.sha != head {
        return Err(PrereleaseRefusal::Commit);
    }
    let cand = Candidate {
        commit: head,
        on_default_branch: true,
        check_runs: runs,
        statuses,
    };
    release_rules::checks(release, &cand).map_err(|r| match r {
        Refusal::ChecksFailed => PrereleaseRefusal::ChecksFailed,
        Refusal::ChecksPending => PrereleaseRefusal::ChecksPending,
        Refusal::ChecksMissing => PrereleaseRefusal::ChecksMissing,
        _ => PrereleaseRefusal::Commit,
    })?;
    Ok(version)
}

// ---- the table ----

/// One row of `prereleases`.
#[derive(Debug, Clone)]
pub struct StoredPrerelease {
    pub request_id: String,
    pub service: String,
    pub commit_id: String,
    pub run_commit_id: Option<String>,
    pub version: String,
    pub state: String,
    pub run_id: Option<u64>,
    pub tag: Option<String>,
    pub prior_tag: Option<String>,
    pub passes: i64,
    pub misses: i64,
    pub answer_status: Option<u16>,
    pub answer_body: Option<String>,
    pub created_at_ms: i64,
    pub finished_at_ms: Option<i64>,
}

impl StoredPrerelease {
    /// Whether the published tag is the one the head already had.
    pub fn republished(&self) -> bool {
        self.tag.is_some() && self.tag == self.prior_tag
    }
}

/// What `prerelease_insert` found.
pub enum PreInserted {
    New,
    Repeat(Box<StoredPrerelease>),
    /// Another request of the service is live.
    Live,
}

const PCOLS: &str = "request_id, service, commit_id, run_commit_id, version, state, run_id, tag, \
                     prior_tag, passes, misses, answer_status, answer_body, created_at_ms, \
                     finished_at_ms";

fn pre_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredPrerelease> {
    Ok(StoredPrerelease {
        request_id: r.get(0)?,
        service: r.get(1)?,
        commit_id: r.get(2)?,
        run_commit_id: r.get(3)?,
        version: r.get(4)?,
        state: r.get(5)?,
        run_id: r
            .get::<_, Option<i64>>(6)?
            .and_then(|n| u64::try_from(n).ok()),
        tag: r.get(7)?,
        prior_tag: r.get(8)?,
        passes: r.get(9)?,
        misses: r.get(10)?,
        answer_status: r
            .get::<_, Option<i64>>(11)?
            .and_then(|n| u16::try_from(n).ok()),
        answer_body: r.get(12)?,
        created_at_ms: r.get(13)?,
        finished_at_ms: r.get(14)?,
    })
}

fn pre_rows(
    db: &Db,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<StoredPrerelease>, String> {
    let conn = db.lock();
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    stmt.query_map(args, pre_row)
        .and_then(|r| r.collect())
        .map_err(|e| e.to_string())
}

fn pre_get(
    conn: &rusqlite::Connection,
    request_id: &str,
) -> Result<Option<StoredPrerelease>, String> {
    match conn.query_row(
        &format!("SELECT {PCOLS} FROM prereleases WHERE request_id = ?1"),
        [request_id],
        pre_row,
    ) {
        Ok(r) => Ok(Some(r)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

impl Db {
    pub fn prerelease_get(&self, request_id: &str) -> Result<Option<StoredPrerelease>, String> {
        pre_get(&self.lock(), request_id)
    }

    /// The newest row of a service.
    pub fn prerelease_latest(&self, service: &str) -> Result<Option<StoredPrerelease>, String> {
        let mut v = pre_rows(
            self,
            &format!(
                "SELECT {PCOLS} FROM prereleases WHERE service = ?1 \
                 ORDER BY created_at_ms DESC, rowid DESC LIMIT 1"
            ),
            &[&service],
        )?;
        Ok(v.pop())
    }

    /// Rows not yet final, oldest first.
    pub fn prerelease_live(&self) -> Result<Vec<StoredPrerelease>, String> {
        pre_rows(
            self,
            &format!(
                "SELECT {PCOLS} FROM prereleases WHERE state IN {LIVE} ORDER BY created_at_ms"
            ),
            &[],
        )
    }

    /// Inserts a row in `dispatching`. The insert is the arbiter. Final rows
    /// older than 90 days or past the newest 1000 are pruned.
    #[allow(clippy::too_many_arguments)]
    pub fn prerelease_insert(
        &self,
        request_id: &str,
        service: &str,
        commit_id: &str,
        version: &str,
        who: Option<i64>,
        prior_tag: Option<&str>,
        now_ms: u64,
    ) -> Result<PreInserted, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let inserted = tx.execute(
            "INSERT INTO prereleases (request_id, service, commit_id, version, who, state, \
             prior_tag, created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'dispatching', ?6, ?7, ?7)",
            params![
                request_id,
                service,
                commit_id,
                version,
                who,
                prior_tag,
                ms(now_ms)
            ],
        );
        match inserted {
            Ok(_) => {
                tx.execute(
                    &format!(
                        "DELETE FROM prereleases WHERE state IN {FINAL} AND \
                         (COALESCE(finished_at_ms, updated_at_ms) < ?1 OR request_id NOT IN \
                         (SELECT request_id FROM prereleases WHERE state IN {FINAL} \
                          ORDER BY COALESCE(finished_at_ms, updated_at_ms) DESC, created_at_ms DESC \
                          LIMIT ?2))"
                    ),
                    params![ms(now_ms.saturating_sub(RETAIN_MS)), RETAIN_ROWS],
                )
                .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                Ok(PreInserted::New)
            }
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == ErrorCode::ConstraintViolation =>
            {
                if let Some(row) = pre_get(&tx, request_id)? {
                    return Ok(PreInserted::Repeat(Box::new(row)));
                }
                if e.extended_code == 2067 {
                    Ok(PreInserted::Live)
                } else {
                    Err("prerelease row refused by the table".into())
                }
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Stores the end of the dispatch: only a row still in `dispatching`
    /// changes.
    pub fn prerelease_answered(
        &self,
        request_id: &str,
        state: &str,
        run_id: Option<u64>,
        status: u16,
        body: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let finished = matches!(state, "refused" | "lost").then(|| ms(now_ms));
        let run = run_id.map(ms);
        let n = self
            .lock()
            .execute(
                "UPDATE prereleases SET state = ?2, run_id = ?3, answer_status = ?4, \
                 answer_body = ?5, updated_at_ms = ?6, finished_at_ms = ?7 \
                 WHERE request_id = ?1 AND state = 'dispatching'",
                params![
                    request_id,
                    state,
                    run,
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
            Err("prerelease row is not in the expected state".into())
        }
    }

    /// Moves a followed row: its state, the commit the run built (kept once
    /// known) and the tag found. Only a row that is live and not
    /// `dispatching` changes.
    pub fn prerelease_set_state(
        &self,
        request_id: &str,
        state: &str,
        run_commit: Option<&str>,
        tag: Option<&str>,
        now_ms: u64,
    ) -> Result<(), String> {
        let finished =
            matches!(state, "published" | "not_published" | "failed" | "lost").then(|| ms(now_ms));
        self.lock()
            .execute(
                "UPDATE prereleases SET state = ?2, \
                 run_commit_id = COALESCE(run_commit_id, ?3), tag = COALESCE(?4, tag), \
                 updated_at_ms = ?5, finished_at_ms = ?6 \
                 WHERE request_id = ?1 AND state IN ('queued','waiting','running')",
                params![request_id, state, run_commit, tag, ms(now_ms), finished],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Counts one more pass that found a successful run and no tag.
    pub fn prerelease_pass(&self, request_id: &str) -> Result<i64, String> {
        self.counted(request_id, "passes")
    }

    /// Counts one more refused read of the run.
    pub fn prerelease_miss(&self, request_id: &str) -> Result<i64, String> {
        self.counted(request_id, "misses")
    }

    fn counted(&self, request_id: &str, column: &'static str) -> Result<i64, String> {
        let conn = self.lock();
        conn.execute(
            &format!("UPDATE prereleases SET {column} = {column} + 1 WHERE request_id = ?1"),
            [request_id],
        )
        .map_err(|e| e.to_string())?;
        conn.query_row(
            &format!("SELECT {column} FROM prereleases WHERE request_id = ?1"),
            [request_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn prerelease_clear_misses(&self, request_id: &str) -> Result<(), String> {
        self.lock()
            .execute(
                "UPDATE prereleases SET misses = 0 WHERE request_id = ?1 AND misses > 0",
                [request_id],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Rows left in `dispatching` by a stop become `lost`, with the answer a
    /// repeat of the request gets. It returns how many.
    pub fn prerelease_recover(&self, now_ms: u64) -> Result<usize, String> {
        self.lock()
            .execute(
                "UPDATE prereleases SET state = 'lost', answer_status = 502, answer_body = ?1, \
                 updated_at_ms = ?2, finished_at_ms = ?2 WHERE state = 'dispatching'",
                params![unknown_dispatch_body().to_string(), ms(now_ms)],
            )
            .map_err(|e| e.to_string())
    }
}

fn unknown_dispatch_body() -> Value {
    json!({
        "error": "dispatch_unknown", "maybe_started": true,
        "message": "GitHub did not say whether the run was started; check the Actions page",
    })
}

// ---- the preview ----

fn request_json(row: Option<StoredPrerelease>) -> Value {
    row.map_or(Value::Null, |r| {
        json!({
            "request_id": r.request_id, "commit": r.commit_id, "run_commit": r.run_commit_id,
            "version": r.version, "state": r.state, "run_id": r.run_id, "tag": r.tag,
            "republished": r.republished(),
        })
    })
}

impl Release {
    /// The service's newest alpha request as the preview shows it.
    pub(super) async fn latest_prerelease_json(&self, service: &str) -> Value {
        let name = service.to_string();
        request_json(
            self.on_db(move |d| d.prerelease_latest(&name))
                .await
                .ok()
                .flatten(),
        )
    }

    /// The preview's `prerelease` object, from the reads the preview already
    /// made. It makes no GitHub read.
    pub(super) async fn prerelease_json(
        &self,
        service: &Service,
        release: &ReleaseConfig,
        reads: &Reads,
        declared: &Result<String, FileRefusal>,
    ) -> Value {
        let latest_request = self.latest_prerelease_json(&service.name).await;
        let Some(cfg) = release.prerelease.as_ref() else {
            return json!({
                "configured": false, "workflow": null, "branch": reads.branch,
                "declared": null, "outcome": PrereleaseRefusal::NoPrerelease.name(),
                "message": PrereleaseRefusal::NoPrerelease.meaning(),
                "newest": null, "latest_request": latest_request,
            });
        };
        let result = check_prerelease(
            release,
            &reads.head,
            &reads.tags,
            &reads.runs,
            &reads.statuses,
            declared,
        );
        let parsed = declared.as_ref().ok().and_then(|t| parse_version(t));
        let shown = match (&parsed, declared) {
            (Some(v), _) => Value::String(v.text()),
            (None, Ok(t)) => Value::String(clean_text(t, VALUE_MAX).0),
            (None, Err(_)) => Value::Null,
        };
        let newest = parsed
            .and_then(|v| {
                release_rules::prereleases_of(&release.tag_pattern, &v, &reads.tags)
                    .into_iter()
                    .next()
            })
            .map_or(
                Value::Null,
                |t: PreTag| json!({"tag": t.name, "commit": t.sha}),
            );
        let (outcome, message) = match result {
            Ok(_) => ("allowed", "an alpha may be asked for"),
            Err(r) => (r.name(), r.meaning()),
        };
        json!({
            "configured": true, "workflow": cfg.workflow, "branch": reads.branch,
            "declared": shown, "outcome": outcome, "message": message,
            "newest": newest, "latest_request": latest_request,
        })
    }
}

// ---- the POST ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreBody {
    service: String,
    commit: String,
    request_id: String,
}

struct PreJob {
    request_id: String,
    repo: String,
    service: String,
    workflow: String,
    input: String,
    branch: String,
    commit: String,
    version: Version,
    prior_tag: Option<String>,
    summary: Summary,
    who: Option<i64>,
    now_ms: u64,
}

enum PreDone {
    Answer(Box<Answer>),
    Repeat(Box<StoredPrerelease>),
}

fn step(name: &'static str, code: Option<u16>, s: Summary) -> Summary {
    let s = s.text("step", name);
    match code {
        Some(c) => s.int("github_status", i64::from(c)),
        None => s,
    }
}

pub(super) fn run_url(repo: &str, run_id: u64) -> String {
    format!("https://github.com/{repo}/actions/runs/{run_id}")
}

pub(super) async fn post_prerelease(State(r): State<Arc<Release>>, req: Request) -> Response {
    let session = req.extensions().get::<Session>().cloned();
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), 4096).await else {
        return bad_request().into_response();
    };
    r.handle_prerelease(session, &bytes).await
}

impl Release {
    fn pre_summary(service: &Service, commit: &str) -> Summary {
        base_summary(service, "", commit)
    }

    fn pre_repeat(rec: &StoredPrerelease, service: &Service, b: &PreBody) -> Answer {
        let base = Self::pre_summary(service, &b.commit);
        if rec.service != b.service || rec.commit_id != b.commit {
            return Answer::check_failed(StatusCode::CONFLICT, "request_id_reused", base);
        }
        let under_way = || Answer::check_failed(StatusCode::CONFLICT, "under_way", base.clone());
        if rec.state == "dispatching" {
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

    async fn handle_prerelease(
        self: &Arc<Self>,
        session: Option<Session>,
        bytes: &[u8],
    ) -> Response {
        let Ok(b) = serde_json::from_slice::<PreBody>(bytes) else {
            return bad_request().into_response();
        };
        if !valid_request_id(&b.request_id) || !is_full_commit_id(&b.commit) {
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
                Summary::new(),
            )
            .into_response();
        };
        let base = Self::pre_summary(service, &b.commit);
        let Some((release, cfg)) = service
            .release
            .as_ref()
            .and_then(|r| r.prerelease.as_ref().map(|p| (r, p)))
        else {
            return Answer::check_failed(
                StatusCode::UNPROCESSABLE_ENTITY,
                PrereleaseRefusal::NoPrerelease.name(),
                base,
            )
            .into_response();
        };
        let now = self.clock.now_ms();
        let _forget = Forget::new(self, &service.name);

        let rid = b.request_id.clone();
        match self.on_db(move |d| d.prerelease_get(&rid)).await {
            Ok(Some(rec)) => return Self::pre_repeat(&rec, service, &b).into_response(),
            Ok(None) => {}
            Err(()) => return database_unavailable(base).into_response(),
        }

        let unread = |base: Summary| {
            Answer::refused(
                StatusCode::BAD_GATEWAY,
                json!({"error": "github_unavailable"}),
                Reason::Unavailable,
                base.text("check", "github_unavailable"),
            )
            .into_response()
        };
        let read = tokio::time::timeout(
            READ_LIMIT,
            Self::read_head_for_alpha(&*backend, service, release),
        )
        .await;
        let Ok(Ok(reads)) = read else {
            return unread(base);
        };
        // The head as GitHub gave it in this request, never the asked commit.
        if reads.head != b.commit {
            return Answer::check_failed(StatusCode::CONFLICT, "head_moved", base).into_response();
        }
        let version = match check_prerelease(
            release,
            &reads.head,
            &reads.tags,
            &reads.runs,
            &reads.statuses,
            &reads.declared,
        ) {
            Ok(v) => v,
            Err(r) => {
                return Answer::check_failed(r.status(), r.name(), base)
                    .with_message(r.meaning())
                    .into_response();
            }
        };
        let base = base.checked("version", Checked::declared(&version));
        let prior_tag = release_rules::prereleases_of(&release.tag_pattern, &version, &reads.tags)
            .into_iter()
            .find(|t| t.sha == reads.head)
            .map(|t| t.name);

        if !self.take_attempt(now) {
            return Answer::refused(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error": "rate_limited"}),
                Reason::RateLimited,
                base,
            )
            .into_response();
        }
        let job = PreJob {
            request_id: b.request_id.clone(),
            repo: service.repo.clone(),
            service: service.name.clone(),
            workflow: cfg.workflow.clone(),
            input: cfg.input.clone(),
            branch: reads.branch,
            commit: reads.head,
            version,
            prior_tag,
            summary: base.clone(),
            who: session.as_ref().map(Session::passkey_id),
            now_ms: now,
        };
        let inserted = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let flag = inserted.clone();
        let handle =
            tokio::spawn(async move { me.insert_and_dispatch_alpha(backend, job, &flag).await });
        match handle.await {
            Ok(PreDone::Answer(answer)) => answer.into_response(),
            Ok(PreDone::Repeat(rec)) => Self::pre_repeat(&rec, service, &b).into_response(),
            Err(_) => {
                if inserted.load(Ordering::SeqCst) {
                    let (rid, now2) = (b.request_id.clone(), self.clock.now_ms());
                    let body = unknown_dispatch_body().to_string();
                    let _ = self
                        .on_db(move |d| d.prerelease_answered(&rid, "lost", None, 502, &body, now2))
                        .await;
                    self.notify.notify_one();
                } else {
                    self.release_attempt(now);
                }
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    unknown_dispatch_body(),
                    Reason::Unavailable,
                    base.flag("maybe_started", true),
                )
                .into_response()
            }
        }
    }

    /// The reads of an alpha request, all GETs, in two rounds: the default
    /// head with the tags, then the check runs, the statuses and the version
    /// file at the head. There is no compare: the commit is the head.
    async fn read_head_for_alpha(
        backend: &dyn Backend,
        service: &Service,
        release: &ReleaseConfig,
    ) -> Result<AlphaReads, SourceError> {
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
        let (runs, statuses, file) = tokio::join!(
            timed(
                "check_runs",
                "/repos/{owner}/{repo}/commits/{ref}/check-runs",
                backend.check_runs(repo, &head)
            ),
            timed(
                "ref_statuses",
                "/repos/{owner}/{repo}/commits/{ref}/status",
                backend.ref_statuses(repo, &head)
            ),
            timed(
                "file_at",
                "/repos/{owner}/{repo}/contents/{path}",
                backend.file_at(repo, release.version_file.path.as_str(), &head)
            ),
        );
        let declared = version_file::version_of(release.version_file.kind, &file?);
        Ok(AlphaReads {
            branch,
            head,
            tags: tags?,
            runs: runs?,
            statuses: statuses?,
            declared,
        })
    }

    async fn insert_and_dispatch_alpha(
        &self,
        backend: Arc<dyn Backend>,
        job: PreJob,
        inserted: &AtomicBool,
    ) -> PreDone {
        let (rid, svc, commit, version) = (
            job.request_id.clone(),
            job.service.clone(),
            job.commit.clone(),
            job.version.text(),
        );
        let (who, now, prior) = (job.who, job.now_ms, job.prior_tag.clone());
        match self
            .on_db(move |d| {
                d.prerelease_insert(&rid, &svc, &commit, &version, who, prior.as_deref(), now)
            })
            .await
        {
            Ok(PreInserted::New) => {
                inserted.store(true, Ordering::SeqCst);
                PreDone::Answer(Box::new(self.run_alpha_dispatch(&*backend, job).await))
            }
            Ok(PreInserted::Repeat(rec)) => {
                self.release_attempt(now);
                PreDone::Repeat(rec)
            }
            Ok(PreInserted::Live) => {
                self.release_attempt(now);
                PreDone::Answer(Box::new(Answer::check_failed(
                    StatusCode::CONFLICT,
                    "under_way",
                    job.summary,
                )))
            }
            Err(()) => {
                self.release_attempt(now);
                PreDone::Answer(Box::new(database_unavailable(job.summary)))
            }
        }
    }

    /// The dispatch and the row's next state.
    async fn run_alpha_dispatch(&self, backend: &dyn Backend, job: PreJob) -> Answer {
        let request = DispatchRequest {
            repo: &job.repo,
            workflow: &job.workflow,
            git_ref: &job.branch,
            inputs: DispatchInputs::Flag { name: &job.input },
        };
        let result = backend.dispatch(&request).await;
        let s = job.summary.clone();
        let (state, run_id, answer) = match result {
            Ok(run) => {
                let id = i64::try_from(run.run_id).unwrap_or(0);
                (
                    "queued",
                    Some(run.run_id),
                    Answer {
                        status: StatusCode::ACCEPTED,
                        body: json!({
                            "request_id": job.request_id, "service": job.service,
                            "commit": job.commit, "version": job.version.text(),
                            "state": "queued", "run_id": run.run_id,
                            "run_url": run_url(&job.repo, run.run_id),
                        }),
                        reason: None,
                        summary: s.int("run_id", id),
                    },
                )
            }
            Err(DispatchError::AppCannotDispatch(code)) => (
                "refused",
                None,
                Answer::refused(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({
                        "error": "app_cannot_dispatch",
                        "message": "the GitHub App cannot start workflows yet",
                    }),
                    Reason::GithubRefused,
                    step("token", Some(code), s),
                ),
            ),
            Err(DispatchError::TokenTooWide) => (
                "refused",
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "token_refused"}),
                    Reason::GithubRefused,
                    step("token_scope", None, s),
                ),
            ),
            Err(DispatchError::TokenUnavailable(code)) => (
                "refused",
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "github_unavailable"}),
                    Reason::Unavailable,
                    step("token", code, s),
                ),
            ),
            Err(DispatchError::BadName) => (
                "refused",
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    json!({"error": "github_unavailable"}),
                    Reason::Unavailable,
                    step("dispatch", None, s),
                ),
            ),
            Err(DispatchError::Refused(code)) => (
                "refused",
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
            Err(DispatchError::Unknown(code)) => (
                "lost",
                None,
                Answer::refused(
                    StatusCode::BAD_GATEWAY,
                    unknown_dispatch_body(),
                    Reason::Unavailable,
                    step("dispatch", code, s).flag("maybe_started", true),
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
            .on_db(move |d| d.prerelease_answered(&rid, state, run_id, status, &body, now))
            .await;
        if stored.is_err() {
            tracing::error!("an alpha row cannot be updated");
        }
        self.forget(&job.service);
        self.notify.notify_one();
        answer
    }
}

/// What the alpha reads gave.
struct AlphaReads {
    branch: String,
    head: String,
    tags: Vec<Tag>,
    runs: Vec<CheckRun>,
    statuses: RefStatuses,
    declared: Result<String, FileRefusal>,
}

// ---- the follower ----

enum Next {
    Stay,
    To(&'static str, Option<String>),
}

impl Release {
    /// One pass over the live alpha rows. With none it makes no call. It runs
    /// from the follower loop as its own call.
    pub async fn prerelease_pass(&self, now_ms: u64) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        let Ok(rows) = self.on_db(|d| d.prerelease_live()).await else {
            tracing::error!("alpha requests cannot be read");
            return;
        };
        for row in rows {
            if self.paused(now_ms) {
                return;
            }
            if row.run_id.is_none() {
                continue;
            }
            self.follow_alpha(&*backend, &row, now_ms).await;
        }
    }

    async fn move_alpha(
        &self,
        row: &StoredPrerelease,
        next: Next,
        run_commit: Option<String>,
        now_ms: u64,
    ) {
        let Next::To(state, tag) = next else {
            return;
        };
        let rid = row.request_id.clone();
        let _ = self
            .on_db(move |d| {
                d.prerelease_set_state(&rid, state, run_commit.as_deref(), tag.as_deref(), now_ms)
            })
            .await;
        self.forget(&row.service);
        tracing::info!(service = %row.service, state, "an alpha request moved");
    }

    async fn follow_alpha(&self, backend: &dyn Backend, row: &StoredPrerelease, now_ms: u64) {
        let rid = row.request_id.clone();
        let cfg = self
            .services
            .iter()
            .find(|s| s.name == row.service)
            .and_then(|s| s.release.as_ref().map(|r| (s, r)))
            .and_then(|(s, r)| r.prerelease.as_ref().map(|_| (s, r)));
        let age = now_ms.saturating_sub(u64::try_from(row.created_at_ms).unwrap_or(0));
        let (Some((service, release)), true) = (cfg, age <= GIVE_UP_MS) else {
            self.move_alpha(row, Next::To("lost", None), None, now_ms)
                .await;
            return;
        };
        let Some(run_id) = row.run_id else {
            return;
        };
        let info = match backend.run(&service.repo, run_id).await {
            Ok(i) => i,
            Err(e) => {
                self.pause_for(&e, now_ms);
                if matches!(e, SourceError::RateLimited { .. }) {
                    return;
                }
                let n = self
                    .on_db(move |d| d.prerelease_miss(&rid))
                    .await
                    .unwrap_or(0);
                if n >= MISSES_MAX {
                    self.move_alpha(row, Next::To("lost", None), None, now_ms)
                        .await;
                }
                return;
            }
        };
        if row.misses > 0 {
            let rid = rid.clone();
            let _ = self.on_db(move |d| d.prerelease_clear_misses(&rid)).await;
        }
        let run_commit = row.run_commit_id.clone().or(info.head_sha.clone());
        let next = match (info.status.as_str(), info.conclusion.as_deref()) {
            ("queued" | "requested" | "pending", _) => Next::To("queued", None),
            ("waiting", _) => Next::To("waiting", None),
            ("in_progress", _) => Next::To("running", None),
            ("completed", Some("success")) => {
                let tags = match backend.tags(&service.repo).await {
                    Ok(t) => t,
                    Err(e) => {
                        self.pause_for(&e, now_ms);
                        if !matches!(e, SourceError::RateLimited { .. }) {
                            let rid = rid.clone();
                            let n = self
                                .on_db(move |d| d.prerelease_miss(&rid))
                                .await
                                .unwrap_or(0);
                            if n >= MISSES_MAX {
                                self.move_alpha(row, Next::To("lost", None), run_commit, now_ms)
                                    .await;
                            }
                        }
                        return;
                    }
                };
                let built = run_commit.clone().unwrap_or_else(|| row.commit_id.clone());
                let found = parse_version(&row.version).and_then(|v| {
                    release_rules::prereleases_of(&release.tag_pattern, &v, &tags)
                        .into_iter()
                        .find(|t| t.sha == built)
                });
                match found {
                    Some(t) => Next::To("published", Some(t.name)),
                    None => {
                        let rid = rid.clone();
                        let n = self
                            .on_db(move |d| d.prerelease_pass(&rid))
                            .await
                            .unwrap_or(0);
                        if n >= NO_TAG_PASSES {
                            Next::To("not_published", None)
                        } else {
                            Next::Stay
                        }
                    }
                }
            }
            ("completed", _) => Next::To("failed", None),
            _ => Next::Stay,
        };
        let changed = match &next {
            Next::To(state, _) => *state != row.state,
            Next::Stay => false,
        };
        let learned = run_commit != row.run_commit_id;
        if changed || learned && matches!(next, Next::To(..)) {
            self.move_alpha(row, next, run_commit, now_ms).await;
        } else if learned {
            let state: &'static str = match row.state.as_str() {
                "waiting" => "waiting",
                "running" => "running",
                _ => "queued",
            };
            self.move_alpha(row, Next::To(state, None), run_commit, now_ms)
                .await;
        }
    }
}
