//! GitHub App sign-in: the key, the JSON Web Token and the installation token.
//!
//! The hub signs a short JSON Web Token (RS256, by `ring`) with the App's
//! signing key and exchanges it for an installation token that is narrowed to
//! read-only permissions. The token lives in memory only and is made again
//! after 50 minutes: `expires_at` is never read.
//!
//! No type here that holds the key or a token has a `Debug` or `Display` with
//! its value, and no error text holds a value.

use std::fmt;
use std::sync::Arc;

use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::{Deserialize, Serialize};

use super::SourceError;
use crate::base64;

/// A token is used for this long after it was made: 50 minutes. GitHub's
/// installation tokens last an hour.
pub const TOKEN_LIFETIME_SECS: u64 = 50 * 60;

/// The sign-in request's `iat` is this far in the past, for clock drift.
const IAT_BACK_SECS: u64 = 60;
/// The sign-in request's `exp` is this far ahead: under GitHub's ten minutes.
const EXP_AHEAD_SECS: u64 = 9 * 60;

/// The permissions the everyday token asks for. Every one is `read`. A token
/// that can start a workflow is made for one dispatch only (see
/// [`dispatch_token_request_body`]) and is never held.
pub const READ_PERMISSIONS: [&str; 7] = [
    "metadata",
    "contents",
    "pull_requests",
    "checks",
    "statuses",
    "deployments",
    "actions",
];

/// Why a key could not be read. The text is fixed and says nothing about the
/// key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyError;

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a usable RSA key")
    }
}

impl std::error::Error for KeyError {}

/// The App's key. Cheap to clone.
#[derive(Clone)]
pub struct AppKey(Arc<RsaKeyPair>);

// Not derived: the key must never be printed.
impl fmt::Debug for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AppKey(<set>)")
    }
}

/// The armour lines of the two PEM kinds, `(begin, end, is_pkcs1)`.
const ARMOURS: [(&str, &str, bool); 2] = [
    (
        concat!("-----BEGIN RSA ", "PRIVATE", " KEY-----"),
        concat!("-----END RSA ", "PRIVATE", " KEY-----"),
        true,
    ),
    (
        concat!("-----BEGIN ", "PRIVATE", " KEY-----"),
        concat!("-----END ", "PRIVATE", " KEY-----"),
        false,
    ),
];

/// The base64 text between the armour lines of a PEM block, and its kind.
fn pem_block(pem: &str) -> Option<(bool, String)> {
    let mut lines = pem.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?;
    let (_, end, pkcs1) = ARMOURS.iter().find(|(begin, _, _)| *begin == first)?;
    let mut body = String::new();
    loop {
        let line = lines.next()?;
        if line == *end {
            break;
        }
        if line.contains(':') || line.starts_with("-----") {
            return None;
        }
        body.push_str(line);
    }
    lines.next().is_none().then_some((*pkcs1, body))
}

impl AppKey {
    /// Reads a PKCS#1 or PKCS#8 PEM file.
    pub fn from_pem(pem: &str) -> Result<AppKey, KeyError> {
        let (pkcs1, body) = pem_block(pem).ok_or(KeyError)?;
        let der = base64::decode_std(&body).map_err(|_| KeyError)?;
        let pair = if pkcs1 {
            RsaKeyPair::from_der(&der)
        } else {
            RsaKeyPair::from_pkcs8(&der)
        };
        pair.map(|p| AppKey(Arc::new(p))).map_err(|_| KeyError)
    }

    /// Reads the PEM file given as one base64 line.
    pub fn from_pem_b64(line: &str) -> Result<AppKey, KeyError> {
        let bytes = base64::decode_std(line.trim()).map_err(|_| KeyError)?;
        let pem = String::from_utf8(bytes).map_err(|_| KeyError)?;
        AppKey::from_pem(&pem)
    }
}

/// The App: its client ID, the installation and the key.
#[derive(Clone)]
pub struct GitHubApp {
    pub client_id: String,
    pub installation_id: u64,
    pub key: AppKey,
}

// Not derived: nothing of the App is printed.
impl fmt::Debug for GitHubApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitHubApp(<set>)")
    }
}

#[derive(Serialize)]
struct Claims<'a> {
    iat: u64,
    exp: u64,
    iss: &'a str,
}

const JWT_HEADER: &str = r#"{"alg":"RS256","typ":"JWT"}"#;

/// A signed JSON Web Token for `now_secs` (seconds since the epoch).
pub fn jwt(app: &GitHubApp, now_secs: u64) -> Result<String, SourceError> {
    let fail = || SourceError::Refused("cannot sign the GitHub App request".into());
    let claims = Claims {
        iat: now_secs.saturating_sub(IAT_BACK_SECS),
        exp: now_secs.saturating_add(EXP_AHEAD_SECS),
        iss: &app.client_id,
    };
    let claims = serde_json::to_vec(&claims).map_err(|_| fail())?;
    let signing_input = format!(
        "{}.{}",
        base64::encode_url(JWT_HEADER.as_bytes()),
        base64::encode_url(&claims)
    );
    let mut signature = vec![0u8; app.key.0.public().modulus_len()];
    app.key
        .0
        .sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            signing_input.as_bytes(),
            &mut signature,
        )
        .map_err(|_| fail())?;
    Ok(format!(
        "{signing_input}.{}",
        base64::encode_url(&signature)
    ))
}

/// The body of the installation token request: read access only.
pub fn token_request_body() -> String {
    let permissions: serde_json::Map<String, serde_json::Value> = READ_PERMISSIONS
        .iter()
        .map(|p| ((*p).to_string(), serde_json::Value::from("read")))
        .collect();
    serde_json::json!({ "permissions": permissions }).to_string()
}

/// An installation token. It has no `Debug` and no `Display`.
pub struct InstallationToken(String);

impl InstallationToken {
    /// The token text, for the `Authorization` header only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

#[derive(Deserialize)]
struct TokenAnswer {
    token: String,
    permissions: Option<std::collections::BTreeMap<String, serde_json::Value>>,
}

/// Reads the answer to the installation token request. It fails closed: no
/// `permissions` object, a permission that was not asked for, or one above
/// `read`, is refused. `expires_at` is not read.
pub fn parse_token_answer(body: &[u8]) -> Result<InstallationToken, SourceError> {
    let bad = |why: &str| SourceError::Malformed(why.into());
    let answer: TokenAnswer =
        serde_json::from_slice(body).map_err(|_| bad("GitHub App sign-in answer"))?;
    if answer.token.is_empty() || !answer.token.chars().all(|c| c.is_ascii_graphic()) {
        return Err(bad("GitHub App sign-in answer"));
    }
    let permissions = answer
        .permissions
        .ok_or_else(|| bad("GitHub App sign-in answer has no permissions"))?;
    let read_only = permissions.iter().all(|(name, level)| {
        READ_PERMISSIONS.contains(&name.as_str()) && level.as_str() == Some("read")
    });
    if !read_only {
        return Err(SourceError::Refused(
            "GitHub App access is more than read".into(),
        ));
    }
    Ok(InstallationToken(answer.token))
}

/// The installation token in memory, with the time it was made.
#[derive(Default)]
pub struct TokenCache {
    held: Option<(InstallationToken, u64)>,
}

// Not derived: the token must never be printed.
impl fmt::Debug for TokenCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.held.is_some() {
            "TokenCache(<set>)"
        } else {
            "TokenCache(<empty>)"
        })
    }
}

impl TokenCache {
    /// The token while `minted_at <= now < minted_at + 50 minutes`.
    pub fn current(&self, now_secs: u64) -> Option<&str> {
        let (token, minted_at) = self.held.as_ref()?;
        (*minted_at <= now_secs && now_secs < minted_at.saturating_add(TOKEN_LIFETIME_SECS))
            .then(|| token.expose())
    }

    pub fn store(&mut self, token: InstallationToken, now_secs: u64) {
        self.held = Some((token, now_secs));
    }

    pub fn clear(&mut self) {
        self.held = None;
    }
}

// ---- the per-dispatch token (P2-03) ----

/// The body of the request for the token of one dispatch: one repository and
/// `actions: write`. GitHub adds `metadata: read` itself.
pub fn dispatch_token_request_body(repo_name: &str) -> String {
    serde_json::json!({
        "repositories": [repo_name],
        "permissions": { "actions": "write" },
    })
    .to_string()
}

/// A token for one dispatch. It has no `Clone`, `Debug`, `Display`, `Serialize`
/// or `Deref`: it is built by [`parse_dispatch_token_answer`], used for one
/// request and dropped.
pub struct DispatchToken(String);

impl DispatchToken {
    /// The token text, for the `Authorization` header of one request only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Why an answer to the dispatch token request was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchTokenError {
    /// A permission, a repository or a selection other than the one asked for,
    /// or a field that is missing.
    TooWide,
    /// Not JSON of the expected shape, or a token that is not printable ASCII.
    Malformed,
}

#[derive(Deserialize)]
struct DispatchAnswer {
    token: String,
    permissions: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    repository_selection: Option<String>,
    repositories: Option<Vec<DispatchRepo>>,
}

#[derive(Deserialize)]
struct DispatchRepo {
    full_name: String,
}

/// Reads the answer to the dispatch token request. It fails closed unless the
/// permissions are exactly `actions: write` (and optionally `metadata: read`),
/// the selection is `selected` and the one repository is `full_name`
/// (ASCII case-insensitive). A missing field is a refusal, never a default.
pub fn parse_dispatch_token_answer(
    body: &[u8],
    full_name: &str,
) -> Result<DispatchToken, DispatchTokenError> {
    parse_scoped(body, full_name, &["actions"]).map(DispatchToken)
}

/// The same refusals for the contents token.
pub type ScopedTokenError = DispatchTokenError;

/// The body of the request for the token of one release step: one repository
/// and `contents: write`. GitHub adds `metadata: read` itself.
pub fn contents_token_request_body(repo_name: &str) -> String {
    serde_json::json!({
        "repositories": [repo_name],
        "permissions": { "contents": "write" },
    })
    .to_string()
}

/// A token that can write the contents of one repository, for one release
/// step. It has no `Clone`, `Debug`, `Display`, `Serialize` or `Deref`.
pub struct ContentsToken(String);

impl ContentsToken {
    /// The token text, for the `Authorization` header of one request only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Reads the answer to the contents token request, with the refusals of
/// [`parse_dispatch_token_answer`] and `contents: write` as the one permission.
pub fn parse_contents_token_answer(
    body: &[u8],
    full_name: &str,
) -> Result<ContentsToken, ScopedTokenError> {
    parse_scoped(body, full_name, &["contents"]).map(ContentsToken)
}

/// The shared check. Private: no caller names a permission. Each of `required`
/// must be `write`, and nothing else but `metadata: read` may be there.
fn parse_scoped(
    body: &[u8],
    full_name: &str,
    required: &[&str],
) -> Result<String, DispatchTokenError> {
    let answer: DispatchAnswer =
        serde_json::from_slice(body).map_err(|_| DispatchTokenError::Malformed)?;
    if answer.token.is_empty() || !answer.token.chars().all(|c| c.is_ascii_graphic()) {
        return Err(DispatchTokenError::Malformed);
    }
    let too_wide = DispatchTokenError::TooWide;
    let permissions = answer.permissions.ok_or(too_wide)?;
    let has_it = required
        .iter()
        .all(|p| permissions.get(*p).and_then(|v| v.as_str()) == Some("write"));
    let only_allowed = permissions.iter().all(|(name, level)| {
        (required.contains(&name.as_str()) && level.as_str() == Some("write"))
            || (name == "metadata" && level.as_str() == Some("read"))
    });
    if !has_it || !only_allowed {
        return Err(too_wide);
    }
    if answer.repository_selection.as_deref() != Some("selected") {
        return Err(too_wide);
    }
    match answer.repositories.as_deref() {
        Some([one]) if one.full_name.eq_ignore_ascii_case(full_name) => {}
        _ => return Err(too_wide),
    }
    Ok(answer.token)
}

// ---- the per-bump token (P3-05) ----

/// The body of the request for the token of one version bump: one repository,
/// `contents: write` (the blobs, the tree, the commit and the branch) and
/// `pull_requests: write` (the pull request). GitHub adds `metadata: read`
/// itself.
pub fn bump_token_request_body(repo_name: &str) -> String {
    serde_json::json!({
        "repositories": [repo_name],
        "permissions": { "contents": "write", "pull_requests": "write" },
    })
    .to_string()
}

/// A token for one version bump. It has no `Clone`, `Debug`, `Display`,
/// `Serialize` or `Deref`: it is built by [`parse_bump_token_answer`], used for
/// one job and dropped.
pub struct BumpToken(String);

impl BumpToken {
    /// The token text, for the `Authorization` header of one job only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Reads the answer to the bump token request. It fails closed unless the
/// permissions are exactly `contents: write` and `pull_requests: write` (and
/// optionally `metadata: read`), the selection is `selected` and the one
/// repository is `full_name` (ASCII case-insensitive).
pub fn parse_bump_token_answer(
    body: &[u8],
    full_name: &str,
) -> Result<BumpToken, ScopedTokenError> {
    parse_scoped(body, full_name, &["contents", "pull_requests"]).map(BumpToken)
}
