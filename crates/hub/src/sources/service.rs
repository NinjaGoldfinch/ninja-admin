//! A service that serves the admin contract (P1-04).
//!
//! The answers are the types in the `contract` crate. A call takes one
//! [`ContractTarget`]: the service's name, its admin base URL (which ends in
//! `/admin/v1`) and its `read` token. The client appends `/manifest`,
//! `/status` or `/metrics`.

use std::fmt;
use std::future::Future;

use contract::{Manifest, Metrics, Status};

use super::{SourceError, from_body};
use crate::registry::AdminUrl;
use crate::secrets::ServiceToken;

/// Where one service is and how to sign in to it. Built once at start from one
/// service's configured URL and that service's token only.
#[derive(Clone)]
pub struct ContractTarget {
    /// The configured name, which is safe to log.
    pub name: String,
    pub admin_url: AdminUrl,
    pub token: Option<ServiceToken>,
}

impl ContractTarget {
    pub fn new(name: String, admin_url: AdminUrl, token: Option<ServiceToken>) -> Self {
        Self {
            name,
            admin_url,
            token,
        }
    }
}

// Not derived: the token and the URL are not printed.
impl fmt::Debug for ContractTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContractTarget({})", self.name)
    }
}

/// What the hub reads from one service's admin URL.
pub trait ContractService {
    /// `GET <admin_url>/manifest`.
    fn manifest(
        &self,
        target: &ContractTarget,
    ) -> impl Future<Output = Result<Manifest, SourceError>> + Send;
    /// `GET <admin_url>/status`.
    fn status(
        &self,
        target: &ContractTarget,
    ) -> impl Future<Output = Result<Status, SourceError>> + Send;
    /// `GET <admin_url>/metrics`. Not polled yet.
    fn metrics(
        &self,
        target: &ContractTarget,
    ) -> impl Future<Output = Result<Metrics, SourceError>> + Send;
}

/// Parses a manifest body.
pub fn parse_manifest(body: &[u8]) -> Result<Manifest, SourceError> {
    from_body("manifest", body)
}

/// Parses a status body.
pub fn parse_status(body: &[u8]) -> Result<Status, SourceError> {
    from_body("status", body)
}

/// Parses a metrics body.
pub fn parse_metrics(body: &[u8]) -> Result<Metrics, SourceError> {
    from_body("metrics", body)
}
