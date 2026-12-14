//! Cloudflare's GraphQL Analytics API, for P4-01.
//!
//! One request can carry several datasets. The answer is kept raw: P4-01
//! decides the storage shape.

use std::future::Future;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{SourceError, from_body};

/// What the hub reads from Cloudflare.
pub trait Cloudflare {
    /// `POST /client/v4/graphql` with the request.
    fn analytics(
        &self,
        request: &GraphqlRequest,
    ) -> impl Future<Output = Result<GraphqlAnswer, SourceError>> + Send;
}

/// A GraphQL request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphqlRequest {
    pub query: String,
    #[serde(default)]
    pub variables: Value,
}

/// The `data` of a GraphQL answer.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphqlAnswer {
    pub data: Value,
}

impl GraphqlAnswer {
    /// The rows of one dataset, across `viewer.accounts[*]` and
    /// `viewer.zones[*]`.
    pub fn rows(&self, dataset: &str) -> Vec<&Value> {
        let viewer = &self.data["viewer"];
        ["accounts", "zones"]
            .iter()
            .filter_map(|scope| viewer[*scope].as_array())
            .flatten()
            .filter_map(|entry| entry[dataset].as_array())
            .flatten()
            .collect()
    }
}

/// Parses a GraphQL answer body.
///
/// A non-empty `errors` array is `Refused`; the message holds the count and the
/// codes, never the messages. A missing or null `data` is `Malformed`.
pub fn parse_graphql_answer(body: &[u8]) -> Result<GraphqlAnswer, SourceError> {
    let value: Value = from_body("graphql answer", body)?;
    if let Some(errors) = value["errors"].as_array().filter(|e| !e.is_empty()) {
        let codes: Vec<&str> = errors
            .iter()
            .filter_map(|e| e["extensions"]["code"].as_str())
            .filter(|c| {
                c.len() <= 40
                    && c.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .collect();
        return Err(SourceError::Refused(format!(
            "graphql: {} error(s), codes [{}]",
            errors.len(),
            codes.join(", ")
        )));
    }
    match value.get("data") {
        Some(data) if !data.is_null() => Ok(GraphqlAnswer { data: data.clone() }),
        _ => Err(SourceError::Malformed("graphql answer: no data".into())),
    }
}
