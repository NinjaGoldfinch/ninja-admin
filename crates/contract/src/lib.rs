//! The admin contract types, version 1 (see `docs/CONTRACT.md`).
//!
//! The types are serde types. A response type ignores a field it does not know;
//! a request type refuses one. With the `server` feature the crate also gives
//! an axum router for a service to serve `manifest` and `status`.

mod action;
mod error;
mod event;
mod manifest;
mod metrics;
mod status;

#[cfg(feature = "server")]
pub mod server;

pub use action::{ActionCall, ActionResult, RunState};
pub use error::{BAD_REQUEST, ErrorBody, ErrorDetail, FORBIDDEN, NOT_FOUND, UNAUTHENTICATED};
pub use event::Event;
pub use manifest::{ActionDecl, Capability, Danger, Manifest, MetricDecl, MetricKind};
pub use metrics::{MetricValue, Metrics};
pub use status::{Check, State, Status};

/// The path prefix of every admin route (see `docs/CONTRACT.md`).
pub const ADMIN_PREFIX: &str = "/admin/v1";

/// The value of `contract` in a version 1 manifest.
pub const CONTRACT_VERSION: &str = "1";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_prefix_is_versioned() {
        assert_eq!(ADMIN_PREFIX, "/admin/v1");
    }

    #[test]
    fn contract_version_is_one() {
        assert_eq!(CONTRACT_VERSION, "1");
    }
}
