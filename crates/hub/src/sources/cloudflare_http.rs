//! The real [`Cloudflare`]: one `POST` of a GraphQL request over a [`Wire`].
//!
//! This file names no hyper type. The real wire is
//! [`CloudflareWire`], which sends to the one fixed URL
//! [`CLOUDFLARE_GRAPHQL_URL`] and refuses anything else.
//!
//! - The token is an analytics-read token (D7). [`AnalyticsToken`] is built
//!   only by [`AnalyticsToken::new`]; it has no `Display`, no `Serialize` and
//!   no public accessor, and its `Debug` is redacted. It reaches exactly one
//!   place: the `Authorization` header value, marked sensitive. It is never a
//!   tracing field, never in an error, the body or the URL.
//! - The headers are `Authorization`, `Content-Type`, `Accept` and
//!   `User-Agent`, and nothing else. The body is the serialised
//!   [`GraphqlRequest`]. The hub does not opt in to the account-based
//!   rate-limit mode: it sends no `X-Rate-Limit-Type`.
//! - Limits. Cloudflare allows 300 queries in five minutes for each user, and
//!   counts a request as its scopes times the dataset nodes ([`query_cost`]).
//!   The client keeps its own budget of [`BUDGET_QUERIES`] in
//!   [`BUDGET_WINDOW_SECS`]: a third, because the dashboard and other tools
//!   share the quota. A call that does not fit sends nothing and answers
//!   `RateLimited` with the time until it would.
//! - A refusal (HTTP 429, or the GraphQL code `budget`) starts a pause: 300
//!   seconds, then 600, 1200, 2400 and at most 3600. A `retry-after` header
//!   of digits on a 429 can lengthen it, up to 3600. No request is sent during
//!   a pause. Only a good answer sets the count back. A call sends at most one
//!   request and never retries.
//! - Time arithmetic saturates, the count of refusals stops growing at a small
//!   cap, and a pause never ends later than its own length after the clock's
//!   current reading, so a clock that moves cannot hold the client for long.
//!
//! An error and a log line hold fixed text and numbers only: never the token,
//! the query, the variables, a header or text from an answer.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, Method, Request};

use super::SourceError;
use super::cloudflare::{
    Cloudflare, GraphqlAnswer, GraphqlRequest, parse_graphql_answer, query_cost,
};
use super::https::{CLOUDFLARE_GRAPHQL_URL, CloudflareWire, RawAnswer, Wire, user_agent};

/// The window of the client's own budget, in seconds.
pub const BUDGET_WINDOW_SECS: u64 = 300;
/// The queries the client spends in one window: a third of Cloudflare's 300.
pub const BUDGET_QUERIES: u32 = 100;
/// The first pause after a refusal, in seconds. Each refusal doubles it.
pub const PAUSE_FIRST_SECS: u64 = 300;
/// The longest pause, in seconds.
pub const PAUSE_MAX_SECS: u64 = 3600;
/// The count of refusals stops here, so a shift cannot overflow.
const REFUSALS_CAP: u32 = 8;
/// The longest token accepted.
const TOKEN_MAX: usize = 4096;

/// The Cloudflare API token, with Account Analytics read (and Zone Analytics
/// read) and nothing else. See the module doc for where it may go.
#[derive(Clone)]
pub struct AnalyticsToken(String);

impl AnalyticsToken {
    /// The token from its text, trimmed. It must be 1 to 4096 visible ASCII
    /// characters. The reason on failure is fixed: it never holds the value or
    /// its length.
    pub fn new(text: &str) -> Result<Self, &'static str> {
        let text = text.trim();
        if text.is_empty() {
            Err("the Cloudflare token is empty")
        } else if text.len() > TOKEN_MAX || !text.bytes().all(|b| b.is_ascii_graphic()) {
            Err("the Cloudflare token is not 1 to 4096 visible ASCII characters")
        } else {
            Ok(Self(text.to_string()))
        }
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AnalyticsToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AnalyticsToken(<redacted>)")
    }
}

/// Seconds since the epoch.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn fixed(why: &str) -> SourceError {
    SourceError::Refused(why.into())
}

/// The `POST` for one GraphQL request.
pub fn request(
    token: &AnalyticsToken,
    query: &GraphqlRequest,
) -> Result<Request<Vec<u8>>, SourceError> {
    let cannot = || fixed("cannot build the request");
    let mut auth =
        HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|_| cannot())?;
    auth.set_sensitive(true);
    let agent = HeaderValue::from_str(&user_agent()).map_err(|_| cannot())?;
    let body = serde_json::to_vec(query).map_err(|_| cannot())?;
    Request::builder()
        .method(Method::POST)
        .uri(CLOUDFLARE_GRAPHQL_URL)
        .header(AUTHORIZATION, auth)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, agent)
        .body(body)
        .map_err(|_| cannot())
}

/// The seconds of a `retry-after` header that is ASCII digits only, saturating.
/// Any other form is ignored.
fn retry_after_secs(headers: &HeaderMap) -> Option<u64> {
    let value = headers.get("retry-after")?.as_bytes();
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(value.iter().fold(0u64, |n, d| {
        n.saturating_mul(10).saturating_add(u64::from(d - b'0'))
    }))
}

/// The client's own bookkeeping: what it spent in the window and its pause.
#[derive(Default)]
struct Budget {
    /// (second, cost), oldest first.
    spent: VecDeque<(u64, u32)>,
    refusals: u32,
    /// (when it ends, its own length), in seconds.
    pause: Option<(u64, u64)>,
}

impl Budget {
    /// The seconds of pause left at `now`: never more than the pause's own
    /// length, so a clock that went back cannot stretch it.
    fn pause_left(&mut self, now: u64) -> u64 {
        let Some((until, length)) = self.pause else {
            return 0;
        };
        let left = until.saturating_sub(now).min(length);
        if left == 0 {
            self.pause = None;
        } else if left < until.saturating_sub(now) {
            // The clock went back: the pause starts again from the reading it
            // has now, so that time passing shortens it.
            self.pause = Some((now.saturating_add(left), length));
        }
        left
    }

    /// Drops what left the window. An entry stamped later than `now` counts as
    /// spent now.
    fn prune(&mut self, now: u64) {
        for entry in &mut self.spent {
            entry.0 = entry.0.min(now);
        }
        while let Some(&(at, _)) = self.spent.front() {
            if now.saturating_sub(at) >= BUDGET_WINDOW_SECS {
                self.spent.pop_front();
            } else {
                break;
            }
        }
    }

    fn used(&self) -> u32 {
        self.spent
            .iter()
            .fold(0u32, |sum, (_, cost)| sum.saturating_add(*cost))
    }

    /// Spends `cost` at `now`, or gives the seconds until it would fit.
    fn reserve(&mut self, now: u64, cost: u32) -> Result<(), u64> {
        self.prune(now);
        let used = self.used();
        if used.saturating_add(cost) <= BUDGET_QUERIES {
            self.spent.push_back((now, cost));
            return Ok(());
        }
        let mut freed = 0u32;
        for &(at, spent) in &self.spent {
            freed = freed.saturating_add(spent);
            if used.saturating_sub(freed).saturating_add(cost) <= BUDGET_QUERIES {
                return Err(at
                    .saturating_add(BUDGET_WINDOW_SECS)
                    .saturating_sub(now)
                    .max(1));
            }
        }
        Err(BUDGET_WINDOW_SECS)
    }

    /// Starts a pause after a refusal and gives its length in seconds. A
    /// refusal that arrives during a pause leaves it as it is.
    fn back_off(&mut self, now: u64, retry_after: Option<u64>) -> u64 {
        let running = self.pause_left(now);
        if running > 0 {
            return running;
        }
        self.refusals = self.refusals.saturating_add(1).min(REFUSALS_CAP);
        let shift = self.refusals.saturating_sub(1).min(REFUSALS_CAP - 1);
        let own = (PAUSE_FIRST_SECS << shift).min(PAUSE_MAX_SECS);
        let pause = own.max(retry_after.unwrap_or(0).min(PAUSE_MAX_SECS));
        self.pause = Some((now.saturating_add(pause), pause));
        pause
    }
}

/// The Cloudflare client over a wire. [`HttpCloudflare::new`] gives the real
/// one.
pub struct HttpCloudflare<W: Wire = CloudflareWire> {
    token: AnalyticsToken,
    wire: W,
    clock: Clock,
    // Never held across an `.await`.
    budget: Mutex<Budget>,
}

// Not derived: the token is in there.
impl<W: Wire> fmt::Debug for HttpCloudflare<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HttpCloudflare(<Cloudflare>)")
    }
}

impl HttpCloudflare {
    /// The client on the real network. It opens no connection until the first
    /// request.
    pub fn new(token: AnalyticsToken) -> Self {
        Self::with_wire(token, CloudflareWire::new(), Arc::new(system_secs))
    }
}

impl<W: Wire> HttpCloudflare<W> {
    /// A client over `wire`, with a clock in seconds since the epoch.
    pub fn with_wire(token: AnalyticsToken, wire: W, clock: Clock) -> Self {
        Self {
            token,
            wire,
            clock,
            budget: Mutex::new(Budget::default()),
        }
    }

    fn budget(&self) -> MutexGuard<'_, Budget> {
        self.budget.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Spends `cost`, or says why the request must not be sent.
    fn reserve(&self, cost: u32) -> Result<(), SourceError> {
        if cost > BUDGET_QUERIES {
            return Err(fixed("the query costs more than the budget"));
        }
        let now = (self.clock)();
        let mut budget = self.budget();
        let paused = budget.pause_left(now);
        if paused > 0 {
            return Err(rate_limited(paused));
        }
        budget.reserve(now, cost).map_err(rate_limited)
    }

    /// Records a refusal and gives the error to return.
    fn back_off(&self, retry_after: Option<u64>) -> SourceError {
        let now = (self.clock)();
        let pause = self.budget().back_off(now, retry_after);
        tracing::warn!(
            pause_secs = pause,
            "Cloudflare refused the request: backing off"
        );
        rate_limited(pause)
    }

    /// Maps an answer: see the module doc.
    fn answer(&self, raw: RawAnswer) -> Result<GraphqlAnswer, SourceError> {
        match raw.status {
            200 => match parse_graphql_answer(&raw.body) {
                Ok(answer) => {
                    self.budget().refusals = 0;
                    Ok(answer)
                }
                Err(SourceError::RateLimited { .. }) => Err(self.back_off(None)),
                Err(error) => Err(error),
            },
            // The body is dropped unread.
            429 => Err(self.back_off(retry_after_secs(&raw.headers))),
            status @ 300..=399 => {
                tracing::warn!(status, "Cloudflare answered with a redirect");
                Err(fixed("redirect not followed"))
            }
            status @ 400..=499 => {
                tracing::warn!(status, "Cloudflare refused the request");
                Err(SourceError::Refused(format!("HTTP {status}")))
            }
            status => {
                tracing::warn!(status, "Cloudflare answered with an error status");
                Err(SourceError::Unavailable(format!("HTTP {status}")))
            }
        }
    }
}

fn rate_limited(secs: u64) -> SourceError {
    SourceError::RateLimited {
        retry_after: Some(Duration::from_secs(secs)),
    }
}

impl<W: Wire + Sync> Cloudflare for HttpCloudflare<W> {
    async fn analytics(&self, query: &GraphqlRequest) -> Result<GraphqlAnswer, SourceError> {
        // Nothing is sent, and nothing spent, unless all of these pass.
        let cost = query_cost(query)?;
        let http = request(&self.token, query)?;
        self.reserve(cost)?;
        tracing::debug!(cost, "sending one Cloudflare query");
        let raw = self.wire.send(http).await?;
        self.answer(raw)
    }
}
