//! Secrets come from the process environment only. systemd reads the
//! root-owned environment file; the hub never opens it.

use std::fmt;

use contract::server::{Scope, TokenError, Tokens};

/// The lowercase hex SHA-256 of the hub's own `read` token.
pub const READ_TOKEN_VAR: &str = "NINJA_ADMIN_HUB_READ_TOKEN_SHA256";

/// Holds the digest as `Tokens` and keeps no raw string.
pub struct Secrets {
    tokens: Tokens,
    read_token_set: bool,
}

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
}

impl fmt::Display for SecretsReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretsReason::NotUnicode => f.write_str("the value is not valid Unicode"),
            SecretsReason::Token(e) => e.fmt(f),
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
        match value {
            None => Ok(Secrets {
                tokens: Tokens::new(),
                read_token_set: false,
            }),
            Some(v) => {
                let tokens = Tokens::new()
                    .with_sha256_hex(v.trim(), Scope::Read)
                    .map_err(|reason| SecretsError {
                        variable: READ_TOKEN_VAR,
                        reason: SecretsReason::Token(reason),
                    })?;
                Ok(Secrets {
                    tokens,
                    read_token_set: true,
                })
            }
        }
    }

    pub fn from_env() -> Result<Secrets, SecretsError> {
        if std::env::var_os(READ_TOKEN_VAR).is_some_and(|v| v.to_str().is_none()) {
            return Err(SecretsError {
                variable: READ_TOKEN_VAR,
                reason: SecretsReason::NotUnicode,
            });
        }
        Secrets::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn read_token_set(&self) -> bool {
        self.read_token_set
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
        f.debug_struct("Secrets")
            .field(READ_TOKEN_VAR, &format_args!("{state}"))
            .finish()
    }
}
