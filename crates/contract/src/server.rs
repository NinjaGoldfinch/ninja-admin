//! An axum router that serves `manifest` and `status`, and a guard that checks
//! the bearer token and its scope (D5).
//!
//! Tokens are kept as SHA-256 digests, never as text. The crate prints and
//! logs nothing, and no answer holds the presented token or a digest.

use std::fmt;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use sha2::{Digest, Sha256};

use crate::{ADMIN_PREFIX, ErrorBody, FORBIDDEN, Manifest, Status, UNAUTHENTICATED};

/// What a token may do. `Act` includes `Read` (D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Read,
    Act,
}

impl Scope {
    /// Whether a token with this scope may use a route that needs `needed`.
    pub fn allows(self, needed: Scope) -> bool {
        self == Scope::Act || needed == Scope::Read
    }
}

/// Why a digest was refused by [`Tokens::with_sha256_hex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    /// The value is not 64 hexadecimal characters.
    NotSha256Hex,
    /// The value is the digest of the empty string.
    EmptyToken,
    /// The digest was given twice.
    Duplicate,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TokenError::NotSha256Hex => "a token digest must be 64 hexadecimal characters",
            TokenError::EmptyToken => "a token digest must not be the digest of an empty token",
            TokenError::Duplicate => "a token digest was given twice",
        })
    }
}

impl std::error::Error for TokenError {}

type Digest32 = [u8; 32];

fn digest(token: &str) -> Digest32 {
    let out = Sha256::digest(token.as_bytes());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&out);
    bytes
}

/// The SHA-256 of a token as 64 lowercase hex characters. For tests and
/// tooling: a service is given this value, not the token.
/// [`Tokens::with_sha256_hex`] accepts either case.
pub fn sha256_hex(token: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for byte in digest(token) {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn decode_hex(hex: &str) -> Option<Digest32> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = (nibble(bytes[2 * i])? << 4) | nibble(bytes[2 * i + 1])?;
    }
    Some(out)
}

/// The tokens a service accepts: SHA-256 digests with a scope, and nothing
/// else. Empty, it refuses every request.
#[derive(Clone, Default)]
pub struct Tokens {
    entries: Vec<(Digest32, Scope)>,
}

impl Tokens {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a token's SHA-256 digest, given as 64 hex characters in either
    /// case, with its scope.
    pub fn with_sha256_hex(mut self, hex: &str, scope: Scope) -> Result<Self, TokenError> {
        let digest = decode_hex(hex).ok_or(TokenError::NotSha256Hex)?;
        if digest == self::digest("") {
            return Err(TokenError::EmptyToken);
        }
        if self.entries.iter().any(|(d, _)| *d == digest) {
            return Err(TokenError::Duplicate);
        }
        self.entries.push((digest, scope));
        Ok(self)
    }

    /// The scope of a presented token. Every stored digest is compared over
    /// all 32 bytes, and there is no early exit.
    fn scope_of(&self, token: &str) -> Option<Scope> {
        let presented = digest(token);
        let mut found = None;
        for (stored, scope) in &self.entries {
            let mut diff = 0u8;
            for (a, b) in presented.iter().zip(stored.iter()) {
                diff |= a ^ b;
            }
            if diff == 0 {
                found = Some(*scope);
            }
        }
        found
    }
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scopes: Vec<Scope> = self.entries.iter().map(|(_, s)| *s).collect();
        f.debug_struct("Tokens")
            .field("count", &scopes.len())
            .field("scopes", &scopes)
            .finish()
    }
}

/// The value a service supplies. A service that updates it keeps its own lock.
pub trait AdminSource: Send + Sync + 'static {
    fn manifest(&self) -> Manifest;
    fn status(&self) -> Status;
}

fn unauthenticated() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
        Json(ErrorBody::new(UNAUTHENTICATED, "authentication required")),
    )
        .into_response()
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorBody::new(
            FORBIDDEN,
            "this token may not use this route",
        )),
    )
        .into_response()
}

/// The token of a request that has exactly one `Authorization` header of the
/// form `Bearer <token>`, with the scheme in any letter case.
fn bearer_token(req: &Request) -> Option<&str> {
    let mut values = req.headers().get_all(AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let text = value.to_str().ok()?;
    let (scheme, token) = text.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return None;
    }
    Some(token)
}

async fn guard(
    State((tokens, needed)): State<(Arc<Tokens>, Scope)>,
    req: Request,
    next: Next,
) -> Response {
    let Some(have) = bearer_token(&req).and_then(|t| tokens.scope_of(t)) else {
        return unauthenticated();
    };
    if !have.allows(needed) {
        return forbidden();
    }
    next.run(req).await
}

/// Puts every route of `routes` behind a bearer token with at least the scope
/// `needed`. A service uses this for its own `act` routes too. There is no way
/// to turn the check off.
pub fn require<S>(routes: Router<S>, needed: Scope, tokens: Arc<Tokens>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    routes.route_layer(from_fn_with_state((tokens, needed), guard))
}

async fn get_manifest<A: AdminSource>(State(source): State<Arc<A>>) -> Json<Manifest> {
    Json(source.manifest())
}

async fn get_status<A: AdminSource>(State(source): State<Arc<A>>) -> Json<Status> {
    Json(source.status())
}

/// Serves `GET {ADMIN_PREFIX}/manifest` and `GET {ADMIN_PREFIX}/status` behind
/// the `read` scope. Mount it only on the admin listener bound to the tailnet
/// interface, never on the public port (D4). A service merges it into its own
/// router.
pub fn router<A: AdminSource>(source: Arc<A>, tokens: Tokens) -> Router {
    let routes = Router::new()
        .route(&format!("{ADMIN_PREFIX}/manifest"), get(get_manifest::<A>))
        .route(&format!("{ADMIN_PREFIX}/status"), get(get_status::<A>))
        .with_state(source);
    require(routes, Scope::Read, Arc::new(tokens))
}
