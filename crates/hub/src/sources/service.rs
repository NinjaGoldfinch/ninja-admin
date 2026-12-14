//! A service that serves the admin contract, for P1-04.
//!
//! The answers are the types in the `contract` crate. Token handling is left to
//! the real client.

use std::future::Future;

use contract::{Manifest, Metrics, Status};

use super::{SourceError, from_body};

/// What the hub reads from one service's admin URL.
pub trait ContractService {
    /// `GET <admin_url>/admin/v1/manifest`.
    fn manifest(
        &self,
        admin_url: &str,
    ) -> impl Future<Output = Result<Manifest, SourceError>> + Send;
    /// `GET <admin_url>/admin/v1/status`.
    fn status(&self, admin_url: &str) -> impl Future<Output = Result<Status, SourceError>> + Send;
    /// `GET <admin_url>/admin/v1/metrics`.
    fn metrics(&self, admin_url: &str)
    -> impl Future<Output = Result<Metrics, SourceError>> + Send;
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
