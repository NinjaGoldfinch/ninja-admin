//! The real [`Transport`]: HTTPS to `api.github.com`, signed in as a GitHub
//! App. The same file holds a second wire, [`ServiceWire`], for the contract
//! client.
//!
//! The file has two layers. The pure layer checks paths, builds requests,
//! keeps the installation token and the `ETag` store, and maps answers. It
//! talks to the network only through the small [`Wire`] seam, so tests run it
//! over a double with no connection. [`HyperWire`] is the thin layer that
//! alone opens sockets, with [`ServiceWire`], [`CloudflareWire`] and
//! [`DiscordWire`]. They are the only code in the hub that names a hyper client.
//!
//! - GitHub's base URL is the constant [`BASE`]: no config key, no environment
//!   variable, HTTPS only, and no redirect is followed. The roots are the
//!   compiled-in `webpki` roots. There is no proxy support. [`HyperWire`] is
//!   `https_only()` and the contract client does not change it.
//! - [`ServiceWire`] is a second client with its own pool for the services on
//!   the tailnet. It accepts `http` and `https`; the URL comes from
//!   `contract_http`, built from the configured admin URL. It has its own
//!   timeouts and a smaller body cap, follows no redirect and has no proxy.
//! - [`CloudflareWire`] is a third client with its own pool, for the one URL
//!   [`CLOUDFLARE_GRAPHQL_URL`]. Before it builds anything it refuses, with
//!   fixed text, any request that is not a POST to exactly that URL. HTTPS
//!   only, the compiled-in roots, HTTP/1, no proxy and no redirect, with its
//!   own total timeout and body cap.
//! - [`DiscordWire`] is a fourth client with its own pool, for the deploy lines
//!   (P2-05). Before it builds anything it refuses, with fixed text that does
//!   not echo the URI, any request that is not a POST to
//!   `https://discord.com/api/webhooks/{id}/{token}?wait=true`. HTTPS only, the
//!   compiled-in roots, HTTP/1, no proxy and no redirect, with its own
//!   timeouts and a small body cap.
//! - A path is joined to the base as plain text, never with URL-join rules,
//!   after a check that it begins with exactly one `/` and holds printable
//!   ASCII only.
//! - Conditional requests: each path's `ETag` and body are remembered, a 304
//!   is handed back as the remembered 200, and an answer not asked for in 75
//!   minutes is dropped. A 304 does not count against GitHub's rate limit.
//! - The installation token lives in memory, is made again after 50 minutes,
//!   and is made once more on a 401. A sign-in that fails (other than by a
//!   rate limit) is not tried again for 60 seconds.
//!
//! No error or log line from here holds a token, a header value, a path, a
//! link or text from an answer body, and the text of a hyper, rustls or ring
//! error is never used.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, ETAG, IF_NONE_MATCH, USER_AGENT};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use tokio::sync::Mutex as AsyncMutex;

use super::SourceError;
use super::github::rate_limit;
use super::github_app::{self, GitHubApp, TokenCache};
use super::github_rest::{
    self, BumpError, BumpFailure, BumpOpened, BumpStep, BumpWrite, DispatchError, DispatchRequest,
    DispatchedRun, HttpAnswer, TagMade, Transport, WriteError, dispatch_body, dispatch_path,
    judge_tag_answer, notes_body, parse_dispatch_answer, ref_answer_matches, ref_body,
    ref_exists_answer, ruleset_answer, tag_body,
};
use crate::build_info::VERSION;
use crate::signing::SignedTag;

/// GitHub's base URL: not configurable. (The services are the other peers,
/// reached through [`ServiceWire`].)
pub const BASE: &str = "https://api.github.com";
const HOST: &str = "api.github.com";

/// The REST API version asked for.
pub const API_VERSION: &str = "2026-03-10";

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
/// The token request and the dispatch POST each get this long of their own.
pub const DISPATCH_STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// The pool drops an idle connection after this, so that each 60 second sweep
/// starts on a fresh one and not on one GitHub has closed.
pub const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest answer body read.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// A remembered answer is dropped when its path was not asked for in this
/// time: 75 minutes, longer than the collector's longest pause.
pub const ETAG_TTL_SECS: u64 = 75 * 60;
pub const ETAG_MAX_ENTRIES: usize = 1024;
pub const ETAG_MAX_BYTES: usize = 32 * 1024 * 1024;

/// After a failed sign-in (not a rate limit) no new one is tried for this long.
pub const SIGN_IN_COOLDOWN_SECS: u64 = 60;

/// The `User-Agent` value.
pub fn user_agent() -> String {
    format!("ninja-admin-hub/{VERSION}")
}

fn refused_path() -> SourceError {
    SourceError::Refused("bad request path".into())
}

/// A path must begin with exactly one `/` and hold printable ASCII only.
pub fn check_path(path: &str) -> Result<(), SourceError> {
    let mut chars = path.chars();
    let first = chars.next();
    let second = chars.next();
    if first != Some('/') || second == Some('/') || !path.chars().all(|c| c.is_ascii_graphic()) {
        return Err(refused_path());
    }
    Ok(())
}

/// The URL of a path: the constant base and the path joined as plain text,
/// then checked to be `https` and to name exactly `api.github.com`.
pub fn url(path: &str) -> Result<Uri, SourceError> {
    check_path(path)?;
    let uri: Uri = format!("{BASE}{path}")
        .parse()
        .map_err(|_| refused_path())?;
    let host_ok = uri.scheme_str() == Some("https")
        && uri.host() == Some(HOST)
        && uri.port().is_none()
        && uri.authority().is_some_and(|a| a.as_str() == HOST);
    if host_ok {
        Ok(uri)
    } else {
        Err(refused_path())
    }
}

fn fixed(why: &str) -> SourceError {
    SourceError::Refused(why.into())
}

fn bearer(secret: &str) -> Result<HeaderValue, SourceError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {secret}"))
        .map_err(|_| fixed("cannot build the request"))?;
    value.set_sensitive(true);
    Ok(value)
}

fn common_headers(
    builder: axum::http::request::Builder,
    secret: &str,
) -> Result<axum::http::request::Builder, SourceError> {
    let agent =
        HeaderValue::from_str(&user_agent()).map_err(|_| fixed("cannot build the request"))?;
    Ok(builder
        .header(AUTHORIZATION, bearer(secret)?)
        .header(ACCEPT, "application/vnd.github+json")
        .header(HeaderName::from_static("x-github-api-version"), API_VERSION)
        .header(USER_AGENT, agent))
}

/// The GET of `path`, signed with the installation token and conditional on
/// `etag` when there is one.
pub fn get_request(
    path: &str,
    token: &str,
    etag: Option<&str>,
) -> Result<Request<Vec<u8>>, SourceError> {
    let mut builder = common_headers(
        Request::builder().method(Method::GET).uri(url(path)?),
        token,
    )?;
    if let Some(etag) = etag {
        let value = HeaderValue::from_str(etag).map_err(|_| fixed("cannot build the request"))?;
        builder = builder.header(IF_NONE_MATCH, value);
    }
    builder
        .body(Vec::new())
        .map_err(|_| fixed("cannot build the request"))
}

/// The POST that exchanges a signed JSON Web Token for an installation token.
pub fn token_request(installation_id: u64, jwt: &str) -> Result<Request<Vec<u8>>, SourceError> {
    let path = format!("/app/installations/{installation_id}/access_tokens");
    common_headers(
        Request::builder().method(Method::POST).uri(url(&path)?),
        jwt,
    )?
    .header(CONTENT_TYPE, "application/json")
    .body(github_app::token_request_body().into_bytes())
    .map_err(|_| fixed("cannot build the request"))
}

/// The POST that asks for the token of one dispatch: one repository and
/// `actions: write`.
pub fn dispatch_token_request(
    installation_id: u64,
    jwt: &str,
    repo_name: &str,
) -> Result<Request<Vec<u8>>, SourceError> {
    let path = format!("/app/installations/{installation_id}/access_tokens");
    common_headers(
        Request::builder().method(Method::POST).uri(url(&path)?),
        jwt,
    )?
    .header(CONTENT_TYPE, "application/json")
    .body(github_app::dispatch_token_request_body(repo_name).into_bytes())
    .map_err(|_| fixed("cannot build the request"))
}

/// A write with a per-action token: POST or PATCH only, never anything else.
pub fn write_request(
    method: Method,
    path: &str,
    token: &str,
    body: String,
) -> Result<Request<Vec<u8>>, SourceError> {
    if method != Method::POST && method != Method::PATCH {
        return Err(fixed("method not allowed"));
    }
    common_headers(Request::builder().method(method).uri(url(path)?), token)?
        .header(CONTENT_TYPE, "application/json")
        .body(body.into_bytes())
        .map_err(|_| fixed("cannot build the request"))
}

/// The POST of one dispatch, signed with the dispatch token.
pub fn dispatch_post_request(
    path: &str,
    token: &str,
    body: String,
) -> Result<Request<Vec<u8>>, SourceError> {
    write_request(Method::POST, path, token, body)
}

/// The POST that asks for the token of one release step: one repository and
/// `contents: write`.
pub fn contents_token_request(
    installation_id: u64,
    jwt: &str,
    repo_name: &str,
) -> Result<Request<Vec<u8>>, SourceError> {
    let path = format!("/app/installations/{installation_id}/access_tokens");
    common_headers(
        Request::builder().method(Method::POST).uri(url(&path)?),
        jwt,
    )?
    .header(CONTENT_TYPE, "application/json")
    .body(github_app::contents_token_request_body(repo_name).into_bytes())
    .map_err(|_| fixed("cannot build the request"))
}

/// The one allow-list for a request that carries a contents token: POST
/// `/repos/{repo}/git/tags`, POST `/repos/{repo}/git/refs` and PATCH
/// `/repos/{repo}/releases/{digits}`, for the repository the token was asked
/// for, with no query. Anything else is refused and sent nowhere.
pub fn contents_route_allowed(method: &Method, path: &str, repo: &str) -> bool {
    if super::github_rest::check_repo(repo).is_err() {
        return false;
    }
    let prefix = format!("/repos/{repo}/");
    let Some(rest) = path.strip_prefix(&prefix) else {
        return false;
    };
    if *method == Method::POST {
        rest == "git/tags" || rest == "git/refs"
    } else if *method == Method::PATCH {
        rest.strip_prefix("releases/").is_some_and(|id| {
            !id.is_empty() && id.len() <= 18 && id.bytes().all(|b| b.is_ascii_digit())
        })
    } else {
        false
    }
}

/// The POST that asks for the token of one bump: one repository,
/// `contents: write` and `pull_requests: write`.
pub fn bump_token_request(
    installation_id: u64,
    jwt: &str,
    repo_name: &str,
) -> Result<Request<Vec<u8>>, SourceError> {
    let path = format!("/app/installations/{installation_id}/access_tokens");
    common_headers(
        Request::builder().method(Method::POST).uri(url(&path)?),
        jwt,
    )?
    .header(CONTENT_TYPE, "application/json")
    .body(github_app::bump_token_request_body(repo_name).into_bytes())
    .map_err(|_| fixed("cannot build the request"))
}

/// The GET of the compare read-back, signed with the bump token.
pub fn bump_get_request(path: &str, token: &str) -> Result<Request<Vec<u8>>, SourceError> {
    common_headers(
        Request::builder().method(Method::GET).uri(url(path)?),
        token,
    )?
    .body(Vec::new())
    .map_err(|_| fixed("cannot build the request"))
}

/// The allow-list for a request that carries a bump token, apart from
/// [`contents_route_allowed`]: for the one repository and with no query, POST
/// `git/blobs`, `git/trees`, `git/commits`, `git/refs` and `pulls`, and GET
/// `compare/{full id}...{full id}` (both of one length). No PUT, PATCH or
/// DELETE. Anything else is refused and sent nowhere.
pub fn bump_route_allowed(method: &Method, path: &str, repo: &str) -> bool {
    if super::github_rest::check_repo(repo).is_err() {
        return false;
    }
    let prefix = format!("/repos/{repo}/");
    let Some(rest) = path.strip_prefix(&prefix) else {
        return false;
    };
    if *method == Method::POST {
        matches!(
            rest,
            "git/blobs" | "git/trees" | "git/commits" | "git/refs" | "pulls"
        )
    } else if *method == Method::GET {
        rest.strip_prefix("compare/")
            .and_then(|r| r.split_once("..."))
            .is_some_and(|(a, b)| {
                super::github::is_full_commit_id(a)
                    && super::github::is_full_commit_id(b)
                    && a.len() == b.len()
            })
    } else {
        false
    }
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_string)
}

/// Maps an answer to [`HttpAnswer`], keeping the headers the client reads.
pub fn to_http_answer(status: u16, headers: &HeaderMap, body: Vec<u8>) -> HttpAnswer {
    HttpAnswer {
        status,
        link: header_text(headers, "link"),
        retry_after: header_text(headers, "retry-after"),
        ratelimit_remaining: header_text(headers, "x-ratelimit-remaining"),
        ratelimit_reset: header_text(headers, "x-ratelimit-reset"),
        body,
    }
}

/// What the wire gives back: status, headers and the capped body.
pub struct RawAnswer {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

// Not derived: a body can hold a token.
impl fmt::Debug for RawAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RawAnswer({}, {} bytes)", self.status, self.body.len())
    }
}

/// Sends one request. The only place a socket is opened is [`HyperWire`].
pub trait Wire {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send;
}

// ---- the ETag store ----

struct Remembered {
    etag: String,
    link: Option<String>,
    body: Vec<u8>,
    last_asked: u64,
    order: u64,
}

/// The `ETag` and body of each path, with a time to live and two caps.
pub struct EtagStore {
    entries: HashMap<String, Remembered>,
    counter: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for EtagStore {
    fn default() -> Self {
        Self::with_caps(ETAG_MAX_ENTRIES, ETAG_MAX_BYTES)
    }
}

// Not derived: bodies are not printed.
impl fmt::Debug for EtagStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EtagStore({} entries)", self.entries.len())
    }
}

impl EtagStore {
    pub fn with_caps(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            counter: 0,
            max_entries,
            max_bytes,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, path: &str) -> bool {
        self.entries.contains_key(path)
    }

    fn tick(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    /// Drops entries not asked for within the time to live.
    fn expire(&mut self, now: u64) {
        self.entries
            .retain(|_, e| now.saturating_sub(e.last_asked) < ETAG_TTL_SECS);
    }

    /// The `ETag` to send for `path`. Asking marks the path as still wanted
    /// and drops what has not been asked for in 75 minutes.
    pub fn etag_for(&mut self, path: &str, now: u64) -> Option<String> {
        self.expire(now);
        let order = self.tick();
        let entry = self.entries.get_mut(path)?;
        entry.last_asked = now;
        entry.order = order;
        Some(entry.etag.clone())
    }

    /// The remembered link and body of `path`, for a 304.
    pub fn replay(&self, path: &str) -> Option<(Option<String>, Vec<u8>)> {
        let e = self.entries.get(path)?;
        Some((e.link.clone(), e.body.clone()))
    }

    pub fn forget(&mut self, path: &str) {
        self.entries.remove(path);
    }

    /// Remembers a 200 that has an `ETag`, then enforces the caps by dropping
    /// the entries asked for longest ago.
    pub fn remember(
        &mut self,
        path: &str,
        etag: String,
        link: Option<String>,
        body: Vec<u8>,
        now: u64,
    ) {
        let order = self.tick();
        self.entries.insert(
            path.to_string(),
            Remembered {
                etag,
                link,
                body,
                last_asked: now,
                order,
            },
        );
        loop {
            let bytes: usize = self.entries.values().map(|e| e.body.len()).sum();
            if self.entries.len() <= self.max_entries && bytes <= self.max_bytes {
                break;
            }
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| (e.last_asked, e.order))
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
    }
}

// ---- the transport ----

#[derive(Default)]
struct SignIn {
    cache: TokenCache,
    /// When the last sign-in failed, and the error to repeat for 60 seconds.
    failed: Option<(u64, SourceError)>,
}

type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// HTTPS to GitHub, signed in as an App. See the module doc.
pub struct HttpsTransport<W: Wire = HyperWire> {
    app: GitHubApp,
    wire: W,
    clock: Clock,
    sign_in: AsyncMutex<SignIn>,
    // Never held across an `.await`.
    etags: std::sync::Mutex<EtagStore>,
}

// Not derived: the App holds the key.
impl<W: Wire> fmt::Debug for HttpsTransport<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HttpsTransport(<GitHub>)")
    }
}

impl HttpsTransport<HyperWire> {
    /// A transport on the real network. It opens no connection until the first
    /// request and needs no running runtime to be built.
    pub fn new(app: GitHubApp) -> Self {
        Self::with_wire(app, HyperWire::new(), Arc::new(system_secs))
    }
}

impl<W: Wire> HttpsTransport<W> {
    /// A transport over `wire`, with a clock in seconds since the epoch.
    pub fn with_wire(app: GitHubApp, wire: W, clock: Clock) -> Self {
        Self {
            app,
            wire,
            clock,
            sign_in: AsyncMutex::new(SignIn::default()),
            etags: std::sync::Mutex::new(EtagStore::default()),
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn etags(&self) -> std::sync::MutexGuard<'_, EtagStore> {
        self.etags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Exchanges a signed JSON Web Token for an installation token.
    async fn mint(&self, now: u64) -> Result<github_app::InstallationToken, SourceError> {
        let jwt = github_app::jwt(&self.app, now)?;
        let request = token_request(self.app.installation_id, &jwt)?;
        let raw = self.wire.send(request).await?;
        if raw.status == 201 {
            return github_app::parse_token_answer(&raw.body);
        }
        let answer = to_http_answer(raw.status, &raw.headers, Vec::new());
        if let Some(limited) = rate_limit(
            raw.status,
            answer.retry_after.as_deref(),
            answer.ratelimit_remaining.as_deref(),
            answer.ratelimit_reset.as_deref(),
            now,
        ) {
            return Err(limited);
        }
        let why = format!("GitHub App sign-in: HTTP {}", raw.status);
        if (500..600).contains(&raw.status) || !(100..500).contains(&raw.status) {
            Err(SourceError::Unavailable(why))
        } else {
            Err(SourceError::Refused(why))
        }
    }

    /// The installation token: the held one, or a new one. `renew` drops the
    /// held one first. After a failed sign-in, the same error is given for 60
    /// seconds without a request.
    async fn token(&self, renew: bool) -> Result<String, SourceError> {
        let mut state = self.sign_in.lock().await;
        let now = self.now();
        if renew {
            state.cache.clear();
        }
        if let Some(token) = state.cache.current(now) {
            return Ok(token.to_string());
        }
        if let Some((at, error)) = &state.failed
            && now >= *at
            && now < at.saturating_add(SIGN_IN_COOLDOWN_SECS)
        {
            return Err(error.clone());
        }
        match self.mint(now).await {
            Ok(token) => {
                tracing::debug!("minted a GitHub installation token");
                let text = token.expose().to_string();
                state.cache.store(token, now);
                state.failed = None;
                Ok(text)
            }
            Err(error) => {
                tracing::warn!("GitHub App sign-in failed");
                if !matches!(error, SourceError::RateLimited { .. }) {
                    state.failed = Some((now, error.clone()));
                }
                Err(error)
            }
        }
    }

    /// Turns an answer to a GET into the answer the client sees, using and
    /// updating the `ETag` store.
    fn finish(&self, path: &str, raw: RawAnswer) -> Result<HttpAnswer, SourceError> {
        let now = self.now();
        match raw.status {
            200 => {
                let etag = header_text(&raw.headers, ETAG.as_str());
                let answer = to_http_answer(200, &raw.headers, raw.body);
                let mut store = self.etags();
                match etag {
                    Some(etag) => {
                        store.remember(path, etag, answer.link.clone(), answer.body.clone(), now);
                    }
                    None => store.forget(path),
                }
                Ok(answer)
            }
            304 => {
                let (link, body) = self
                    .etags()
                    .replay(path)
                    .ok_or_else(|| SourceError::Malformed("unexpected 304".into()))?;
                let mut answer = to_http_answer(200, &raw.headers, body);
                answer.link = link;
                Ok(answer)
            }
            status => Ok(to_http_answer(status, &raw.headers, raw.body)),
        }
    }
}

impl<W: Wire + Sync> HttpsTransport<W> {
    /// Starts one workflow with a token made for this dispatch alone: narrowed
    /// to the one repository and `actions: write`, refused when GitHub grants
    /// more, used for the one POST and dropped. It never touches the sign-in
    /// state, the token cache, the cooldown or the `ETag` store, and a 401 is
    /// not retried. Nothing is sent twice.
    pub async fn dispatch(
        &self,
        req: &DispatchRequest<'_>,
    ) -> Result<DispatchedRun, DispatchError> {
        let path = dispatch_path(req.repo, req.workflow).map_err(|_| DispatchError::BadName)?;
        let body = dispatch_body(req).map_err(|_| DispatchError::BadName)?;
        let repo_name = req
            .repo
            .split_once('/')
            .map(|(_, n)| n)
            .ok_or(DispatchError::BadName)?;
        let unavailable = DispatchError::TokenUnavailable(None);
        let jwt = github_app::jwt(&self.app, self.now()).map_err(|_| unavailable)?;
        let request = dispatch_token_request(self.app.installation_id, &jwt, repo_name)
            .map_err(|_| unavailable)?;
        let raw = with_timeout(DISPATCH_STEP_TIMEOUT, self.wire.send(request))
            .await
            .map_err(|_| unavailable)?;
        match raw.status {
            201 => {}
            403 | 404 | 422 => return Err(DispatchError::AppCannotDispatch(raw.status)),
            other => return Err(DispatchError::TokenUnavailable(Some(other))),
        }
        let token =
            github_app::parse_dispatch_token_answer(&raw.body, req.repo).map_err(|e| match e {
                github_app::DispatchTokenError::TooWide => DispatchError::TokenTooWide,
                github_app::DispatchTokenError::Malformed => unavailable,
            })?;
        let request =
            dispatch_post_request(&path, token.expose(), body).map_err(|_| unavailable)?;
        // The token is in the request now and goes with it.
        drop(token);
        let sent = with_timeout(DISPATCH_STEP_TIMEOUT, self.wire.send(request)).await;
        match sent {
            Ok(raw) => parse_dispatch_answer(raw.status, &raw.body),
            Err(_) => Err(DispatchError::Unknown(None)),
        }
    }
}

impl<W: Wire + Sync> HttpsTransport<W> {
    /// A token for one release step: `contents: write` on the one repository,
    /// checked field by field. It never touches the sign-in state, the cache,
    /// the cooldown or the `ETag` store, and a 401 is not retried.
    async fn contents_token(&self, repo: &str) -> Result<github_app::ContentsToken, WriteError> {
        let repo_name = repo
            .split_once('/')
            .map(|(_, n)| n)
            .ok_or(WriteError::BadName)?;
        let unavailable = WriteError::TokenUnavailable(None);
        let jwt = github_app::jwt(&self.app, self.now()).map_err(|_| unavailable.clone())?;
        let request = contents_token_request(self.app.installation_id, &jwt, repo_name)
            .map_err(|_| unavailable.clone())?;
        let raw = with_timeout(DISPATCH_STEP_TIMEOUT, self.wire.send(request))
            .await
            .map_err(|_| unavailable.clone())?;
        match raw.status {
            201 => {}
            403 | 404 | 422 => return Err(WriteError::AppCannotTag(raw.status)),
            other => return Err(WriteError::TokenUnavailable(Some(other))),
        }
        github_app::parse_contents_token_answer(&raw.body, repo).map_err(|e| match e {
            github_app::DispatchTokenError::TooWide => WriteError::TokenTooWide,
            github_app::DispatchTokenError::Malformed => unavailable,
        })
    }

    /// One request with a contents token, after the allow-list.
    async fn send_contents(
        &self,
        token: &github_app::ContentsToken,
        repo: &str,
        method: Method,
        path: &str,
        body: String,
    ) -> Result<RawAnswer, SourceError> {
        if !contents_route_allowed(&method, path, repo) {
            return Err(fixed("route not allowed"));
        }
        let request = write_request(method, path, token.expose(), body)?;
        with_timeout(DISPATCH_STEP_TIMEOUT, self.wire.send(request)).await
    }

    /// Creates the signed tag: the tag object, a check that GitHub verified
    /// it, then the ref `refs/tags/<tag>` (never forced). One token for both,
    /// dropped at the end. Nothing is sent twice.
    pub async fn create_signed_tag(
        &self,
        repo: &str,
        signed: &SignedTag,
    ) -> Result<TagMade, WriteError> {
        github_rest::check_repo(repo).map_err(|_| WriteError::BadName)?;
        github_rest::check_ref(signed.tag()).map_err(|_| WriteError::BadName)?;
        let token = self.contents_token(repo).await?;
        let path = format!("/repos/{repo}/git/tags");
        let raw = self
            .send_contents(&token, repo, Method::POST, &path, tag_body(signed))
            .await
            .map_err(|_| WriteError::Unavailable(None))?;
        match raw.status {
            201 => {}
            400..=499 => return Err(WriteError::Refused(raw.status)),
            other => return Err(WriteError::Unavailable(Some(other))),
        }
        let tag_object = judge_tag_answer(&raw.body, signed).map_err(WriteError::NotVerified)?;
        let path = format!("/repos/{repo}/git/refs");
        let sent = self
            .send_contents(
                &token,
                repo,
                Method::POST,
                &path,
                ref_body(signed.tag(), &tag_object),
            )
            .await;
        drop(token);
        let unconfirmed = |status| WriteError::Unconfirmed {
            tag_object: tag_object.clone(),
            status,
        };
        match sent {
            Err(_) => Err(unconfirmed(None)),
            Ok(raw) => match raw.status {
                201 if ref_answer_matches(&raw.body, signed.tag(), &tag_object) => {
                    Ok(TagMade { tag_object })
                }
                201 => Err(unconfirmed(Some(201))),
                422 if ref_exists_answer(&raw.body) => Err(WriteError::RefExists),
                400..=499 if ruleset_answer(&raw.body) => Err(WriteError::RefRuleset(raw.status)),
                400..=499 => Err(WriteError::RefRefused(raw.status)),
                other => Err(unconfirmed(Some(other))),
            },
        }
    }

    /// Sets the body of one GitHub release with one PATCH, with its own
    /// contents token.
    pub async fn patch_release_body(
        &self,
        repo: &str,
        release_id: u64,
        text: &str,
    ) -> Result<(), WriteError> {
        github_rest::check_repo(repo).map_err(|_| WriteError::BadName)?;
        let token = self.contents_token(repo).await?;
        let path = format!("/repos/{repo}/releases/{release_id}");
        let sent = self
            .send_contents(&token, repo, Method::PATCH, &path, notes_body(text))
            .await;
        drop(token);
        match sent {
            Err(_) => Err(WriteError::Unavailable(None)),
            Ok(raw) if (200..300).contains(&raw.status) => Ok(()),
            Ok(raw) if (400..500).contains(&raw.status) => Err(WriteError::Refused(raw.status)),
            Ok(raw) => Err(WriteError::Unavailable(Some(raw.status))),
        }
    }
}

impl<W: Wire + Sync> HttpsTransport<W> {
    /// One request with a bump token, after the allow-list. A request the list
    /// refuses is never built.
    async fn send_bump(
        &self,
        token: &github_app::BumpToken,
        repo: &str,
        method: Method,
        path: &str,
        body: String,
    ) -> Result<RawAnswer, SourceError> {
        if !bump_route_allowed(&method, path, repo) {
            return Err(fixed("route not allowed"));
        }
        let request = if method == Method::GET {
            bump_get_request(path, token.expose())?
        } else {
            write_request(method, path, token.expose(), body)?
        };
        with_timeout(DISPATCH_STEP_TIMEOUT, self.wire.send(request)).await
    }

    /// Opens the bump pull request with one token made for the whole job:
    /// `contents: write` and `pull_requests: write` on the one repository,
    /// refused when GitHub grants more. The token is never stored or logged,
    /// never touches the sign-in state, the cache, the cooldown or the `ETag`
    /// store, and a 401 is not retried. Nothing is sent twice. Nothing is
    /// deleted, updated or merged.
    pub async fn open_bump(&self, w: &BumpWrite<'_>) -> Result<BumpOpened, BumpError> {
        use super::github_rest::{
            blob_body, branch_answer_matches, branch_ref_body, bump_branch_name, bump_commit_body,
            judge_bump_commit_answer, judge_bump_compare, judge_object_answer, judge_pull_answer,
            pull_body, tree_body,
        };
        let fail = |step, status, kind| BumpError {
            step,
            status,
            kind,
            bump_commit: None,
            branch_left: false,
        };
        let repo = w.repo;
        github_rest::check_repo(repo)
            .map_err(|_| fail(BumpStep::Token, None, BumpFailure::BadName))?;
        github_rest::check_ref(w.default_branch)
            .map_err(|_| fail(BumpStep::Token, None, BumpFailure::BadName))?;
        let branch = bump_branch_name(&w.version);
        let repo_name = repo
            .split_once('/')
            .map(|(_, n)| n)
            .ok_or_else(|| fail(BumpStep::Token, None, BumpFailure::BadName))?;
        let down = |s| fail(BumpStep::Token, s, BumpFailure::Unavailable);
        let jwt = github_app::jwt(&self.app, self.now()).map_err(|_| down(None))?;
        let request = bump_token_request(self.app.installation_id, &jwt, repo_name)
            .map_err(|_| down(None))?;
        let raw = with_timeout(DISPATCH_STEP_TIMEOUT, self.wire.send(request))
            .await
            .map_err(|_| down(None))?;
        match raw.status {
            201 => {}
            403 | 404 | 422 => {
                return Err(fail(
                    BumpStep::Token,
                    Some(raw.status),
                    BumpFailure::AppCannotBump,
                ));
            }
            other => return Err(down(Some(other))),
        }
        let token = github_app::parse_bump_token_answer(&raw.body, repo).map_err(|e| match e {
            github_app::DispatchTokenError::TooWide => {
                fail(BumpStep::TokenScope, None, BumpFailure::TokenTooWide)
            }
            github_app::DispatchTokenError::Malformed => down(None),
        })?;
        let len = w.parent.len();

        // A write before the branch: a 4xx is refused, anything else unsure
        // but nothing is visible.
        let early = |step, raw: Result<RawAnswer, SourceError>| -> Result<RawAnswer, BumpError> {
            match raw {
                Err(_) => Err(fail(step, None, BumpFailure::Unavailable)),
                Ok(r) if r.status == 201 => Ok(r),
                Ok(r) if (400..500).contains(&r.status) => {
                    Err(fail(step, Some(r.status), BumpFailure::Refused))
                }
                Ok(r) => Err(fail(step, Some(r.status), BumpFailure::Unavailable)),
            }
        };

        // a) the blobs
        let mut blobs: Vec<(&str, String)> = Vec::new();
        for f in w.files {
            let path = format!("/repos/{repo}/git/blobs");
            let sent = self
                .send_bump(
                    &token,
                    repo,
                    Method::POST,
                    &path,
                    blob_body(&f.edited.bytes),
                )
                .await;
            let r = early(BumpStep::Blob, sent)?;
            let sha = judge_object_answer(&r.body, len)
                .ok_or_else(|| fail(BumpStep::Blob, Some(r.status), BumpFailure::Unavailable))?;
            blobs.push((f.path.as_str(), sha));
        }
        // b) the tree, on the head's tree
        let entries: Vec<(&str, &str)> = blobs.iter().map(|(p, s)| (*p, s.as_str())).collect();
        let path = format!("/repos/{repo}/git/trees");
        let sent = self
            .send_bump(
                &token,
                repo,
                Method::POST,
                &path,
                tree_body(w.base_tree, &entries),
            )
            .await;
        let r = early(BumpStep::Tree, sent)?;
        let tree = judge_object_answer(&r.body, len)
            .ok_or_else(|| fail(BumpStep::Tree, Some(r.status), BumpFailure::Unavailable))?;
        // c) the commit, which GitHub must have signed
        let path = format!("/repos/{repo}/git/commits");
        let sent = self
            .send_bump(
                &token,
                repo,
                Method::POST,
                &path,
                bump_commit_body(&w.version, &tree, w.parent),
            )
            .await;
        let r = early(BumpStep::Commit, sent)?;
        let commit = judge_bump_commit_answer(&r.body, &tree, w.parent)
            .ok_or_else(|| fail(BumpStep::Commit, Some(r.status), BumpFailure::NotVerified))?;
        // From here a branch may exist.
        let left = |step, status, kind, branch_left| BumpError {
            step,
            status,
            kind,
            bump_commit: Some(commit.clone()),
            branch_left,
        };
        // d) the branch, never forced
        let path = format!("/repos/{repo}/git/refs");
        let sent = self
            .send_bump(
                &token,
                repo,
                Method::POST,
                &path,
                branch_ref_body(&branch, &commit),
            )
            .await;
        match sent {
            Err(_) => {
                return Err(left(
                    BumpStep::Branch,
                    None,
                    BumpFailure::BranchUnknown,
                    true,
                ));
            }
            Ok(r) => match r.status {
                201 if branch_answer_matches(&r.body, &branch, &commit) => {}
                201 => {
                    return Err(left(
                        BumpStep::Branch,
                        Some(201),
                        BumpFailure::BranchUnknown,
                        true,
                    ));
                }
                422 if ref_exists_answer(&r.body) => {
                    return Err(left(
                        BumpStep::Branch,
                        Some(422),
                        BumpFailure::BranchExists,
                        false,
                    ));
                }
                400..=499 => {
                    return Err(left(
                        BumpStep::Branch,
                        Some(r.status),
                        BumpFailure::BranchRefused {
                            ruleset: ruleset_answer(&r.body),
                        },
                        false,
                    ));
                }
                other => {
                    return Err(left(
                        BumpStep::Branch,
                        Some(other),
                        BumpFailure::BranchUnknown,
                        true,
                    ));
                }
            },
        }
        // e) the read-back
        let path = format!("/repos/{repo}/compare/{}...{commit}", w.parent);
        let sent = self
            .send_bump(&token, repo, Method::GET, &path, String::new())
            .await;
        let unread = |status| left(BumpStep::Compare, status, BumpFailure::Unknown, true);
        let r = match sent {
            Ok(r) if r.status == 200 => r,
            Ok(r) => return Err(unread(Some(r.status))),
            Err(_) => return Err(unread(None)),
        };
        if serde_json::from_slice::<serde_json::Value>(&r.body).is_err() {
            return Err(unread(Some(200)));
        }
        let expected: Vec<(&str, usize)> = w
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.edited.lines_changed))
            .collect();
        if !judge_bump_compare(&r.body, &expected) {
            return Err(left(
                BumpStep::Compare,
                Some(200),
                BumpFailure::Mismatch,
                true,
            ));
        }
        // f) the pull request
        let paths: Vec<&str> = w.files.iter().map(|f| f.path.as_str()).collect();
        let path = format!("/repos/{repo}/pulls");
        let sent = self
            .send_bump(
                &token,
                repo,
                Method::POST,
                &path,
                pull_body(&w.version, &branch, w.default_branch, &paths),
            )
            .await;
        drop(token);
        match sent {
            Err(_) => Err(left(BumpStep::Pull, None, BumpFailure::Unknown, true)),
            Ok(r) => match r.status {
                201 => match judge_pull_answer(&r.body, &commit, w.default_branch) {
                    Some(n) => Ok(BumpOpened {
                        bump_commit: commit,
                        pr_number: n,
                    }),
                    None => Err(left(BumpStep::Pull, Some(201), BumpFailure::Unknown, true)),
                },
                400..=499 => Err(left(
                    BumpStep::Pull,
                    Some(r.status),
                    BumpFailure::PrRefused,
                    true,
                )),
                other => Err(left(
                    BumpStep::Pull,
                    Some(other),
                    BumpFailure::Unknown,
                    true,
                )),
            },
        }
    }
}

impl<W: Wire + Sync> Transport for HttpsTransport<W> {
    async fn get(&self, path: &str) -> Result<HttpAnswer, SourceError> {
        // Both guards come before any sign-in or request.
        url(path)?;
        let mut token = self.token(false).await?;
        let mut renewed = false;
        loop {
            let etag = self.etags().etag_for(path, self.now());
            let request = get_request(path, &token, etag.as_deref())?;
            let raw = self.wire.send(request).await?;
            if raw.status == 401 && !renewed {
                renewed = true;
                token = self.token(true).await?;
                continue;
            }
            return self.finish(path, raw);
        }
    }
}

// ---- the network ----

/// Who is at the other end, for the fixed error text.
#[derive(Debug, Clone, Copy)]
pub struct Peer {
    name: &'static str,
    possessive: &'static str,
}

/// GitHub.
pub const GITHUB: Peer = Peer {
    name: "GitHub",
    possessive: "GitHub's",
};

/// A service that serves the admin contract.
pub const SERVICE: Peer = Peer {
    name: "the service",
    possessive: "the service's",
};

/// Cloudflare.
pub const CLOUDFLARE: Peer = Peer {
    name: "Cloudflare",
    possessive: "Cloudflare's",
};

/// Discord.
pub const DISCORD: Peer = Peer {
    name: "Discord",
    possessive: "Discord's",
};

/// The error for a failure to connect, to verify TLS or to send.
fn cannot_reach(peer: Peer) -> SourceError {
    SourceError::Unavailable(format!("cannot reach {}", peer.name))
}

/// Reads a body of at most `cap` bytes. A longer one, or one that fails, is
/// `Unavailable` with fixed text.
pub async fn read_capped<B>(body: B, cap: usize) -> Result<Vec<u8>, SourceError>
where
    B: axum::body::HttpBody,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    read_capped_from(GITHUB, body, cap).await
}

/// [`read_capped`], with the error text naming `peer`.
pub async fn read_capped_from<B>(peer: Peer, body: B, cap: usize) -> Result<Vec<u8>, SourceError>
where
    B: axum::body::HttpBody,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match Limited::new(body, cap).collect().await {
        Ok(collected) => Ok(collected.to_bytes().to_vec()),
        Err(error) if error.downcast_ref::<LengthLimitError>().is_some() => Err(
            SourceError::Unavailable(format!("{} answer is too large", peer.possessive)),
        ),
        Err(_) => Err(SourceError::Unavailable(format!(
            "cannot read {} answer",
            peer.possessive
        ))),
    }
}

/// Runs `work` for at most `limit`.
pub async fn with_timeout<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, SourceError>>,
) -> Result<T, SourceError> {
    with_timeout_from(GITHUB, limit, work).await
}

/// [`with_timeout`], with the error text naming `peer`.
pub async fn with_timeout_from<T>(
    peer: Peer,
    limit: Duration,
    work: impl Future<Output = Result<T, SourceError>>,
) -> Result<T, SourceError> {
    tokio::time::timeout(limit, work).await.unwrap_or_else(|_| {
        Err(SourceError::Unavailable(format!(
            "{} did not answer in time",
            peer.name
        )))
    })
}

type Connector = HttpsConnector<HttpConnector>;

/// The real connection: rustls with the compiled-in roots, HTTPS only, HTTP/1,
/// and no redirect (the legacy client follows none).
pub struct HyperWire {
    client: Client<Connector, Full<Bytes>>,
}

impl Default for HyperWire {
    fn default() -> Self {
        Self::new()
    }
}

impl HyperWire {
    pub fn new() -> Self {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(CONNECT_TIMEOUT));
        let https = HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_only()
            .enable_http1()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(https);
        Self { client }
    }
}

impl Wire for HyperWire {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        let (parts, body) = request.into_parts();
        let request = Request::from_parts(parts, Full::new(Bytes::from(body)));
        with_timeout(TOTAL_TIMEOUT, async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|_| cannot_reach(GITHUB))?;
            let (parts, body) = response.into_parts();
            let body = read_capped(body, MAX_BODY).await?;
            Ok(RawAnswer {
                status: parts.status.as_u16(),
                headers: parts.headers,
                body,
            })
        })
        .await
    }
}

/// The service wire's connect timeout.
pub const SERVICE_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// The service wire's total timeout, below the poll interval of 10 seconds.
pub const SERVICE_TOTAL_TIMEOUT: Duration = Duration::from_secs(8);
/// The largest service answer read. A service's body is stored and sent to
/// every browser.
pub const SERVICE_MAX_BODY: usize = 128 * 1024;

/// The connection to the services: `http` or `https`, HTTP/1, its own pool,
/// no proxy and no redirect (the legacy client follows none). The caller gives
/// it a URL built from the configured admin URL only.
pub struct ServiceWire {
    client: Client<Connector, Full<Bytes>>,
}

impl Default for ServiceWire {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceWire {
    /// Opens no connection until the first request and needs no running
    /// runtime to be built.
    pub fn new() -> Self {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(SERVICE_CONNECT_TIMEOUT));
        let connector = HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(connector);
        Self { client }
    }
}

impl Wire for ServiceWire {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        let (parts, body) = request.into_parts();
        let request = Request::from_parts(parts, Full::new(Bytes::from(body)));
        with_timeout_from(SERVICE, SERVICE_TOTAL_TIMEOUT, async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|_| cannot_reach(SERVICE))?;
            let (parts, body) = response.into_parts();
            let body = read_capped_from(SERVICE, body, SERVICE_MAX_BODY).await?;
            Ok(RawAnswer {
                status: parts.status.as_u16(),
                headers: parts.headers,
                body,
            })
        })
        .await
    }
}

/// The one URL [`CloudflareWire`] sends to. Fixed in code: no config key and no
/// environment variable.
pub const CLOUDFLARE_GRAPHQL_URL: &str = "https://api.cloudflare.com/client/v4/graphql";
/// The Cloudflare wire's connect timeout.
pub const CLOUDFLARE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The Cloudflare wire's total timeout, for the connection, the request and
/// the body.
pub const CLOUDFLARE_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest Cloudflare answer read.
pub const CLOUDFLARE_MAX_BODY: usize = 2 * 1024 * 1024;

/// The connection to Cloudflare's GraphQL API: HTTPS only, HTTP/1, its own
/// pool, no proxy and no redirect (the legacy client follows none). It sends
/// a POST to [`CLOUDFLARE_GRAPHQL_URL`] and nothing else.
pub struct CloudflareWire {
    client: Client<Connector, Full<Bytes>>,
}

impl Default for CloudflareWire {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudflareWire {
    /// Opens no connection until the first request and needs no running
    /// runtime to be built.
    pub fn new() -> Self {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(CLOUDFLARE_CONNECT_TIMEOUT));
        let https = HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_only()
            .enable_http1()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(https);
        Self { client }
    }
}

/// Refuses, with fixed text that does not echo the URI, a request that is not
/// a POST to exactly [`CLOUDFLARE_GRAPHQL_URL`].
fn check_cloudflare_request(request: &Request<Vec<u8>>) -> Result<(), SourceError> {
    // The text of the parsed `Uri` is compared. The parser lower-cases the
    // scheme (`HTTPS://` becomes `https://`, the same destination), so the
    // scheme cannot be told apart here; the host and the path are kept as
    // written, so an upper-case one does not match and is refused.
    let uri = request.uri().to_string();
    if request.method() == Method::POST && uri == CLOUDFLARE_GRAPHQL_URL {
        Ok(())
    } else {
        Err(fixed("the Cloudflare wire sends only its GraphQL POST"))
    }
}

impl Wire for CloudflareWire {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        check_cloudflare_request(&request)?;
        let (parts, body) = request.into_parts();
        let request = Request::from_parts(parts, Full::new(Bytes::from(body)));
        with_timeout_from(CLOUDFLARE, CLOUDFLARE_TOTAL_TIMEOUT, async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|_| cannot_reach(CLOUDFLARE))?;
            let (parts, body) = response.into_parts();
            let body = read_capped_from(CLOUDFLARE, body, CLOUDFLARE_MAX_BODY).await?;
            Ok(RawAnswer {
                status: parts.status.as_u16(),
                headers: parts.headers,
                body,
            })
        })
        .await
    }
}

/// The Discord wire's connect timeout.
pub const DISCORD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The Discord wire's total timeout, for the connection, the request and the
/// body.
pub const DISCORD_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
/// The largest Discord answer read. It is read and dropped.
pub const DISCORD_MAX_BODY: usize = 64 * 1024;

const DISCORD_PREFIX: &str = "https://discord.com/api/webhooks/";
const DISCORD_QUERY: &str = "?wait=true";

/// The connection to Discord's webhook API: HTTPS only, HTTP/1, its own pool,
/// no proxy and no redirect (the legacy client follows none). It sends the
/// deploy line POST and nothing else.
///
/// The webhook's secret token is in the URL path. hyper-util 0.1.21's legacy
/// client logs no path for an absolute URI (its events print the scheme and
/// authority, a host, a port, a socket address and error text), and hyper and
/// rustls log nothing through `tracing` in this build. That holds only because
/// [`check_discord_request`] refuses any URI that is not absolute before the
/// client sees it. An upgrade of hyper-util needs that read again.
pub struct DiscordWire {
    client: Client<Connector, Full<Bytes>>,
}

impl Default for DiscordWire {
    fn default() -> Self {
        Self::new()
    }
}

// Not derived: nothing of the wire is printed.
impl fmt::Debug for DiscordWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DiscordWire(<Discord>)")
    }
}

impl DiscordWire {
    /// Opens no connection until the first request and needs no running
    /// runtime to be built.
    pub fn new() -> Self {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(DISCORD_CONNECT_TIMEOUT));
        let https = HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_only()
            .enable_http1()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(https);
        Self { client }
    }
}

/// Refuses, with fixed text that does not echo the URI, a request that is not
/// a POST to exactly `https://discord.com/api/webhooks/{id}/{token}?wait=true`,
/// with an id of 1 to 20 digits and a token of 32 to 128 characters of
/// `A-Za-z0-9_-`. The text is compared, not the parsed `Uri`.
pub fn check_discord_request(request: &Request<Vec<u8>>) -> Result<(), SourceError> {
    let uri = request.uri().to_string();
    let ok = request.method() == Method::POST
        && uri
            .strip_prefix(DISCORD_PREFIX)
            .and_then(|r| r.strip_suffix(DISCORD_QUERY))
            .and_then(|r| r.split_once('/'))
            .is_some_and(|(id, token)| {
                (1..=20).contains(&id.len())
                    && id.bytes().all(|b| b.is_ascii_digit())
                    && (32..=128).contains(&token.len())
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            });
    if ok {
        Ok(())
    } else {
        Err(fixed("the Discord wire sends only its webhook POST"))
    }
}

impl Wire for DiscordWire {
    async fn send(&self, request: Request<Vec<u8>>) -> Result<RawAnswer, SourceError> {
        check_discord_request(&request)?;
        let (parts, body) = request.into_parts();
        let request = Request::from_parts(parts, Full::new(Bytes::from(body)));
        with_timeout_from(DISCORD, DISCORD_TOTAL_TIMEOUT, async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|_| cannot_reach(DISCORD))?;
            let (parts, body) = response.into_parts();
            let body = read_capped_from(DISCORD, body, DISCORD_MAX_BODY).await?;
            Ok(RawAnswer {
                status: parts.status.as_u16(),
                headers: parts.headers,
                body,
            })
        })
        .await
    }
}
