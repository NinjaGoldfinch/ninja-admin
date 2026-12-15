//! The outside systems, each behind a trait.
//!
//! The hub depends on the traits only. Nothing outside this module names a
//! fake. The GitHub client's logic is in [`github_rest`], over a `Transport`
//! seam. Its real transport is [`https`], with the App sign-in in
//! [`github_app`]. The contract client is [`contract_http`], over a second
//! wire in [`https`]. The ingest client is [`ingest_http`], over the same wire.
//! The Cloudflare client is [`cloudflare_http`], over a third wire in
//! [`https`]. Each trait has only the calls those tasks' boxes need.
//!
//! - [`github::GitHub`], for P1-01: repositories, CI state, pull requests, the
//!   latest release, deployments, their statuses and jobs, and commit statuses.
//! - [`service::ContractService`], for P1-04: manifest, status and metrics of
//!   one service, as the types in the `contract` crate.
//! - [`ingest::Ingest`], for P1-06: the host list, one host's stats and alerts.
//! - [`cloudflare::Cloudflare`], for P4-01: one GraphQL analytics request.
//!
//! A trait method is `fn call(&self, ..) -> impl Future<Output = Result<T,
//! SourceError>> + Send`. The traits are not used as `dyn`: collectors are
//! generic over them.
//!
//! The parsing of an outside answer lives in plain `parse_*` functions that
//! take one body and return the hub's small types. The fakes use them now and
//! the real clients reuse them later. A list answer is one page: a real client
//! joins pages itself.
//!
//! The fakes are in [`fake`], behind the `fakes` feature, and answer from files
//! under `fixtures/` (`github/`, `ingest/`, `cloudflare/` and `contract/`).
//! `fixtures/README.md` says how a fixture is made. The release build does not
//! switch the feature on, so the release binary holds no fake.

pub mod cloudflare;
pub mod cloudflare_http;
pub mod contract_http;
#[cfg(any(test, feature = "fakes"))]
pub mod fake;
pub mod github;
pub mod github_app;
pub mod github_rest;
pub mod https;
pub mod ingest;
pub mod ingest_http;
pub mod service;

use std::fmt;
use std::time::Duration;

/// Why a call to an outside system gave no answer.
///
/// A message never holds a token, a header value or text from an answer body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// The system could not be reached, or answered with a server error.
    Unavailable(String),
    /// The system asked the hub to slow down, with the wait if it said so.
    RateLimited { retry_after: Option<Duration> },
    /// The system refused the request (a 4xx answer or a GraphQL error).
    Refused(String),
    /// The answer could not be read.
    Malformed(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(why) => write!(f, "unavailable: {why}"),
            Self::RateLimited {
                retry_after: Some(wait),
            } => write!(f, "rate limited, retry after {}s", wait.as_secs()),
            Self::RateLimited { retry_after: None } => write!(f, "rate limited"),
            Self::Refused(why) => write!(f, "refused: {why}"),
            Self::Malformed(why) => write!(f, "malformed answer: {why}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// A `Malformed` error that keeps only the line, the column and the category.
///
/// serde_json's own text can echo values from the body, so it is not used.
pub(crate) fn malformed(what: &str, err: &serde_json::Error) -> SourceError {
    SourceError::Malformed(format!(
        "{what}: {:?} at line {} column {}",
        err.classify(),
        err.line(),
        err.column()
    ))
}

/// Reads one JSON body into `T`.
pub(crate) fn from_body<T: serde::de::DeserializeOwned>(
    what: &str,
    body: &[u8],
) -> Result<T, SourceError> {
    serde_json::from_slice(body).map_err(|e| malformed(what, &e))
}
