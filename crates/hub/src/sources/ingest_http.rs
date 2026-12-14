//! The real [`Ingest`]: `GET` of `ninja-ingest`'s read routes over a [`Wire`].
//!
//! This file names no hyper type. The scheme, host and port always come from
//! the config file's `[ingest] url`. The hub sends no credential: ninja-ingest's
//! read routes take no token, so a request has `Accept` and `User-Agent` and
//! nothing else the hub sets. A redirect is not followed and nothing more is
//! sent.
//!
//! The one value from an answer that reaches a path is a host name from the
//! list, and only after [`valid_ingest_host`](crate::registry::valid_ingest_host)
//! passed it (letters, digits, `.` and `-`). A name that fails sends nothing.
//! Nothing else from an answer, such as a header, a `Location` or a body
//! field, ever becomes part of a URL.
//!
//! An error holds fixed text only: never the URL, a header or a body. The
//! `error` text of an ingest answer is compared with a constant and dropped.

use axum::http::header::{ACCEPT, USER_AGENT};
use axum::http::{HeaderValue, Method, Request};

use super::SourceError;
use super::https::{RawAnswer, ServiceWire, Wire, user_agent};
use super::ingest::{
    AlertEvent, Host, Ingest, NO_SAMPLES_TEXT, StatsAnswer, parse_host_alerts, parse_host_stats,
    parse_hosts, parse_ingest_error,
};
use crate::registry::{IngestPath, IngestUrl};

/// The ingest client over a wire. [`HttpIngest::new`] gives the real one.
pub struct HttpIngest<W: Wire = ServiceWire> {
    base: IngestUrl,
    wire: W,
}

impl HttpIngest {
    /// The client on the real network. It opens no connection until the first
    /// request.
    pub fn new(base: IngestUrl) -> Self {
        Self::with_wire(base, ServiceWire::new())
    }
}

impl<W: Wire> HttpIngest<W> {
    pub fn with_wire(base: IngestUrl, wire: W) -> Self {
        Self { base, wire }
    }
}

fn fixed(why: &str) -> SourceError {
    SourceError::Refused(why.into())
}

/// The request for one path. It has no `Authorization` header.
pub fn request(base: &IngestUrl, path: IngestPath<'_>) -> Result<Request<Vec<u8>>, SourceError> {
    let agent =
        HeaderValue::from_str(&user_agent()).map_err(|_| fixed("cannot build the request"))?;
    Request::builder()
        .method(Method::GET)
        .uri(base.join(path)?)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, agent)
        .body(Vec::new())
        .map_err(|_| fixed("cannot build the request"))
}

fn status_error(status: u16) -> SourceError {
    match status {
        300..=399 => fixed("redirect not followed"),
        400..=499 => SourceError::Refused(format!("HTTP {status}")),
        _ => SourceError::Unavailable(format!("HTTP {status}")),
    }
}

impl<W: Wire + Sync> HttpIngest<W> {
    async fn send(&self, path: IngestPath<'_>) -> Result<RawAnswer, SourceError> {
        self.wire.send(request(&self.base, path)?).await
    }

    async fn get(&self, path: IngestPath<'_>) -> Result<Vec<u8>, SourceError> {
        let raw = self.send(path).await?;
        match raw.status {
            200 => Ok(raw.body),
            status => Err(status_error(status)),
        }
    }
}

impl<W: Wire + Sync> Ingest for HttpIngest<W> {
    async fn hosts(&self) -> Result<Vec<Host>, SourceError> {
        parse_hosts(&self.get(IngestPath::Hosts).await?)
    }

    async fn host_stats(&self, host: &str) -> Result<StatsAnswer, SourceError> {
        let raw = self.send(IngestPath::Stats(host)).await?;
        match raw.status {
            200 => Ok(StatsAnswer::Sample(parse_host_stats(&raw.body)?)),
            404 => Ok(StatsAnswer::UnknownHost),
            503 if parse_ingest_error(&raw.body).as_deref() == Some(NO_SAMPLES_TEXT) => {
                Ok(StatsAnswer::NoSamplesYet)
            }
            status => Err(status_error(status)),
        }
    }

    async fn host_alerts(&self, host: &str) -> Result<Vec<AlertEvent>, SourceError> {
        parse_host_alerts(&self.get(IngestPath::Alerts(host)).await?)
    }
}
