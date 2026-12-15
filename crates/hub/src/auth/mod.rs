//! Passkey sign-in (P1-07, D6): server-side sessions, one guard over `/api`,
//! the `/auth` ceremony routes, and the step-up helper.
//!
//! Nothing here logs or returns a credential, a challenge, a cookie value, a
//! session id, a setup code or a header value. A refusal is an empty body with
//! a status, and the reason is an enum name in the log only. The contract
//! listener (`/admin/v1`) is not touched by any of this.

pub mod cbor;
pub mod limit;
pub mod random;
pub mod webauthn;

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, RETRY_AFTER, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use self::limit::Limiter;
use self::random::{Random, bytes as random_bytes};
use self::webauthn::{ct_eq, sha256};
use crate::base64;
use crate::config::AuthConfig;
use crate::db::Db;
use crate::stream::Clock;

pub const COOKIE_NAME: &str = "__Host-ninja-admin-session";
/// A session ends when it has not been used for this long.
pub const IDLE_MS: i64 = 30 * 24 * 3600 * 1000;
/// A session ends this long after it was made, however active it is.
pub const CAP_MS: i64 = 90 * 24 * 3600 * 1000;
/// How long after a sign-in a destructive act is allowed.
pub const STEP_UP_MS: i64 = 10 * 60 * 1000;
pub const CHALLENGE_MS: u64 = 5 * 60 * 1000;
pub const MAX_CHALLENGES: usize = 16;
pub const MAX_PASSKEYS: i64 = 8;
pub const MAX_SESSIONS: i64 = 32;
pub const MAX_BODY: usize = 32 * 1024;
/// `last_seen_at_ms` is written at most this often.
pub const TOUCH_MS: i64 = 60 * 1000;
pub const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
const USER_HANDLE_KEY: &str = "auth.user_handle";

/// A signed-in session, as the guard found it. It holds the digest of the id,
/// never the id.
#[derive(Clone)]
pub struct Session {
    hash: [u8; 32],
    created_ms: i64,
    step_up_ms: i64,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session(<redacted>)")
    }
}

impl Session {
    /// Whether the last fresh passkey check is recent enough, and not in the
    /// future (a clock that went back makes it not fresh).
    pub fn step_up_fresh(&self, now_ms: i64) -> bool {
        self.step_up_ms <= now_ms && now_ms - self.step_up_ms < STEP_UP_MS
    }

    pub fn created_ms(&self) -> i64 {
        self.created_ms
    }
}

/// The check later routes use before a destructive act: 403 when the last fresh
/// passkey check is 10 minutes old or more.
pub fn require_step_up(session: &Session, now_ms: u64) -> Result<(), StatusCode> {
    let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
    if session.step_up_fresh(now) {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

fn valid(created: i64, last_seen: i64, now: i64) -> bool {
    now < last_seen.saturating_add(IDLE_MS) && now < created.saturating_add(CAP_MS)
}

#[derive(Clone, Copy)]
enum Authority {
    FirstRun,
    Session([u8; 32]),
}

#[derive(Clone, Copy)]
enum Kind {
    Register(Authority),
    Login,
}

struct Pending {
    challenge: [u8; 32],
    kind: Kind,
    expires_ms: u64,
}

/// Why a handler stopped. `Fail` counts towards the lockout, `Deny` does not.
enum Stop {
    Deny(&'static str),
    Fail(&'static str),
    Unavailable,
    Limited(u64),
}

type Res = Result<Response, Stop>;

pub struct Auth {
    rp_id: String,
    origin: String,
    hosts: Vec<String>,
    db: Db,
    clock: Arc<dyn Clock>,
    random: Arc<dyn Random>,
    setup_digest: Option<[u8; 32]>,
    pending: Mutex<VecDeque<Pending>>,
    limiter: Mutex<Limiter>,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Auth(<redacted>)")
    }
}

fn empty(status: StatusCode) -> Response {
    status.into_response()
}

fn json_ok(value: serde_json::Value) -> Response {
    (StatusCode::OK, axum::Json(value)).into_response()
}

/// The guard's extension for a stream: it ends the stream when the session is
/// gone.
#[derive(Clone)]
pub struct SessionGuard {
    auth: Arc<Auth>,
    hash: [u8; 32],
    changed: watch::Receiver<u64>,
}

impl SessionGuard {
    /// Resolves when the session is revoked or has expired. A wake-up with the
    /// session still valid changes nothing.
    pub fn until_gone(self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let mut this = self;
            loop {
                if this.changed.changed().await.is_err() {
                    return;
                }
                let (auth, hash) = (this.auth.clone(), this.hash);
                match tokio::task::spawn_blocking(move || auth.alive(&hash)).await {
                    Ok(true) => {}
                    _ => return,
                }
            }
        })
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

/// The hash of the one session cookie in the request, if it is well formed.
fn cookie_hash(headers: &HeaderMap) -> Option<[u8; 32]> {
    let mut found = None;
    for value in headers.get_all(COOKIE) {
        let text = value.to_str().ok()?;
        for part in text.split(';') {
            let part = part.trim();
            if let Some(v) = part
                .strip_prefix(COOKIE_NAME)
                .and_then(|r| r.strip_prefix('='))
            {
                if found.is_some() {
                    return None;
                }
                found = Some(v);
            }
        }
    }
    let v = found?;
    if v.len() != 43 {
        return None;
    }
    let raw = base64::decode_url(v).ok()?;
    (raw.len() == 32).then(|| sha256(&raw))
}

fn set_cookie(id: &str, max_age_s: i64) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE_NAME}={id}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age_s}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

impl Auth {
    pub fn new(
        config: &AuthConfig,
        db: Db,
        clock: Arc<dyn Clock>,
        random: Arc<dyn Random>,
        setup_digest: Option<[u8; 32]>,
    ) -> Auth {
        Auth {
            rp_id: config.rp_id.clone(),
            origin: config.origin.clone(),
            hosts: config.accepted_hosts(),
            db,
            clock,
            random,
            setup_digest,
            pending: Mutex::new(VecDeque::new()),
            limiter: Mutex::new(Limiter::default()),
        }
    }

    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn now(&self) -> i64 {
        i64::try_from(self.now_ms()).unwrap_or(i64::MAX)
    }

    fn pending(&self) -> MutexGuard<'_, VecDeque<Pending>> {
        self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn limiter(&self) -> MutexGuard<'_, Limiter> {
        self.limiter.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Logs at start: the state of first run.
    pub fn log_state(&self) {
        match (self.db.passkey_count(), self.setup_digest.is_some()) {
            (Ok(0), true) => tracing::info!("sign-in: first run is open with the setup code"),
            (Ok(0), false) => tracing::warn!(
                "sign-in: no passkey and no setup code: nobody can register or sign in"
            ),
            (Ok(_), true) => tracing::warn!(
                "sign-in: a setup code is set but a passkey exists: remove the variable"
            ),
            (Ok(_), false) => {}
            (Err(_), _) => tracing::error!("sign-in: cannot read the passkeys"),
        }
    }

    // ---- sessions ----

    /// Whether the session is still there and inside both limits.
    fn alive(&self, hash: &[u8; 32]) -> bool {
        match self.db.session(hash) {
            Ok(Some(row)) => valid(row.created_at_ms, row.last_seen_at_ms, self.now()),
            _ => false,
        }
    }

    /// The session behind the request's cookie. A use moves `last_seen_at_ms`
    /// forward, written at most once a minute.
    fn lookup(&self, hash: [u8; 32]) -> Result<Option<Session>, String> {
        let now = self.now();
        let Some(row) = self.db.session(&hash)? else {
            return Ok(None);
        };
        if !valid(row.created_at_ms, row.last_seen_at_ms, now) {
            return Ok(None);
        }
        if now.saturating_sub(row.last_seen_at_ms) >= TOUCH_MS {
            self.db.touch_session(&hash, now)?;
        }
        Ok(Some(Session {
            hash,
            created_ms: row.created_at_ms,
            step_up_ms: row.step_up_at_ms,
        }))
    }

    async fn session_for(self: &Arc<Self>, headers: &HeaderMap) -> Result<Option<Session>, Stop> {
        let Some(hash) = cookie_hash(headers) else {
            return Ok(None);
        };
        let me = self.clone();
        match blocking(move || me.lookup(hash)).await {
            Some(Ok(s)) => Ok(s),
            _ => Err(Stop::Unavailable),
        }
    }

    /// Deletes expired sessions and wakes the open streams. Called every
    /// [`SWEEP_EVERY`].
    pub fn sweep(&self) -> usize {
        match self.db.sweep_sessions(self.now(), IDLE_MS, CAP_MS) {
            Ok(n) => {
                if n > 0 {
                    tracing::info!(count = n, "sessions expired");
                }
                n
            }
            Err(_) => {
                tracing::error!("cannot sweep the sessions");
                0
            }
        }
    }

    // ---- checks ----

    fn host_ok(&self, req: &Request) -> bool {
        if req.uri().authority().is_some() || req.uri().scheme().is_some() {
            return false;
        }
        let mut values = req.headers().get_all(HOST).iter();
        let (Some(host), None) = (values.next(), values.next()) else {
            return false;
        };
        host.to_str()
            .is_ok_and(|h| self.hosts.iter().any(|a| a.eq_ignore_ascii_case(h)))
    }

    fn csrf_ok(&self, method: &Method, headers: &HeaderMap) -> bool {
        let safe = method == Method::GET || method == Method::HEAD;
        for v in headers.get_all("sec-fetch-site") {
            match v.to_str() {
                Ok("same-origin") => {}
                Ok("none") if safe => {}
                _ => return false,
            }
        }
        if safe {
            return true;
        }
        let mut origins = headers.get_all(ORIGIN).iter();
        let (Some(origin), None) = (origins.next(), origins.next()) else {
            return false;
        };
        if origin.as_bytes() != self.origin.as_bytes() {
            return false;
        }
        let mut types = headers.get_all(CONTENT_TYPE).iter();
        let (Some(ct), None) = (types.next(), types.next()) else {
            return false;
        };
        ct.to_str().is_ok_and(|t| {
            t.split(';')
                .next()
                .is_some_and(|e| e.trim().eq_ignore_ascii_case("application/json"))
        })
    }

    fn setup_ok(&self, typed: &str) -> bool {
        let Some(want) = self.setup_digest else {
            return false;
        };
        let typed = typed.trim_matches(|c: char| c.is_ascii_whitespace());
        if typed.len() > 256 {
            return false;
        }
        ct_eq(&sha256(typed.as_bytes()), &want)
    }

    fn check_lock(&self, now: u64) -> Result<(), Stop> {
        match self.limiter().locked(now) {
            Some(secs) => Err(Stop::Limited(secs)),
            None => Ok(()),
        }
    }

    /// Turns a handler's outcome into the one answer a refusal gets.
    fn settle(&self, result: Res) -> Response {
        match result {
            Ok(r) => r,
            Err(Stop::Deny(reason)) => {
                tracing::warn!(reason, "sign-in refused");
                empty(StatusCode::FORBIDDEN)
            }
            Err(Stop::Fail(reason)) => {
                tracing::warn!(reason, "sign-in refused");
                self.limiter().fail(self.now_ms());
                empty(StatusCode::FORBIDDEN)
            }
            Err(Stop::Unavailable) => {
                tracing::error!("sign-in is not available");
                empty(StatusCode::SERVICE_UNAVAILABLE)
            }
            Err(Stop::Limited(secs)) => limited(secs),
        }
    }

    fn take_pending(&self, challenge: &[u8], now: u64) -> Option<Pending> {
        let mut list = self.pending();
        list.retain(|p| now < p.expires_ms);
        let mut at = None;
        for (i, p) in list.iter().enumerate() {
            if ct_eq(&p.challenge, challenge) {
                at = Some(i);
            }
        }
        list.remove(at?)
    }

    fn new_challenge(&self, kind: Kind) -> Result<[u8; 32], Stop> {
        let challenge = random_bytes::<32>(&*self.random).map_err(|_| Stop::Unavailable)?;
        let now = self.now_ms();
        let mut list = self.pending();
        list.retain(|p| now < p.expires_ms);
        while list.len() >= MAX_CHALLENGES {
            list.pop_front();
        }
        list.push_back(Pending {
            challenge,
            kind,
            expires_ms: now.saturating_add(CHALLENGE_MS),
        });
        Ok(challenge)
    }

    async fn passkey_count(self: &Arc<Self>) -> Result<i64, Stop> {
        let me = self.clone();
        match blocking(move || me.db.passkey_count()).await {
            Some(Ok(n)) => Ok(n),
            _ => Err(Stop::Unavailable),
        }
    }

    // ---- the guard ----

    async fn guard_api(self: &Arc<Self>, mut req: Request, next: Next) -> Response {
        if !self.host_ok(&req) {
            return empty(StatusCode::MISDIRECTED_REQUEST);
        }
        let changed = self.db.subscribe_sessions();
        let session = match self.session_for(req.headers()).await {
            Ok(Some(s)) => s,
            Ok(None) => return empty(StatusCode::UNAUTHORIZED),
            Err(_) => return empty(StatusCode::SERVICE_UNAVAILABLE),
        };
        if !self.csrf_ok(req.method(), req.headers()) {
            return empty(StatusCode::FORBIDDEN);
        }
        req.extensions_mut().insert(SessionGuard {
            auth: self.clone(),
            hash: session.hash,
            changed,
        });
        req.extensions_mut().insert(session);
        next.run(req).await
    }

    async fn guard_auth(self: &Arc<Self>, req: Request, next: Next) -> Response {
        if !self.host_ok(&req) {
            return empty(StatusCode::MISDIRECTED_REQUEST);
        }
        if !self.csrf_ok(req.method(), req.headers()) {
            return empty(StatusCode::FORBIDDEN);
        }
        let known = matches!(
            req.uri().path(),
            "/auth/state"
                | "/auth/register/start"
                | "/auth/register/finish"
                | "/auth/login/start"
                | "/auth/login/finish"
        );
        if !known {
            return empty(StatusCode::NOT_FOUND);
        }
        if req.method() == Method::POST
            && let Err(secs) = self.limiter().allow_post(self.now_ms())
        {
            return limited(secs);
        }
        next.run(req).await
    }
}

fn limited(secs: u64) -> Response {
    let mut res = empty(StatusCode::TOO_MANY_REQUESTS);
    if let Ok(v) = HeaderValue::from_str(&secs.to_string()) {
        res.headers_mut().insert(RETRY_AFTER, v);
    }
    res
}

/// The layer over the whole main router. It acts on `/api`, `/api/…` and
/// `/auth/…`, and on nothing else (`/healthz`, `/readyz` and the UI are open).
pub async fn guard(State(auth): State<Option<Arc<Auth>>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let is_api = path == "/api" || path.starts_with("/api/");
    let is_auth = path == "/auth" || path.starts_with("/auth/");
    if !is_api && !is_auth {
        return next.run(req).await;
    }
    let mut res = match &auth {
        None if is_api => empty(StatusCode::UNAUTHORIZED),
        None => empty(StatusCode::NOT_FOUND),
        Some(a) if is_api => a.guard_api(req, next).await,
        Some(a) => a.guard_auth(req, next).await,
    };
    let stream = res
        .headers()
        .get(CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"));
    if !stream {
        res.headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

/// The `/auth` routes and the session routes under `/api`. Build it only when
/// `[auth]` is set, and layer [`guard`] over the merged router.
pub fn router(auth: Arc<Auth>) -> Router {
    Router::new()
        .route("/auth/state", get(state))
        .route("/auth/register/start", post(register_start))
        .route("/auth/register/finish", post(register_finish))
        .route("/auth/login/start", post(login_start))
        .route("/auth/login/finish", post(login_finish))
        .route("/api/session", get(session_route))
        .route("/api/sign-out", post(sign_out))
        .route("/api/sign-out-everywhere", post(sign_out_everywhere))
        .with_state(auth)
}

/// Spawns the sweep on the current runtime until `stop` turns true.
pub async fn run_sweep(auth: Arc<Auth>, mut stop: watch::Receiver<bool>) {
    let mut every = tokio::time::interval(SWEEP_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = every.tick() => {
                let a = auth.clone();
                let _ = blocking(move || a.sweep()).await;
            }
            _ = async { let _ = stop.wait_for(|s| *s).await; } => break,
        }
    }
}

// ---- handlers ----

async fn state(State(auth): State<Arc<Auth>>) -> Response {
    match auth.passkey_count().await {
        Ok(n) => {
            json_ok(json!({"first_run": n == 0, "setup_code_set": auth.setup_digest.is_some()}))
        }
        Err(s) => auth.settle(Err(s)),
    }
}

async fn session_route() -> Response {
    json_ok(json!({"signed_in": true}))
}

async fn read_body(req: Request) -> Result<(HeaderMap, axum::body::Bytes), Stop> {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| Stop::Deny("body"))?;
    Ok((parts.headers, bytes))
}

fn parse<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, Stop> {
    serde_json::from_slice(bytes).map_err(|_| Stop::Deny("body"))
}

fn decode(text: &str) -> Result<Vec<u8>, Stop> {
    base64::decode_url(text).map_err(|_| Stop::Fail("encoding"))
}

#[derive(Deserialize, Default)]
struct StartBody {
    setup_code: Option<String>,
}

#[derive(Deserialize)]
struct RegisterFinishBody {
    setup_code: Option<String>,
    response: RegisterResponse,
}

#[derive(Deserialize)]
struct RegisterResponse {
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    #[serde(rename = "attestationObject")]
    attestation_object: String,
}

#[derive(Deserialize)]
struct LoginFinishBody {
    #[serde(rename = "rawId")]
    raw_id: String,
    response: LoginResponse,
}

#[derive(Deserialize)]
struct LoginResponse {
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    #[serde(rename = "authenticatorData")]
    authenticator_data: String,
    signature: String,
}

async fn register_start(State(auth): State<Arc<Auth>>, req: Request) -> Response {
    let result = auth.do_register_start(req).await;
    auth.settle(result)
}

async fn register_finish(State(auth): State<Arc<Auth>>, req: Request) -> Response {
    let result = auth.do_register_finish(req).await;
    auth.settle(result)
}

async fn login_start(State(auth): State<Arc<Auth>>, req: Request) -> Response {
    let result = auth.do_login_start(req).await;
    auth.settle(result)
}

async fn login_finish(State(auth): State<Arc<Auth>>, req: Request) -> Response {
    let result = auth.do_login_finish(req).await;
    auth.settle(result)
}

impl Auth {
    async fn do_register_start(self: &Arc<Self>, req: Request) -> Res {
        let now = self.now_ms();
        self.check_lock(now)?;
        let (headers, bytes) = read_body(req).await?;
        let body: StartBody = if bytes.is_empty() {
            StartBody::default()
        } else {
            parse(&bytes)?
        };
        let session = self.session_for(&headers).await?;
        let count = self.passkey_count().await?;
        let authority = match session {
            Some(s) => {
                if count >= MAX_PASSKEYS || !s.step_up_fresh(self.now()) {
                    return Err(Stop::Deny("registration not allowed"));
                }
                Authority::Session(s.hash)
            }
            None => match body.setup_code.as_deref() {
                Some(code) if count == 0 && self.setup_ok(code) => Authority::FirstRun,
                Some(_) => return Err(Stop::Fail("setup code")),
                None => return Err(Stop::Deny("registration not allowed")),
            },
        };
        let me = self.clone();
        let handle = random_bytes::<16>(&*self.random).map_err(|_| Stop::Unavailable)?;
        let (handle, ids) = blocking(move || {
            let h = me
                .db
                .meta_init(USER_HANDLE_KEY, &base64::encode_url(&handle))?;
            Ok::<_, String>((h, me.db.passkey_credential_ids()?))
        })
        .await
        .and_then(Result::ok)
        .ok_or(Stop::Unavailable)?;
        let challenge = self.new_challenge(Kind::Register(authority))?;
        let exclude: Vec<_> = ids
            .iter()
            .map(|id| json!({"type": "public-key", "id": base64::encode_url(id)}))
            .collect();
        Ok(json_ok(json!({
            "rp": {"id": self.rp_id, "name": "ninja-admin"},
            "user": {"id": handle, "name": "owner", "displayName": "owner"},
            "challenge": base64::encode_url(&challenge),
            "pubKeyCredParams": [{"type": "public-key", "alg": -7}],
            "authenticatorSelection": {
                "residentKey": "required",
                "requireResidentKey": true,
                "userVerification": "required"
            },
            "attestation": "none",
            "excludeCredentials": exclude,
            "timeout": 120_000
        })))
    }

    async fn do_register_finish(self: &Arc<Self>, req: Request) -> Res {
        let now = self.now_ms();
        self.check_lock(now)?;
        let (headers, bytes) = read_body(req).await?;
        let body: RegisterFinishBody = parse(&bytes)?;
        let client_data = decode(&body.response.client_data_json)?;
        let attestation = decode(&body.response.attestation_object)?;
        let cd = webauthn::parse_client_data(&client_data).map_err(|r| Stop::Fail(r.as_str()))?;
        // The challenge is used up whether or not the rest passes.
        let pending = self
            .take_pending(&cd.challenge, now)
            .ok_or(Stop::Fail("challenge"))?;
        let Kind::Register(authority) = pending.kind else {
            return Err(Stop::Fail("challenge kind"));
        };
        match authority {
            Authority::FirstRun => {
                if !body.setup_code.as_deref().is_some_and(|c| self.setup_ok(c)) {
                    return Err(Stop::Fail("setup code"));
                }
            }
            Authority::Session(hash) => {
                let session = self.session_for(&headers).await?;
                let same = session
                    .as_ref()
                    .is_some_and(|s| ct_eq(&s.hash, &hash) && s.step_up_fresh(self.now()));
                if !same {
                    return Err(Stop::Deny("registration not allowed"));
                }
            }
        }
        let cred = webauthn::verify_registration(
            &client_data,
            &attestation,
            &self.rp_id,
            &self.origin,
            &pending.challenge,
        )
        .map_err(|r| Stop::Fail(r.as_str()))?;
        let max = match authority {
            Authority::FirstRun => 1,
            Authority::Session(_) => MAX_PASSKEYS,
        };
        let (me, at) = (self.clone(), self.now());
        let stored = blocking(move || {
            me.db.insert_passkey(
                &cred.credential_id,
                &cred.public_key,
                i64::from(cred.sign_count),
                at,
                max,
            )
        })
        .await
        .and_then(Result::ok)
        .ok_or(Stop::Unavailable)?;
        if !stored {
            return Err(Stop::Fail("not stored"));
        }
        tracing::info!("passkey registered");
        Ok(json_ok(json!({"ok": true})))
    }

    async fn do_login_start(self: &Arc<Self>, req: Request) -> Res {
        read_body(req).await?;
        let challenge = self.new_challenge(Kind::Login)?;
        Ok(json_ok(json!({
            "challenge": base64::encode_url(&challenge),
            "rpId": self.rp_id,
            "userVerification": "required",
            "allowCredentials": [],
            "timeout": 120_000
        })))
    }

    async fn do_login_finish(self: &Arc<Self>, req: Request) -> Res {
        let now = self.now_ms();
        self.check_lock(now)?;
        let (headers, bytes) = read_body(req).await?;
        let body: LoginFinishBody = parse(&bytes)?;
        let raw_id = decode(&body.raw_id)?;
        let client_data = decode(&body.response.client_data_json)?;
        let auth_data = decode(&body.response.authenticator_data)?;
        let signature = decode(&body.response.signature)?;
        let cd = webauthn::parse_client_data(&client_data).map_err(|r| Stop::Fail(r.as_str()))?;
        let pending = self
            .take_pending(&cd.challenge, now)
            .ok_or(Stop::Fail("challenge"))?;
        if !matches!(pending.kind, Kind::Login) {
            return Err(Stop::Fail("challenge kind"));
        }
        let me = self.clone();
        let key = blocking(move || me.db.passkey_by_credential(&raw_id))
            .await
            .and_then(Result::ok)
            .ok_or(Stop::Unavailable)?
            .ok_or(Stop::Fail("unknown credential"))?;
        let count = webauthn::verify_assertion(
            &client_data,
            &auth_data,
            &signature,
            &key.public_key,
            &self.rp_id,
            &self.origin,
            &pending.challenge,
        )
        .map_err(|r| Stop::Fail(r.as_str()))?;
        // Synced passkeys always report 0, so two zeros are fine. Otherwise the
        // counter must grow.
        if (key.sign_count != 0 || count != 0) && i64::from(count) <= key.sign_count {
            tracing::warn!("counter did not increase (possible cloned authenticator)");
            return Err(Stop::Fail("counter"));
        }
        let id = random_bytes::<32>(&*self.random).map_err(|_| Stop::Unavailable)?;
        let id_text = base64::encode_url(&id);
        let (me, at, hash) = (self.clone(), self.now(), sha256(&id));
        let old = cookie_hash(&headers);
        blocking(move || {
            me.db
                .sign_in(key.id, i64::from(count), &hash, at, MAX_SESSIONS)?;
            if let Some(old) = old {
                me.db.delete_session(&old)?;
            }
            Ok::<_, String>(())
        })
        .await
        .and_then(Result::ok)
        .ok_or(Stop::Unavailable)?;
        tracing::info!("signed in");
        let mut res = json_ok(json!({"ok": true}));
        res.headers_mut()
            .append(SET_COOKIE, set_cookie(&id_text, CAP_MS / 1000));
        Ok(res)
    }
}

async fn sign_out(
    State(auth): State<Arc<Auth>>,
    axum::Extension(session): axum::Extension<Session>,
) -> Response {
    let (me, hash) = (auth.clone(), session.hash);
    match blocking(move || me.db.delete_session(&hash)).await {
        Some(Ok(_)) => {
            tracing::info!("session revoked");
            cleared()
        }
        _ => empty(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn sign_out_everywhere(
    State(auth): State<Arc<Auth>>,
    axum::Extension(_session): axum::Extension<Session>,
) -> Response {
    let me = auth.clone();
    match blocking(move || me.db.delete_all_sessions()).await {
        Some(Ok(_)) => {
            tracing::info!("every session revoked");
            cleared()
        }
        _ => empty(StatusCode::SERVICE_UNAVAILABLE),
    }
}

fn cleared() -> Response {
    let mut res = json_ok(json!({"ok": true}));
    res.headers_mut().append(SET_COOKIE, set_cookie("", 0));
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(step_up_ms: i64) -> Session {
        Session {
            hash: [0; 32],
            created_ms: 0,
            step_up_ms,
        }
    }

    #[test]
    fn a_step_up_lasts_ten_minutes() {
        let s = session(1_000_000);
        let t = 1_000_000u64;
        assert_eq!(require_step_up(&s, t), Ok(()));
        assert_eq!(require_step_up(&s, t + 9 * 60_000 + 59_999), Ok(()));
        assert_eq!(
            require_step_up(&s, t + 10 * 60_000),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            require_step_up(&s, t + 3_600_000),
            Err(StatusCode::FORBIDDEN)
        );
    }

    #[test]
    fn a_step_up_in_the_future_is_not_fresh() {
        let s = session(1_000_000);
        assert_eq!(require_step_up(&s, 999_999), Err(StatusCode::FORBIDDEN));
        assert_eq!(require_step_up(&s, 0), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn a_session_prints_as_redacted() {
        assert_eq!(format!("{:?}", session(0)), "Session(<redacted>)");
    }

    #[test]
    fn validity_has_an_idle_limit_and_an_absolute_cap() {
        assert!(valid(0, 0, IDLE_MS - 1));
        assert!(!valid(0, 0, IDLE_MS));
        assert!(valid(0, CAP_MS - 1, CAP_MS - 1));
        assert!(!valid(0, CAP_MS - 1, CAP_MS));
        // A clock that went back does not end a session.
        assert!(valid(1000, 1000, 0));
    }
}
