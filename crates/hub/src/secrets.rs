//! Secrets come from the process environment only. systemd reads the
//! root-owned environment file; the hub never opens it.

use std::collections::HashMap;
use std::fmt;

use contract::server::{Scope, TokenError, Tokens};

use crate::registry::{Service, service_token_var};
use crate::sources::github_app::{AppKey, GitHubApp};

/// The lowercase hex SHA-256 of the hub's own `read` token.
pub const READ_TOKEN_VAR: &str = "NINJA_ADMIN_HUB_READ_TOKEN_SHA256";

/// The lowercase or uppercase hex SHA-256 of the first-run setup code.
pub const SETUP_CODE_VAR: &str = "NINJA_ADMIN_HUB_SETUP_CODE_SHA256";

/// The GitHub App's client ID.
pub const GITHUB_CLIENT_ID_VAR: &str = "NINJA_ADMIN_HUB_GITHUB_CLIENT_ID";
/// The installation's ID, in digits.
pub const GITHUB_INSTALLATION_ID_VAR: &str = "NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID";
/// The App's PEM file as one base64 line (a systemd environment file holds
/// single lines).
pub const GITHUB_APP_KEY_VAR: &str = "NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64";

const GITHUB_VARS: [&str; 3] = [
    GITHUB_CLIENT_ID_VAR,
    GITHUB_INSTALLATION_ID_VAR,
    GITHUB_APP_KEY_VAR,
];

/// Holds the digest as `Tokens` and keeps no raw string.
pub struct Secrets {
    tokens: Tokens,
    read_token_set: bool,
    /// The digest of the setup code. The code itself is never held.
    setup_code: Option<[u8; 32]>,
    github_app: Option<GitHubApp>,
    /// One `read` token for each service that has an `admin_url`, by name.
    service_tokens: HashMap<String, ServiceToken>,
}

/// A service's `read` token. It has no `Debug` that prints it and no
/// `Display`.
#[derive(Clone)]
pub struct ServiceToken(String);

impl ServiceToken {
    /// Trims the ends, then requires 1 to 4096 visible ASCII characters.
    pub fn new(value: &str) -> Result<ServiceToken, ServiceTokenReason> {
        let value = value.trim();
        if value.is_empty() {
            return Err(ServiceTokenReason::Empty);
        }
        if value.len() > 4096 || !value.chars().all(|c| c.is_ascii_graphic()) {
            return Err(ServiceTokenReason::BadCharacters);
        }
        Ok(ServiceToken(value.to_string()))
    }

    /// The token text, for the one `Authorization` header of its service.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ServiceToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceToken(<redacted>)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceTokenReason {
    /// A service has an `admin_url` and its variable is not set.
    Missing,
    NotUnicode,
    Empty,
    /// Not 1 to 4096 visible ASCII characters.
    BadCharacters,
}

impl fmt::Display for ServiceTokenReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "is not set, but the service has an admin_url",
            Self::NotUnicode => "the value is not valid Unicode",
            Self::Empty => "is empty",
            Self::BadCharacters => "is not 1 to 4096 visible ASCII characters",
        })
    }
}

/// A service token variable that is missing or bad. It names the variable and
/// never holds a value.
#[derive(Debug)]
pub struct ServiceTokenError {
    pub variable: String,
    pub reason: ServiceTokenReason,
}

impl fmt::Display for ServiceTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.variable, self.reason)
    }
}

impl std::error::Error for ServiceTokenError {}

#[derive(Debug)]
pub struct SecretsError {
    pub variable: &'static str,
    pub reason: SecretsReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretsReason {
    /// The value is not valid Unicode.
    NotUnicode,
    Token(TokenError),
    /// One of the three GitHub App variables is set and this one is not.
    Missing,
    /// Not 1 to 100 characters of letters, digits, `.`, `_` and `-`.
    BadClientId,
    /// Not ASCII digits that make a number above zero.
    NotDigits,
    /// Not a base64 line holding a usable RSA key in a PEM file.
    BadKey,
    /// Not 64 hex characters.
    BadDigest,
}

impl fmt::Display for SecretsReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretsReason::NotUnicode => f.write_str("the value is not valid Unicode"),
            SecretsReason::Token(e) => e.fmt(f),
            SecretsReason::Missing => {
                f.write_str("is not set, but the other GitHub App variables are")
            }
            SecretsReason::BadClientId => f.write_str("is not a valid client ID"),
            SecretsReason::NotDigits => f.write_str("is not a number above zero in digits"),
            SecretsReason::BadKey => f.write_str("is not a base64 line of a usable RSA key"),
            SecretsReason::BadDigest => f.write_str("is not 64 hex characters"),
        }
    }
}

impl fmt::Display for SecretsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.variable, self.reason)
    }
}

impl std::error::Error for SecretsError {}

impl Secrets {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Secrets, SecretsError> {
        let value = lookup(READ_TOKEN_VAR).filter(|v| !v.trim().is_empty());
        let (tokens, read_token_set) = match value {
            None => (Tokens::new(), false),
            Some(v) => {
                let tokens = Tokens::new()
                    .with_sha256_hex(v.trim(), Scope::Read)
                    .map_err(|reason| SecretsError {
                        variable: READ_TOKEN_VAR,
                        reason: SecretsReason::Token(reason),
                    })?;
                (tokens, true)
            }
        };
        Ok(Secrets {
            tokens,
            read_token_set,
            setup_code: setup_code(&lookup)?,
            github_app: github_app(&lookup)?,
            service_tokens: HashMap::new(),
        })
    }

    pub fn from_env() -> Result<Secrets, SecretsError> {
        for variable in [READ_TOKEN_VAR, SETUP_CODE_VAR]
            .into_iter()
            .chain(GITHUB_VARS)
        {
            if std::env::var_os(variable).is_some_and(|v| v.to_str().is_none()) {
                return Err(SecretsError {
                    variable,
                    reason: SecretsReason::NotUnicode,
                });
            }
        }
        Secrets::from_lookup(|k| std::env::var(k).ok())
    }

    /// Reads each service's `read` token from `NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_<NAME>`.
    /// A service with an `admin_url` and no variable is an error. A variable of
    /// a service with no `admin_url` is ignored.
    pub fn read_service_tokens(
        &mut self,
        services: &[Service],
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<(), ServiceTokenError> {
        let mut tokens = HashMap::new();
        for s in services.iter().filter(|s| s.admin_url.is_some()) {
            let variable = service_token_var(&s.name);
            let err = |reason| ServiceTokenError {
                variable: variable.clone(),
                reason,
            };
            let value = lookup(&variable).ok_or_else(|| err(ServiceTokenReason::Missing))?;
            let token = ServiceToken::new(&value).map_err(err)?;
            tokens.insert(s.name.clone(), token);
        }
        self.service_tokens = tokens;
        Ok(())
    }

    /// [`read_service_tokens`](Self::read_service_tokens) over the process
    /// environment, with the check that each value is valid Unicode.
    pub fn read_service_tokens_from_env(
        &mut self,
        services: &[Service],
    ) -> Result<(), ServiceTokenError> {
        for s in services.iter().filter(|s| s.admin_url.is_some()) {
            let variable = service_token_var(&s.name);
            if std::env::var_os(&variable).is_some_and(|v| v.to_str().is_none()) {
                return Err(ServiceTokenError {
                    variable,
                    reason: ServiceTokenReason::NotUnicode,
                });
            }
        }
        self.read_service_tokens(services, |k| std::env::var(k).ok())
    }

    /// The token of the service called `name`, if it has one.
    pub fn service_token(&self, name: &str) -> Option<&ServiceToken> {
        self.service_tokens.get(name)
    }

    /// How many service tokens are set.
    pub fn service_tokens_set(&self) -> usize {
        self.service_tokens.len()
    }

    /// The SHA-256 of the setup code, when the variable is set.
    pub fn setup_code_digest(&self) -> Option<[u8; 32]> {
        self.setup_code
    }

    pub fn setup_code_set(&self) -> bool {
        self.setup_code.is_some()
    }

    pub fn read_token_set(&self) -> bool {
        self.read_token_set
    }

    /// Whether the three GitHub App variables are set.
    pub fn github_app_set(&self) -> bool {
        self.github_app.is_some()
    }

    pub fn github_app(&self) -> Option<&GitHubApp> {
        self.github_app.as_ref()
    }

    pub fn tokens(&self) -> Tokens {
        self.tokens.clone()
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = if self.read_token_set {
            "<set>"
        } else {
            "<unset>"
        };
        let app = if self.github_app.is_some() {
            "<set>"
        } else {
            "<unset>"
        };
        f.debug_struct("Secrets")
            .field(READ_TOKEN_VAR, &format_args!("{state}"))
            .field(
                SETUP_CODE_VAR,
                &format_args!(
                    "{}",
                    if self.setup_code.is_some() {
                        "<set>"
                    } else {
                        "<unset>"
                    }
                ),
            )
            .field("github_app", &format_args!("{app}"))
            .field(
                "service_tokens",
                &format_args!("{} set", self.service_tokens.len()),
            )
            .finish()
    }
}

/// The GitHub App from its three variables. All unset (or blank) is `None`.
/// Some but not all is an error that names the first one missing. No error
/// holds a value.
fn github_app(lookup: &impl Fn(&str) -> Option<String>) -> Result<Option<GitHubApp>, SecretsError> {
    let values: Vec<Option<String>> = GITHUB_VARS
        .iter()
        .map(|v| lookup(v).filter(|x| !x.trim().is_empty()))
        .collect();
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let err = |variable, reason| SecretsError { variable, reason };
    if let Some(i) = values.iter().position(Option::is_none) {
        return Err(err(GITHUB_VARS[i], SecretsReason::Missing));
    }
    let [Some(client_id), Some(installation), Some(key)] = <[Option<String>; 3]>::try_from(values)
        .map_err(|_| err(GITHUB_CLIENT_ID_VAR, SecretsReason::Missing))?
    else {
        return Err(err(GITHUB_CLIENT_ID_VAR, SecretsReason::Missing));
    };
    let client_id = client_id.trim().to_string();
    let id_ok = (1..=100).contains(&client_id.len())
        && client_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !id_ok {
        return Err(err(GITHUB_CLIENT_ID_VAR, SecretsReason::BadClientId));
    }
    let installation = installation.trim();
    let installation_id = (installation.chars().all(|c| c.is_ascii_digit()))
        .then(|| installation.parse::<u64>().ok())
        .flatten()
        .filter(|n| *n > 0)
        .ok_or_else(|| err(GITHUB_INSTALLATION_ID_VAR, SecretsReason::NotDigits))?;
    let key =
        AppKey::from_pem_b64(&key).map_err(|_| err(GITHUB_APP_KEY_VAR, SecretsReason::BadKey))?;
    Ok(Some(GitHubApp {
        client_id,
        installation_id,
        key,
    }))
}

/// The setup code's digest: 64 hex characters of either case, or unset (blank
/// is unset). No error holds the value.
fn setup_code(lookup: &impl Fn(&str) -> Option<String>) -> Result<Option<[u8; 32]>, SecretsError> {
    let Some(value) = lookup(SETUP_CODE_VAR).filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    let bad = || SecretsError {
        variable: SETUP_CODE_VAR,
        reason: SecretsReason::BadDigest,
    };
    let hex = value.trim().as_bytes();
    if hex.len() != 64 {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(hex.chunks(2)) {
        let nibble = |c: u8| char::from(c).to_digit(16).ok_or_else(bad);
        *byte = u8::try_from(nibble(pair[0])? * 16 + nibble(pair[1])?).map_err(|_| bad())?;
    }
    Ok(Some(out))
}
