//! The real [`ContractService`]: `GET` of a service's admin routes over a
//! [`Wire`], with the service's `read` token.
//!
//! This file names no hyper type. The URL is built from the target's parts and
//! the constant `/admin/v1`; nothing from an answer ever becomes part of a URL.
//! A redirect is not followed. An error holds fixed text only: never the URL,
//! the token, a header or a body.

use axum::http::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
use axum::http::{HeaderValue, Method, Request};
use contract::{Manifest, Metrics, Status};

use super::SourceError;
use super::https::{ServiceWire, Wire, user_agent};
use super::service::{
    ContractService, ContractTarget, parse_manifest, parse_metrics, parse_status,
};
use crate::registry::Route;

/// The contract client over a wire. [`HttpContractService::new`] gives the real
/// one.
pub struct HttpContractService<W: Wire = ServiceWire> {
    wire: W,
}

impl HttpContractService {
    /// The client on the real network. It opens no connection until the first
    /// request.
    pub fn new() -> Self {
        Self::with_wire(ServiceWire::new())
    }
}

impl Default for HttpContractService {
    fn default() -> Self {
        Self::new()
    }
}

impl<W: Wire> HttpContractService<W> {
    pub fn with_wire(wire: W) -> Self {
        Self { wire }
    }
}

fn fixed(why: &str) -> SourceError {
    SourceError::Refused(why.into())
}

/// The request for one route. It needs a token: a target with none sends
/// nothing.
pub fn request(target: &ContractTarget, route: Route) -> Result<Request<Vec<u8>>, SourceError> {
    let token = target
        .token
        .as_ref()
        .ok_or_else(|| fixed("no token for this service"))?;
    let mut auth = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
        .map_err(|_| fixed("cannot build the request"))?;
    auth.set_sensitive(true);
    let agent =
        HeaderValue::from_str(&user_agent()).map_err(|_| fixed("cannot build the request"))?;
    Request::builder()
        .method(Method::GET)
        .uri(target.admin_url.join(route)?)
        .header(AUTHORIZATION, auth)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, agent)
        .body(Vec::new())
        .map_err(|_| fixed("cannot build the request"))
}

impl<W: Wire + Sync> HttpContractService<W> {
    async fn get(&self, target: &ContractTarget, route: Route) -> Result<Vec<u8>, SourceError> {
        let raw = self.wire.send(request(target, route)?).await?;
        match raw.status {
            200 => Ok(raw.body),
            300..=399 => Err(fixed("redirect not followed")),
            status @ 400..=499 => Err(SourceError::Refused(format!("HTTP {status}"))),
            status => Err(SourceError::Unavailable(format!("HTTP {status}"))),
        }
    }
}

impl<W: Wire + Sync> ContractService for HttpContractService<W> {
    async fn manifest(&self, target: &ContractTarget) -> Result<Manifest, SourceError> {
        parse_manifest(&self.get(target, Route::Manifest).await?)
    }

    async fn status(&self, target: &ContractTarget) -> Result<Status, SourceError> {
        parse_status(&self.get(target, Route::Status).await?)
    }

    async fn metrics(&self, target: &ContractTarget) -> Result<Metrics, SourceError> {
        parse_metrics(&self.get(target, Route::Metrics).await?)
    }
}
