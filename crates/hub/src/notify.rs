//! Discord lines (P2-05): a line for each deploy the panel started that goes
//! live, fails or rolls back, queued in the `discord_outbox` table and sent by
//! a separate task.
//!
//! The follower queues a line in the transaction that moves the run to its
//! final state ([`Db::dispatch_set_final`]), keyed by request id and state, so
//! a line is queued once. The [`Sender`] posts the oldest pending line, marks
//! it sent on a 2xx, waits as Discord asks on a 429, and gives a line up after
//! twelve failed attempts, after two hours, or at once when the webhook is
//! refused. A line is queued once and sent at least once: if the hub stops, or
//! the connection drops, between Discord's answer and the row update, the line
//! can appear twice.
//!
//! The webhook URL is held by [`DiscordWebhook`] and used for the one request
//! in [`Sender::request`]. No log line, error, row or `Debug` text holds it, a
//! request, an answer body or a wire error's text. No log line is written
//! inside a `spawn_blocking` closure. Nothing here sleeps except
//! [`run_sender`]: [`Sender::step`] takes its time from the injected clock and
//! returns how long to wait.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::header::{CONTENT_TYPE, USER_AGENT};
use axum::http::{HeaderValue, Method, Request};
use rusqlite::params;
use tokio::sync::{Notify, watch};

use crate::db::Db;
use crate::deploy_checks::is_release_tag;
use crate::dispatch::RunState;
use crate::secrets::DiscordWebhook;
use crate::sources::SourceError;
use crate::sources::https::{DiscordWire, RawAnswer, Wire, user_agent};
use crate::stream::Clock;

const SECOND_MS: u64 = 1000;
/// A line older than this when it would be sent is given up (the hub's own
/// value). Twelve attempts take about 94 minutes, so the limits agree.
pub const MAX_AGE_MS: u64 = 2 * 3600 * SECOND_MS;
/// Failed attempts after which a line is given up (the hub's own value).
pub const MAX_ATTEMPTS: i64 = 12;
/// The wait after the n-th failed attempt: 10 s, 30 s, 1, 2, 5 and 10 minutes,
/// then 15 minutes each (the hub's own values).
pub const BACKOFF_SECS: [u64; 6] = [10, 30, 60, 120, 300, 600];
/// The wait after the seventh failed attempt and each one after it.
pub const BACKOFF_LAST_SECS: u64 = 900;
/// A 429 that gives no usable wait waits this long (the hub's own value).
pub const RATE_DEFAULT_SECS: f64 = 60.0;
/// A 429's wait is kept between these (the hub's own values).
pub const RATE_MIN_SECS: f64 = 1.0;
pub const RATE_MAX_SECS: f64 = 300.0;
/// Sent and given-up rows are pruned this long after they were done (the
/// hub's own value).
pub const RETAIN_MS: u64 = 30 * 86_400 * SECOND_MS;
/// Done rows past the newest this many are pruned (the hub's own value).
pub const RETAIN_ROWS: i64 = 1000;
/// The wait when there is nothing to send.
const IDLE: Duration = Duration::from_secs(60);
/// The wait after a failed row update.
const DB_PAUSE_MS: u64 = 10 * SECOND_MS;
const AT_LEAST: Duration = Duration::from_secs(1);

// ---- the line ----

/// The fixed line for a final state, or `None` for any other state, an
/// environment that is not `staging` or `prod`, or a version that is not a
/// release tag. `run_url` is the link the hub built; it is written inside
/// angle brackets so Discord does not make a preview of it.
pub fn line(
    service: &str,
    env: &str,
    version: &str,
    state: RunState,
    run_url: &str,
) -> Option<String> {
    let env = match env {
        "staging" => "staging",
        "prod" => "production",
        _ => return None,
    };
    if !is_release_tag(version) {
        return None;
    }
    let what = match state {
        RunState::Live => "is live on",
        RunState::Failed => "failed on",
        RunState::RolledBack => "was rolled back on",
        _ => return None,
    };
    Some(format!(
        "Deploy: {service} {version} {what} {env}. <{run_url}>"
    ))
}

/// The JSON body of a post: the line, no mention can be parsed from it, and
/// the flag `SUPPRESS_EMBEDS` (4).
pub fn payload(text: &str) -> String {
    let content = serde_json::Value::String(text.to_string()).to_string();
    format!(r#"{{"content": {content}, "allowed_mentions": {{"parse": []}}, "flags": 4}}"#)
}

// ---- the table ----

/// One row of `discord_outbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRow {
    pub id: i64,
    pub request_id: String,
    pub state: String,
    pub body: String,
    pub queued_at_ms: i64,
    pub attempts: i64,
    pub next_at_ms: i64,
    pub outcome: String,
    pub done_at_ms: Option<i64>,
}

const OUTBOX_COLS: &str =
    "id, request_id, state, body, queued_at_ms, attempts, next_at_ms, outcome, done_at_ms";

fn outbox_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxRow> {
    Ok(OutboxRow {
        id: r.get(0)?,
        request_id: r.get(1)?,
        state: r.get(2)?,
        body: r.get(3)?,
        queued_at_ms: r.get(4)?,
        attempts: r.get(5)?,
        next_at_ms: r.get(6)?,
        outcome: r.get(7)?,
        done_at_ms: r.get(8)?,
    })
}

fn ms(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl Db {
    /// The oldest line not yet sent or given up.
    pub fn outbox_next(&self) -> Result<Option<OutboxRow>, String> {
        match self.lock().query_row(
            &format!(
                "SELECT {OUTBOX_COLS} FROM discord_outbox WHERE outcome = 'pending' \
                 ORDER BY id LIMIT 1"
            ),
            [],
            outbox_row,
        ) {
            Ok(r) => Ok(Some(r)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Marks a pending line sent.
    pub fn outbox_sent(&self, id: i64, now_ms: u64) -> Result<(), String> {
        self.lock()
            .execute(
                "UPDATE discord_outbox SET outcome = 'sent', done_at_ms = ?2 \
                 WHERE id = ?1 AND outcome = 'pending'",
                params![id, ms(now_ms)],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Marks a pending line given up, with the attempts it had.
    pub fn outbox_give_up(&self, id: i64, attempts: i64, now_ms: u64) -> Result<(), String> {
        self.lock()
            .execute(
                "UPDATE discord_outbox SET outcome = 'given_up', done_at_ms = ?2, attempts = ?3 \
                 WHERE id = ?1 AND outcome = 'pending'",
                params![id, ms(now_ms), attempts],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Stores the attempt count and the time before which the line is not tried.
    pub fn outbox_retry(&self, id: i64, attempts: i64, next_at_ms: u64) -> Result<(), String> {
        self.lock()
            .execute(
                "UPDATE discord_outbox SET attempts = ?2, next_at_ms = ?3 \
                 WHERE id = ?1 AND outcome = 'pending'",
                params![id, attempts, ms(next_at_ms)],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Deletes done rows older than the retention and done rows past the newest
    /// [`RETAIN_ROWS`]. A pending row is never deleted.
    pub fn outbox_prune(&self, now_ms: u64) -> Result<usize, String> {
        self.lock()
            .execute(
                "DELETE FROM discord_outbox WHERE outcome <> 'pending' AND \
                 (done_at_ms < ?1 OR id NOT IN (SELECT id FROM discord_outbox \
                  WHERE outcome <> 'pending' ORDER BY done_at_ms DESC, id DESC LIMIT ?2))",
                params![ms(now_ms.saturating_sub(RETAIN_MS)), RETAIN_ROWS],
            )
            .map_err(|e| e.to_string())
    }

    /// Every row, oldest first.
    pub fn outbox_rows(&self) -> Result<Vec<OutboxRow>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {OUTBOX_COLS} FROM discord_outbox ORDER BY id"
            ))
            .map_err(|e| e.to_string())?;
        stmt.query_map([], outbox_row)
            .and_then(|r| r.collect())
            .map_err(|e| e.to_string())
    }
}

// ---- the sender ----

/// What one answer means for the line.
#[derive(Debug, PartialEq)]
enum Answer {
    Sent,
    /// A 429: wait this long. It is not an attempt.
    Limited(Duration),
    /// A 400: this line is wrong. The next may go.
    BadLine,
    /// A 401, 403 or 404: the webhook is refused.
    Refused(u16),
    /// A wire error or any other status (0 for none): an attempt.
    Failed(u16),
}

/// The wait a 429 asks for, from the `Retry-After` header or the body's
/// `retry_after` (seconds, may be decimal). A value that is not a finite number
/// of zero or more is missing, and missing is 60 seconds. The wait is kept
/// between 1 and 300 seconds.
fn rate_wait(raw: &RawAnswer) -> Duration {
    let usable = |x: f64| (x.is_finite() && x >= 0.0).then_some(x);
    let header = raw
        .headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|t| t.trim().parse::<f64>().ok())
        .and_then(usable);
    let body = || {
        serde_json::from_slice::<serde_json::Value>(&raw.body)
            .ok()?
            .get("retry_after")?
            .as_f64()
            .and_then(usable)
    };
    let secs = header
        .or_else(body)
        .unwrap_or(RATE_DEFAULT_SECS)
        .clamp(RATE_MIN_SECS, RATE_MAX_SECS);
    Duration::from_secs_f64(secs)
}

fn classify(result: &Result<RawAnswer, SourceError>) -> Answer {
    match result {
        Err(_) => Answer::Failed(0),
        Ok(raw) => match raw.status {
            200..=299 => Answer::Sent,
            429 => Answer::Limited(rate_wait(raw)),
            400 => Answer::BadLine,
            s @ (401 | 403 | 404) => Answer::Refused(s),
            s => Answer::Failed(s),
        },
    }
}

/// The wait after the `attempts`-th failed attempt.
pub fn backoff(attempts: i64) -> Duration {
    let n = usize::try_from(attempts.max(1) - 1).unwrap_or(usize::MAX);
    Duration::from_secs(BACKOFF_SECS.get(n).copied().unwrap_or(BACKOFF_LAST_SECS))
}

#[derive(Default)]
struct Mem {
    /// No request is made before this time, whatever the rows say.
    pause_until_ms: u64,
    /// The status that refused the webhook: no request is made after it.
    refused: Option<u16>,
    /// A line Discord accepted whose row could not be marked sent.
    accepted: Option<i64>,
}

/// Posts the oldest pending line. See the module doc.
pub struct Sender<W: Wire = DiscordWire> {
    db: Db,
    webhook: DiscordWebhook,
    wire: W,
    clock: Arc<dyn Clock>,
    wake: Arc<Notify>,
    mem: Mutex<Mem>,
}

// Not derived: the webhook is in it.
impl<W: Wire> std::fmt::Debug for Sender<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sender(<Discord>)")
    }
}

impl Sender<DiscordWire> {
    /// A sender on the real network. It opens no connection until the first
    /// post.
    pub fn new(
        db: Db,
        webhook: DiscordWebhook,
        clock: Arc<dyn Clock>,
        wake: Arc<Notify>,
    ) -> Sender<DiscordWire> {
        Sender::with_wire(db, webhook, DiscordWire::new(), clock, wake)
    }
}

impl<W: Wire> Sender<W> {
    pub fn with_wire(
        db: Db,
        webhook: DiscordWebhook,
        wire: W,
        clock: Arc<dyn Clock>,
        wake: Arc<Notify>,
    ) -> Sender<W> {
        Sender {
            db,
            webhook,
            wire,
            clock,
            wake,
            mem: Mutex::new(Mem::default()),
        }
    }

    fn mem(&self) -> std::sync::MutexGuard<'_, Mem> {
        self.mem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn on_db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Db) -> Result<T, String> + Send + 'static,
    ) -> Option<T> {
        let db = self.db.clone();
        match tokio::task::spawn_blocking(move || f(&db)).await {
            Ok(Ok(v)) => Some(v),
            _ => None,
        }
    }

    /// The one request: a POST of the line to the webhook, with the two
    /// headers and nothing else. It is never formatted.
    fn request(&self, text: &str) -> Option<Request<Vec<u8>>> {
        Request::builder()
            .method(Method::POST)
            .uri(self.webhook.expose_url())
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, HeaderValue::from_str(&user_agent()).ok()?)
            .body(payload(text).into_bytes())
            .ok()
    }

    fn pause(&self, until_ms: u64) {
        let mut m = self.mem();
        m.pause_until_ms = m.pause_until_ms.max(until_ms);
    }

    /// Gives a line up and logs the one fixed line.
    async fn give_up(&self, row: &OutboxRow, status: u16, now: u64) {
        let (id, attempts) = (row.id, row.attempts);
        if self
            .on_db(move |d| d.outbox_give_up(id, attempts, now))
            .await
            .is_none()
        {
            tracing::error!("a Discord line cannot be marked");
            self.pause(now.saturating_add(DB_PAUSE_MS));
        }
        tracing::warn!(
            attempts = row.attempts,
            status,
            "a Discord line was given up"
        );
    }

    /// One attempt. It returns how long to wait before the next useful step:
    /// nothing after a line was sent, at least a second otherwise.
    pub async fn step(&self) -> Duration {
        let now = self.clock.now_ms();
        let until = self.mem().pause_until_ms;
        if until > now {
            return Duration::from_millis(until - now).max(AT_LEAST);
        }
        if self.on_db(move |d| d.outbox_prune(now)).await.is_none() {
            tracing::error!("Discord lines cannot be pruned");
            self.pause(now.saturating_add(DB_PAUSE_MS));
            return AT_LEAST.max(Duration::from_millis(DB_PAUSE_MS));
        }
        // A line Discord accepted: only its row is tried again.
        let accepted = self.mem().accepted;
        if let Some(id) = accepted {
            if self.on_db(move |d| d.outbox_sent(id, now)).await.is_some() {
                self.mem().accepted = None;
                return Duration::ZERO;
            }
            tracing::error!("a sent Discord line cannot be marked");
            self.pause(now.saturating_add(DB_PAUSE_MS));
            return AT_LEAST.max(Duration::from_millis(DB_PAUSE_MS));
        }
        let Some(next) = self.on_db(|d| d.outbox_next()).await else {
            tracing::error!("Discord lines cannot be read");
            self.pause(now.saturating_add(DB_PAUSE_MS));
            return AT_LEAST.max(Duration::from_millis(DB_PAUSE_MS));
        };
        let Some(row) = next else {
            return IDLE;
        };
        let queued = u64::try_from(row.queued_at_ms).unwrap_or(0);
        let refused = self.mem().refused;
        if let Some(status) = refused {
            self.give_up(&row, status, now).await;
            return AT_LEAST;
        }
        if now.saturating_sub(queued) > MAX_AGE_MS {
            self.give_up(&row, 0, now).await;
            return AT_LEAST;
        }
        let due = u64::try_from(row.next_at_ms).unwrap_or(0);
        if due > now {
            self.pause(due);
            return Duration::from_millis(due - now).max(AT_LEAST);
        }
        let Some(request) = self.request(&row.body) else {
            self.give_up(&row, 0, now).await;
            return AT_LEAST;
        };
        let result = self.wire.send(request).await;
        let now = self.clock.now_ms();
        let id = row.id;
        match classify(&result) {
            Answer::Sent => {
                if self.on_db(move |d| d.outbox_sent(id, now)).await.is_none() {
                    // Never post it again: only the row update is tried again.
                    self.mem().accepted = Some(id);
                    tracing::error!("a sent Discord line cannot be marked");
                    self.pause(now.saturating_add(DB_PAUSE_MS));
                    return AT_LEAST.max(Duration::from_millis(DB_PAUSE_MS));
                }
                Duration::ZERO
            }
            Answer::Limited(wait) => {
                tracing::debug!("Discord asked for a pause");
                self.pause(now.saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)));
                wait.max(AT_LEAST)
            }
            Answer::BadLine => {
                self.give_up(&row, 400, now).await;
                self.pause(now.saturating_add(SECOND_MS));
                AT_LEAST
            }
            Answer::Refused(status) => {
                self.mem().refused = Some(status);
                self.give_up(&row, status, now).await;
                tracing::error!(
                    status,
                    "Discord refused the webhook: no line will be sent until the hub restarts"
                );
                self.pause(now.saturating_add(SECOND_MS));
                AT_LEAST
            }
            Answer::Failed(status) => {
                let attempts = row.attempts.saturating_add(1);
                if attempts >= MAX_ATTEMPTS {
                    let mut last = row.clone();
                    last.attempts = attempts;
                    self.give_up(&last, status, now).await;
                    self.pause(now.saturating_add(SECOND_MS));
                    return AT_LEAST;
                }
                let wait = backoff(attempts);
                let at = now.saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
                self.pause(at);
                tracing::debug!(attempts, "a Discord line failed and will be tried again");
                if self
                    .on_db(move |d| d.outbox_retry(id, attempts, at))
                    .await
                    .is_none()
                {
                    tracing::error!("a Discord line cannot be marked");
                }
                wait
            }
        }
    }
}

/// Runs the sender until `stop` turns true: one step, then the wait it asks
/// for, a new line or the stop. The only code that sleeps.
pub async fn run_sender<W: Wire + Send + Sync + 'static>(
    sender: Arc<Sender<W>>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        if *stop.borrow() {
            return;
        }
        let wait = sender.step().await;
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = sender.wake.notified() => {}
            r = stop.changed() => {
                if r.is_err() || *stop.borrow() {
                    return;
                }
            }
        }
    }
}
