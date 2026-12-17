//! The audit log (P2-01): one row for each request on a write route, allowed
//! or refused, and `GET /api/audit` to read them.
//!
//! No column is ever filled from the bytes of a request. `route` and `action`
//! come from the static [`Write`] a route declares, `reason` from [`Reason`],
//! `status` from the response and `summary` from [`Summary`], whose values are
//! static text, integers and booleans, and one exception: [`Checked`] text,
//! which can only be built from the registry's service name, a release tag and
//! a validated break-glass reason, nothing else. This module logs fixed
//! messages only.
//!
//! A refusal with no session costs a database write, so the guard's refusals
//! with no `who` pass through a per-minute budget ([`ANON_REFUSED_PER_MINUTE`]);
//! past it the answer is unchanged and no row is written.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get};
use serde_json::json;

use crate::db::Db;
use crate::deploy_checks::{BreakGlassReason, is_release_tag};
use crate::registry::Service;
use crate::stream::Clock;

/// Rows kept for each kind of row. A kind is the action, the outcome and
/// whether the row has a signed-in `who`.
pub const AUDIT_KEEP_PER_KIND: i64 = 2_000;
/// The largest `summary`, in bytes.
pub const SUMMARY_MAX: usize = 512;
/// Refused rows with no session written in one minute, the hub's own value.
pub const ANON_REFUSED_PER_MINUTE: u32 = 30;
/// The most bytes of a break-glass reason in a row, as JSON-escaped text.
pub const REASON_MAX: usize = 200;
pub const PAGE_DEFAULT: i64 = 50;
pub const PAGE_MAX: i64 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Allowed,
    Refused,
    /// The hub reserved the row and may have acted. It is never rewritten later
    /// when the hub stopped before the final update.
    Unfinished,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Allowed => "allowed",
            Outcome::Refused => "refused",
            Outcome::Unfinished => "unfinished",
        }
    }
}

/// Why a request was refused: a fixed list, never request text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    WrongHost,
    NoSession,
    Csrf,
    RateLimited,
    LockedOut,
    StepUpRequired,
    NotAllowed,
    CheckFailed,
    BadRequest,
    MethodNotAllowed,
    Unavailable,
    /// GitHub refused the token or the dispatch.
    GithubRefused,
    Other,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::WrongHost => "wrong_host",
            Reason::NoSession => "no_session",
            Reason::Csrf => "csrf",
            Reason::RateLimited => "rate_limited",
            Reason::LockedOut => "locked_out",
            Reason::StepUpRequired => "step_up_required",
            Reason::NotAllowed => "not_allowed",
            Reason::CheckFailed => "check_failed",
            Reason::BadRequest => "bad_request",
            Reason::MethodNotAllowed => "method_not_allowed",
            Reason::Unavailable => "unavailable",
            Reason::GithubRefused => "github_refused",
            Reason::Other => "other",
        }
    }

    /// The reason for a refusal that carries none of its own.
    pub fn from_status(status: StatusCode) -> Reason {
        match status.as_u16() {
            421 => Reason::WrongHost,
            401 => Reason::NoSession,
            405 => Reason::MethodNotAllowed,
            429 => Reason::RateLimited,
            503 => Reason::Unavailable,
            400 | 413 | 415 | 422 => Reason::BadRequest,
            _ => Reason::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Val {
    Str(&'static str),
    Int(i64),
    Bool(bool),
    Checked(Checked),
}

/// Text a handler has already validated: the registry's service name, a
/// release tag, or a validated break-glass reason. The field is private and
/// there is no `From`, `FromStr`, `Deserialize`, `Default` or public field, so
/// no other text can become one. Its `Debug` prints no text.
#[derive(Clone, PartialEq, Eq)]
pub struct Checked(String);

impl std::fmt::Debug for Checked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Checked(<text>)")
    }
}

impl Checked {
    /// The service's registry name, when it is at most 64 bytes.
    pub fn service(service: &Service) -> Option<Checked> {
        (!service.name.is_empty() && service.name.len() <= 64)
            .then(|| Checked(service.name.clone()))
    }

    /// A full commit id (40 or 64 characters of `0-9a-f`).
    pub fn commit(commit: &str) -> Option<Checked> {
        crate::sources::github::is_full_commit_id(commit).then(|| Checked(commit.to_string()))
    }

    /// The tag of a release the rules let through.
    pub fn allowed_tag(allowed: &crate::release_rules::Allowed) -> Option<Checked> {
        Self::tag_text(allowed.tag())
    }

    /// The tag of a matched release.
    pub fn matched_tag(matched: &crate::version_file::Matched) -> Option<Checked> {
        Self::tag_text(matched.tag())
    }

    /// A tag the service's pattern accepts, as written.
    pub fn pattern_tag(pattern: &crate::release_rules::TagPattern, tag: &str) -> Option<Checked> {
        pattern
            .stable_version(tag)
            .filter(|v| pattern.tag_for(v) == tag)
            .and_then(|_| Self::tag_text(tag))
    }

    fn tag_text(tag: &str) -> Option<Checked> {
        (!tag.is_empty()
            && tag.len() <= 64
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
        .then(|| Checked(tag.to_string()))
    }

    /// The branch of a version bump: `release-bump/v` and the version written
    /// again from its three numbers.
    pub fn bump_branch(version: &crate::release_rules::Version) -> Checked {
        Checked(crate::sources::github_rest::bump_branch_name(version))
    }

    /// A declared version, written again from its three numbers.
    pub fn declared(version: &crate::release_rules::Version) -> Checked {
        Checked(version.text())
    }

    /// A version that passes [`is_release_tag`].
    pub fn version(version: &str) -> Option<Checked> {
        is_release_tag(version).then(|| Checked(version.to_string()))
    }

    /// A validated reason, cut on a character boundary so that its JSON-escaped
    /// form is at most [`REASON_MAX`] bytes. The flag says it was cut.
    pub fn break_glass(reason: &BreakGlassReason) -> (Checked, bool) {
        let mut out = String::new();
        let mut used = 0;
        for c in reason.as_str().chars() {
            let cost = match c {
                '"' | '\\' => 2,
                c if c.is_control() => 6,
                c => c.len_utf8(),
            };
            if used + cost > REASON_MAX {
                return (Checked(out), true);
            }
            used += cost;
            out.push(c);
        }
        (Checked(out), false)
    }
}

/// The request summary of a row: a JSON object whose keys are static text and
/// whose values are static text, integers or booleans. There is no way to put a
/// string made at run time into it, so no request text can reach a row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary(Vec<(&'static str, Val)>);

impl Summary {
    pub fn new() -> Summary {
        Summary(Vec::new())
    }

    pub fn text(mut self, key: &'static str, value: &'static str) -> Summary {
        self.0.push((key, Val::Str(value)));
        self
    }

    pub fn int(mut self, key: &'static str, value: i64) -> Summary {
        self.0.push((key, Val::Int(value)));
        self
    }

    pub fn flag(mut self, key: &'static str, value: bool) -> Summary {
        self.0.push((key, Val::Bool(value)));
        self
    }

    /// Checked text: see [`Checked`].
    pub fn checked(mut self, key: &'static str, value: Checked) -> Summary {
        self.0.push((key, Val::Checked(value)));
        self
    }

    /// The JSON text, at most [`SUMMARY_MAX`] bytes.
    pub fn to_json(&self) -> String {
        let mut map = serde_json::Map::new();
        for (key, value) in &self.0 {
            let v = match value {
                Val::Str(s) => json!(s),
                Val::Int(n) => json!(n),
                Val::Bool(b) => json!(b),
                Val::Checked(c) => json!(c.0),
            };
            map.insert((*key).to_string(), v);
        }
        let text = serde_json::Value::Object(map).to_string();
        if text.len() > SUMMARY_MAX {
            "{\"truncated\":true}".to_string()
        } else {
            text
        }
    }
}

/// What a handler puts in its response extensions for the row of its request.
#[derive(Debug, Clone, Default)]
pub struct Note {
    /// The passkey row id, when the handler knows one the guard does not (a
    /// sign-in).
    pub who: Option<i64>,
    pub reason: Option<Reason>,
    pub summary: Summary,
}

impl Note {
    pub fn refused(reason: Reason) -> Note {
        Note {
            who: None,
            reason: Some(reason),
            summary: Summary::new(),
        }
    }

    pub fn allowed(who: Option<i64>, summary: Summary) -> Note {
        Note {
            who,
            reason: None,
            summary,
        }
    }
}

/// Puts `note` on a response.
pub fn noted(mut res: Response, note: Note) -> Response {
    res.extensions_mut().insert(note);
    res
}

/// Whether a write route needs a fresh passkey check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepUp {
    No,
    /// A session whose last passkey check is ten minutes old or more is refused,
    /// and a request with no session is refused too.
    Required,
    /// As `Required` for a request that carries a valid session; a request with
    /// none goes on (first-run registration has its own authority).
    WhenSignedIn,
}

/// A write route: its path, the action name its rows carry and its step-up rule.
#[derive(Debug, Clone, Copy)]
pub struct Write {
    pub path: &'static str,
    pub action: &'static str,
    pub step_up: StepUp,
}

/// Every declared route of `/api` and `/auth`: the writes by exact path, and
/// the read paths.
#[derive(Debug, Clone, Default)]
pub struct Writes {
    writes: HashMap<&'static str, Write>,
    reads: HashSet<&'static str>,
}

impl Writes {
    pub fn new() -> Writes {
        Writes::default()
    }

    pub fn write(&self, path: &str) -> Option<&Write> {
        self.writes.get(path)
    }

    /// Whether the path was declared, as a read or a write.
    pub fn knows(&self, path: &str) -> bool {
        self.writes.contains_key(path) || self.reads.contains(path)
    }

    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }

    /// Adds the routes of `other`. Panics, at start-up, when a path is declared
    /// twice (as a read or a write, in either table), so two routers cannot
    /// silently replace one another.
    pub fn merge(&mut self, other: Writes) {
        for path in other.writes.keys() {
            assert!(
                !self.knows(path) && !other.reads.contains(path),
                "route {path} is declared by two routers"
            );
        }
        for path in &other.reads {
            assert!(!self.knows(path), "route {path} is declared by two routers");
        }
        self.writes.extend(other.writes);
        self.reads.extend(other.reads);
    }
}

/// A router and the table of its write routes, built together: a route opts in
/// to the audit by naming its action where it is declared.
pub struct Routes<S = ()> {
    router: Router<S>,
    writes: Writes,
}

impl<S: Clone + Send + Sync + 'static> Default for Routes<S> {
    fn default() -> Self {
        Routes::new()
    }
}

impl<S: Clone + Send + Sync + 'static> Routes<S> {
    pub fn new() -> Routes<S> {
        Routes {
            router: Router::new(),
            writes: Writes::new(),
        }
    }

    /// A route that changes nothing. The guard answers `405` to any method but
    /// `GET` and `HEAD` on it.
    pub fn read(mut self, path: &'static str, method: MethodRouter<S>) -> Routes<S> {
        self.writes.reads.insert(path);
        self.router = self.router.route(path, method);
        self
    }

    /// A route that acts. Each request on it gets one audit row.
    pub fn write(
        mut self,
        path: &'static str,
        action: &'static str,
        step_up: StepUp,
        method: MethodRouter<S>,
    ) -> Routes<S> {
        assert!(
            (1..=64).contains(&action.len()) && (1..=64).contains(&path.len()),
            "an audit route and action are 1 to 64 bytes"
        );
        let w = Write {
            path,
            action,
            step_up,
        };
        assert!(
            self.writes.writes.insert(path, w).is_none(),
            "a write route is declared once"
        );
        self.router = self.router.route(path, method);
        self
    }

    pub fn with_state(self, state: S) -> Routes<()> {
        Routes {
            router: self.router.with_state(state),
            writes: self.writes,
        }
    }
}

impl Routes<()> {
    pub fn into_parts(self) -> (Router, Writes) {
        (self.router, self.writes)
    }
}

/// The row to insert.
pub struct NewRow {
    pub who: Option<i64>,
    pub route: &'static str,
    pub action: &'static str,
    pub outcome: Outcome,
    pub reason: Option<Reason>,
    pub status: Option<u16>,
    pub summary: Summary,
}

/// One row as it is read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRow {
    pub id: i64,
    pub at_ms: i64,
    pub who: Option<i64>,
    pub route: String,
    pub action: String,
    pub outcome: String,
    pub reason: Option<String>,
    pub status: Option<i64>,
    pub summary: String,
}

/// A row could not be written. The guard answers `503` (it fails closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditError;

/// Where the guard records rows: the database, the injected clock and the
/// retention limit.
pub struct Audit {
    db: Db,
    clock: Arc<dyn Clock>,
    keep: i64,
    anon_limit: u32,
    window: Mutex<Window>,
}

/// The minute the budget of refused rows with no session counts in.
#[derive(Default)]
struct Window {
    minute: u64,
    written: u32,
    dropped: u64,
}

impl std::fmt::Debug for Audit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Audit")
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

impl Audit {
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Audit {
        Audit::with_limits(db, clock, AUDIT_KEEP_PER_KIND)
    }

    /// With a smaller `keep`, for tests.
    pub fn with_limits(db: Db, clock: Arc<dyn Clock>, keep: i64) -> Audit {
        Audit {
            db,
            clock,
            keep: keep.max(1),
            anon_limit: ANON_REFUSED_PER_MINUTE,
            window: Mutex::new(Window::default()),
        }
    }

    /// With a smaller budget of refused rows with no session, for tests.
    pub fn with_anon_budget(mut self, per_minute: u32) -> Audit {
        self.anon_limit = per_minute;
        self
    }

    /// Whether one more refused row with no session fits this minute. The
    /// first call of a new minute logs, once, how many the last minute dropped.
    /// The lock is not held across an `.await`.
    fn admit_anonymous(&self) -> bool {
        let minute = self.clock.now_ms() / 60_000;
        let mut w = self.window.lock().unwrap_or_else(|p| p.into_inner());
        if w.minute != minute {
            if w.dropped > 0 {
                tracing::warn!(
                    dropped = w.dropped,
                    "audit: refused rows with no session over the per-minute budget were not written"
                );
            }
            *w = Window {
                minute,
                ..Window::default()
            };
        }
        if w.written < self.anon_limit {
            w.written += 1;
            true
        } else {
            w.dropped += 1;
            false
        }
    }

    /// The guard's refusal of a request. A refused row with no `who` is
    /// budgeted: `Ok(false)` says it was not written (the answer is the same).
    /// Every other row is written: `Ok(true)`.
    pub async fn record_refusal(self: &Arc<Self>, row: NewRow) -> Result<bool, AuditError> {
        if row.outcome == Outcome::Refused && row.who.is_none() && !self.admit_anonymous() {
            return Ok(false);
        }
        self.record(row).await.map(|_| true)
    }

    fn now(&self) -> i64 {
        i64::try_from(self.clock.now_ms()).unwrap_or(i64::MAX)
    }

    /// Writes one row. `Err` holds nothing: the caller fails closed.
    pub async fn record(self: &Arc<Self>, row: NewRow) -> Result<i64, AuditError> {
        let me = self.clone();
        let at = self.now();
        match blocking(move || me.db.insert_audit(at, &row, me.keep)).await {
            Some(Ok(id)) => Ok(id),
            _ => {
                tracing::error!("audit row cannot be written");
                Err(AuditError)
            }
        }
    }

    /// Sets the outcome of a reserved row.
    pub async fn finish(
        self: &Arc<Self>,
        id: i64,
        outcome: Outcome,
        reason: Option<Reason>,
        status: u16,
        who: Option<i64>,
        summary: Summary,
    ) -> Result<(), AuditError> {
        let me = self.clone();
        let done = blocking(move || {
            me.db
                .finish_audit(id, outcome, reason, status, who, &summary, me.keep)
        })
        .await;
        match done {
            Some(Ok(())) => Ok(()),
            _ => {
                tracing::error!("audit row cannot be finished");
                Err(AuditError)
            }
        }
    }
}

impl Db {
    fn prune_audit_kind(
        tx: &rusqlite::Transaction<'_>,
        action: &str,
        outcome: &str,
        anonymous: bool,
        keep: i64,
    ) -> Result<(), String> {
        tx.execute(
            "DELETE FROM audit WHERE action = ?1 AND outcome = ?2 AND (who IS NULL) = ?3 \
             AND id <= (SELECT id FROM audit WHERE action = ?1 AND outcome = ?2 \
             AND (who IS NULL) = ?3 ORDER BY id DESC LIMIT 1 OFFSET ?4)",
            (action, outcome, i64::from(anonymous), keep),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// Inserts a row and prunes the kind it lands in, in one transaction.
    pub fn insert_audit(&self, at_ms: i64, row: &NewRow, keep: i64) -> Result<i64, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO audit (at_ms, who, route, action, outcome, reason, status, summary) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (
                at_ms,
                row.who,
                row.route,
                row.action,
                row.outcome.as_str(),
                row.reason.map(Reason::as_str),
                row.status.map(i64::from),
                row.summary.to_json(),
            ),
        )
        .map_err(|e| e.to_string())?;
        let id = tx.last_insert_rowid();
        Self::prune_audit_kind(
            &tx,
            row.action,
            row.outcome.as_str(),
            row.who.is_none(),
            keep,
        )?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Sets the outcome, reason, status, who and summary of a row, and prunes
    /// the kind it is now in. It fails when the row is gone.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_audit(
        &self,
        id: i64,
        outcome: Outcome,
        reason: Option<Reason>,
        status: u16,
        who: Option<i64>,
        summary: &Summary,
        keep: i64,
    ) -> Result<(), String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let n = tx
            .execute(
                "UPDATE audit SET outcome = ?2, reason = ?3, status = ?4, who = ?5, \
                 summary = ?6 WHERE id = ?1",
                (
                    id,
                    outcome.as_str(),
                    reason.map(Reason::as_str),
                    i64::from(status),
                    who,
                    summary.to_json(),
                ),
            )
            .map_err(|e| e.to_string())?;
        if n != 1 {
            return Err("audit row is gone".to_string());
        }
        let action: String = tx
            .query_row("SELECT action FROM audit WHERE id = ?1", [id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        Self::prune_audit_kind(&tx, &action, outcome.as_str(), who.is_none(), keep)?;
        tx.commit().map_err(|e| e.to_string())
    }

    /// Newest first. `before` is an exclusive upper bound on the id.
    pub fn audit_page(&self, before: Option<i64>, limit: i64) -> Result<Vec<AuditRow>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, at_ms, who, route, action, outcome, reason, status, summary \
                 FROM audit WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map((before.unwrap_or(i64::MAX), limit), |r| {
            Ok(AuditRow {
                id: r.get(0)?,
                at_ms: r.get(1)?,
                who: r.get(2)?,
                route: r.get(3)?,
                action: r.get(4)?,
                outcome: r.get(5)?,
                reason: r.get(6)?,
                status: r.get(7)?,
                summary: r.get(8)?,
            })
        })
        .and_then(|rows| rows.collect())
        .map_err(|e| e.to_string())
    }
}

/// `GET /api/audit`, read-only. It is under the session guard like every
/// `/api` route; no route edits or deletes a row.
pub fn router(audit: Arc<Audit>) -> Router {
    Router::new()
        .route("/api/audit", get(page))
        .with_state(audit)
}

fn digits(text: &str) -> Option<&str> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())).then_some(text)
}

/// `before` and `limit` from the raw query. `None` is a refusal: an unknown or
/// repeated key, or a value that is not plain digits in range. No
/// percent-decoding is done.
fn parse_query(query: Option<&str>) -> Option<(Option<i64>, i64)> {
    let mut before = None;
    let mut limit = None;
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        for part in q.split('&') {
            let (key, value) = part.split_once('=')?;
            match key {
                "before" if before.is_none() => {
                    let v = digits(value).filter(|v| v.len() <= 19)?;
                    before = Some(v.parse::<i64>().ok()?);
                }
                "limit" if limit.is_none() => {
                    let v = digits(value).filter(|v| v.len() <= 3)?;
                    let n = v.parse::<i64>().ok()?;
                    if !(1..=PAGE_MAX).contains(&n) {
                        return None;
                    }
                    limit = Some(n);
                }
                _ => return None,
            }
        }
    }
    Some((before, limit.unwrap_or(PAGE_DEFAULT)))
}

async fn page(State(audit): State<Arc<Audit>>, req: Request) -> Response {
    let Some((before, limit)) = parse_query(req.uri().query()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let me = audit.clone();
    let rows = blocking(move || me.db.audit_page(before, limit + 1)).await;
    let Some(Ok(mut rows)) = rows else {
        tracing::error!("audit rows cannot be read");
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let next_before = if more {
        rows.last().map(|r| r.id)
    } else {
        None
    };
    let items: Vec<_> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "at_ms": r.at_ms,
                "who": r.who,
                "route": r.route,
                "action": r.action,
                "outcome": r.outcome,
                "reason": r.reason,
                "status": r.status,
                "summary": serde_json::from_str::<serde_json::Value>(&r.summary)
                    .unwrap_or(serde_json::Value::Null),
            })
        })
        .collect();
    (
        StatusCode::OK,
        axum::Json(json!({"items": items, "next_before": next_before})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};

    fn writes_of(write: Option<&'static str>, read: Option<&'static str>) -> Writes {
        let mut r = Routes::<()>::new();
        if let Some(p) = write {
            r = r.write(p, "x", StepUp::No, post(|| async {}));
        }
        if let Some(p) = read {
            r = r.read(p, get(|| async {}));
        }
        r.into_parts().1
    }

    #[test]
    fn disjoint_routers_merge() {
        let mut a = writes_of(Some("/api/x"), None);
        a.merge(writes_of(None, Some("/api/y")));
        assert!(a.knows("/api/x") && a.knows("/api/y"));
    }

    #[test]
    #[should_panic(expected = "declared by two routers")]
    fn two_routers_with_one_write_path_panic() {
        let mut a = writes_of(Some("/api/x"), None);
        a.merge(writes_of(Some("/api/x"), None));
    }

    #[test]
    #[should_panic(expected = "declared by two routers")]
    fn two_routers_with_one_read_path_panic() {
        let mut a = writes_of(None, Some("/api/y"));
        a.merge(writes_of(None, Some("/api/y")));
    }

    #[test]
    #[should_panic(expected = "declared by two routers")]
    fn a_read_and_a_write_on_one_path_panic() {
        let mut a = writes_of(None, Some("/api/x"));
        a.merge(writes_of(Some("/api/x"), None));
    }

    #[test]
    fn a_summary_is_a_json_object_of_fixed_values() {
        let s = Summary::new()
            .text("check", "challenge")
            .int("passkey", 3)
            .flag("ok", true);
        assert_eq!(
            s.to_json(),
            r#"{"check":"challenge","ok":true,"passkey":3}"#
        );
        assert_eq!(Summary::new().to_json(), "{}");
    }

    #[test]
    fn a_summary_over_the_cap_is_replaced() {
        let keys: [&'static str; 40] = [
            "k00000000000",
            "k00000000001",
            "k00000000002",
            "k00000000003",
            "k00000000004",
            "k00000000005",
            "k00000000006",
            "k00000000007",
            "k00000000008",
            "k00000000009",
            "k00000000010",
            "k00000000011",
            "k00000000012",
            "k00000000013",
            "k00000000014",
            "k00000000015",
            "k00000000016",
            "k00000000017",
            "k00000000018",
            "k00000000019",
            "k00000000020",
            "k00000000021",
            "k00000000022",
            "k00000000023",
            "k00000000024",
            "k00000000025",
            "k00000000026",
            "k00000000027",
            "k00000000028",
            "k00000000029",
            "k00000000030",
            "k00000000031",
            "k00000000032",
            "k00000000033",
            "k00000000034",
            "k00000000035",
            "k00000000036",
            "k00000000037",
            "k00000000038",
            "k00000000039",
        ];
        let mut big = Summary::new();
        for k in keys {
            big = big.int(k, 123_456_789);
        }
        assert_eq!(big.to_json(), "{\"truncated\":true}");
    }

    #[test]
    fn reasons_are_lower_case_words() {
        for r in [
            Reason::WrongHost,
            Reason::NoSession,
            Reason::Csrf,
            Reason::RateLimited,
            Reason::LockedOut,
            Reason::StepUpRequired,
            Reason::NotAllowed,
            Reason::CheckFailed,
            Reason::BadRequest,
            Reason::MethodNotAllowed,
            Reason::Unavailable,
            Reason::GithubRefused,
            Reason::Other,
        ] {
            let t = r.as_str();
            assert!(t.len() <= 32 && t.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        }
    }

    #[test]
    fn the_query_takes_plain_digits_and_nothing_else() {
        assert_eq!(parse_query(None), Some((None, 50)));
        assert_eq!(parse_query(Some("")), Some((None, 50)));
        assert_eq!(parse_query(Some("limit=1")), Some((None, 1)));
        assert_eq!(
            parse_query(Some("limit=200&before=7")),
            Some((Some(7), 200))
        );
        for bad in [
            "limit=0",
            "limit=201",
            "limit=abc",
            "limit=",
            "limit=+5",
            "limit=%35",
            "limit=1&limit=2",
            "before=-1",
            "before= 1",
            "before=1%20",
            "before=99999999999999999999",
            "before=9223372036854775808",
            "other=1",
            "limit",
            "limit=5&",
            "&",
        ] {
            assert_eq!(parse_query(Some(bad)), None, "{bad}");
        }
    }
}
