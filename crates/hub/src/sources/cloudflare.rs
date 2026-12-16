//! Cloudflare's GraphQL Analytics API, for P4-01.
//!
//! One request can carry several datasets. The answer is kept raw in
//! [`GraphqlAnswer`]. P4-01's shape is decided: [`r2_records`] maps R2's three
//! datasets into [`StorageRecord`](crate::storage::StorageRecord)s, and
//! [`query_cost`] counts what a request costs against Cloudflare's query
//! limit, so that the real client ([`super::cloudflare_http`]) can keep a
//! budget. Both are pure.

use std::collections::BTreeMap;
use std::future::Future;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{SourceError, from_body};
use crate::storage::{Egress, Period, Provider, StorageRecord};
use crate::traffic::{StatusClasses, TrafficRecord};

/// The `extensions.code` of an answer to an account-based request whose budget
/// is spent.
const BUDGET_CODE: &str = "budget";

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
/// codes, never the messages. The one exception is the code `budget`, which
/// Cloudflare's opt-in account-based mode gives when the budget is spent: that
/// is `RateLimited` with no wait given. Only `extensions.code` is read. A
/// missing or null `data` is `Malformed`.
pub fn parse_graphql_answer(body: &[u8]) -> Result<GraphqlAnswer, SourceError> {
    let value: Value = from_body("graphql answer", body)?;
    if let Some(errors) = value["errors"].as_array().filter(|e| !e.is_empty()) {
        if errors
            .iter()
            .any(|e| e["extensions"]["code"].as_str() == Some(BUDGET_CODE))
        {
            return Err(SourceError::RateLimited { retry_after: None });
        }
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

// ---- the R2 datasets ----

/// R2's storage dataset: `max { objectCount payloadSize metadataSize
/// uploadCount }` by `bucketName`.
pub const R2_STORAGE: &str = "r2StorageAdaptiveGroups";
/// R2's operations dataset: `sum { requests }` by `bucketName` and
/// `actionType`.
pub const R2_OPERATIONS: &str = "r2OperationsAdaptiveGroups";
/// R2's bandwidth dataset: `sum { bytesDownload bytesUpload }` by
/// `bucketName`. It leaves out transfers under 100 KiB.
pub const R2_BANDWIDTH: &str = "r2BandwidthUsageAdaptiveGroups";

/// What is known of one bucket while the datasets are read.
#[derive(Default)]
struct Bucket {
    bytes: u64,
    objects: u64,
    operations: BTreeMap<String, u64>,
    download: u64,
    upload: u64,
}

/// A `Malformed` error. `dataset` and `what` are the code's own constants:
/// nothing from the answer is ever put in the text.
fn bad(dataset: &str, what: &str, why: &str) -> SourceError {
    SourceError::Malformed(format!("{dataset}: {what} {why}"))
}

/// R2's naming rule: 3 to 63 lowercase letters, digits and `-`, and no `-` at
/// either end.
fn plain_bucket(name: &str) -> bool {
    let b = name.as_bytes();
    (3..=63).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

/// A bucket name as Cloudflare's analytics gives it: R2's own rule, or a
/// jurisdiction prefix before it (2 to 16 lower-case ASCII letters, one `_`,
/// then a name that passes R2's rule), as in `eu_my-bucket`. The prefix is
/// part of the name everywhere.
fn valid_bucket(name: &str) -> bool {
    match name.split_once('_') {
        None => plain_bucket(name),
        Some((jurisdiction, bucket)) => {
            (2..=16).contains(&jurisdiction.len())
                && jurisdiction.bytes().all(|c| c.is_ascii_lowercase())
                && plain_bucket(bucket)
        }
    }
}

/// An action type: 1 to 64 ASCII letters, digits, `_` and `-`.
fn valid_action(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// The bucket of a row: `None` for the empty string (a row for the account
/// itself), an error for a missing, non-string or badly named bucket.
fn row_bucket<'a>(dataset: &str, row: &'a Value) -> Result<Option<&'a str>, SourceError> {
    let name = row["dimensions"]["bucketName"]
        .as_str()
        .ok_or_else(|| bad(dataset, "dimensions.bucketName", "is missing"))?;
    if name.is_empty() {
        return Ok(None);
    }
    if !valid_bucket(name) {
        return Err(bad(
            dataset,
            "dimensions.bucketName",
            "is not a valid bucket name",
        ));
    }
    Ok(Some(name))
}

/// A number from a row. JSON `null` counts as absent; a missing number is
/// absent too. Anything that is not a whole, non-negative number is
/// `Malformed`.
fn optional_number(
    dataset: &str,
    row: &Value,
    group: &str,
    field: &str,
    label: &str,
) -> Result<Option<u64>, SourceError> {
    match &row[group][field] {
        Value::Null => Ok(None),
        v => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| bad(dataset, label, "is not a whole number")),
    }
}

fn required_number(
    dataset: &str,
    row: &Value,
    group: &str,
    field: &str,
    label: &str,
) -> Result<u64, SourceError> {
    optional_number(dataset, row, group, field, label)?
        .ok_or_else(|| bad(dataset, label, "is missing"))
}

/// The buckets that have at least one storage row in `answer`, sorted. Rows
/// are read as [`r2_records`] reads them: the empty bucket is skipped and a
/// bad name is `Malformed`. A bucket seen only in the operations or bandwidth
/// rows is not in the list: its size is not known for the period.
pub fn r2_storage_buckets(answer: &GraphqlAnswer) -> Result<Vec<String>, SourceError> {
    let mut names = std::collections::BTreeSet::new();
    for row in answer.rows(R2_STORAGE) {
        if let Some(name) = row_bucket(R2_STORAGE, row)? {
            names.insert(name.to_string());
        }
    }
    Ok(names.into_iter().collect())
}

/// Maps R2's three datasets in `answer` to one record for each bucket.
///
/// - Storage is a level: for each bucket the largest `max.objectCount`, and
///   the largest `max.payloadSize + max.metadataSize` of a row, are kept, not
///   added up. `metadataSize` and `uploadCount` may be absent or `null`.
/// - Operations are `sum.requests`, added up for each bucket and `actionType`
///   over every `actionStatus` (and any other row split).
/// - Egress is `sum.bytesDownload` and `sum.bytesUpload`, added up for each
///   bucket. It is a lower bound: Cloudflare leaves out transfers under
///   100 KiB.
///
/// A bucket seen in any dataset gets a record, with zeros for what is missing.
/// The records are sorted by bucket and additions saturate.
///
/// A row whose `bucketName` is the empty string is skipped, in all three
/// datasets. **This is a guess** from the dataset's form, not a documented
/// fact: operations on the account itself (listing buckets, for one) may carry
/// no bucket. A row with no `bucketName` at all, or one that breaks R2's
/// naming rule, is `Malformed`, as is an `actionType` outside 1 to 64 ASCII
/// letters, digits, `_` and `-`, and a required number that is missing,
/// negative, fractional or not a number.
///
/// A `Malformed` text names the dataset and the field and never holds a value
/// from the answer.
pub fn r2_records(
    answer: &GraphqlAnswer,
    period: Period,
) -> Result<Vec<StorageRecord>, SourceError> {
    let mut buckets: BTreeMap<String, Bucket> = BTreeMap::new();

    for row in answer.rows(R2_STORAGE) {
        let Some(name) = row_bucket(R2_STORAGE, row)? else {
            continue;
        };
        let objects = required_number(R2_STORAGE, row, "max", "objectCount", "max.objectCount")?;
        let payload = required_number(R2_STORAGE, row, "max", "payloadSize", "max.payloadSize")?;
        let metadata = optional_number(R2_STORAGE, row, "max", "metadataSize", "max.metadataSize")?;
        optional_number(R2_STORAGE, row, "max", "uploadCount", "max.uploadCount")?;
        let bucket = buckets.entry(name.to_string()).or_default();
        bucket.objects = bucket.objects.max(objects);
        bucket.bytes = bucket
            .bytes
            .max(payload.saturating_add(metadata.unwrap_or(0)));
    }

    for row in answer.rows(R2_OPERATIONS) {
        let Some(name) = row_bucket(R2_OPERATIONS, row)? else {
            continue;
        };
        let action = row["dimensions"]["actionType"]
            .as_str()
            .ok_or_else(|| bad(R2_OPERATIONS, "dimensions.actionType", "is missing"))?;
        if !valid_action(action) {
            return Err(bad(
                R2_OPERATIONS,
                "dimensions.actionType",
                "is not a valid action type",
            ));
        }
        let requests = required_number(R2_OPERATIONS, row, "sum", "requests", "sum.requests")?;
        let bucket = buckets.entry(name.to_string()).or_default();
        let total = bucket.operations.entry(action.to_string()).or_insert(0);
        *total = total.saturating_add(requests);
    }

    for row in answer.rows(R2_BANDWIDTH) {
        let Some(name) = row_bucket(R2_BANDWIDTH, row)? else {
            continue;
        };
        let down = required_number(
            R2_BANDWIDTH,
            row,
            "sum",
            "bytesDownload",
            "sum.bytesDownload",
        )?;
        let up = required_number(R2_BANDWIDTH, row, "sum", "bytesUpload", "sum.bytesUpload")?;
        let bucket = buckets.entry(name.to_string()).or_default();
        bucket.download = bucket.download.saturating_add(down);
        bucket.upload = bucket.upload.saturating_add(up);
    }

    Ok(buckets
        .into_iter()
        .map(|(bucket, b)| StorageRecord {
            provider: Provider::R2,
            bucket,
            bytes: b.bytes,
            objects: b.objects,
            operations: b.operations,
            egress: Egress {
                download_bytes: b.download,
                upload_bytes: b.upload,
            },
            period,
        })
        .collect())
}

// ---- the zone dataset (P4-03) ----

/// A zone's hourly request groups: `sum { requests bytes responseStatusMap {
/// edgeResponseStatus requests } }`, under `viewer.zones[*]`, with the zone's
/// `zoneTag` selected so a row can be matched to its zone.
pub const ZONE_REQUESTS: &str = "httpRequests1hGroups";

/// A zone id as the hub holds it: 32 lower-case hex characters.
fn zone_id(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A required whole number, for the dataset of [`zone_records`].
fn whole(value: &Value, label: &str) -> Result<u64, SourceError> {
    match value {
        Value::Null => Err(bad(ZONE_REQUESTS, label, "is missing")),
        v => v
            .as_u64()
            .ok_or_else(|| bad(ZONE_REQUESTS, label, "is not a whole number")),
    }
}

/// The zones in `answer` as one record each, sorted by zone, and how many of
/// the `asked` zones the answer did not hold.
///
/// - A zone's `httpRequests1hGroups` rows are added up: `sum.requests`,
///   `sum.bytes`, and each `sum.responseStatusMap` entry's `requests` under the
///   class of its `edgeResponseStatus` (see
///   [`StatusClasses::add`](crate::traffic::StatusClasses::add)). A null or
///   missing `responseStatusMap` is empty.
/// - A zone in the answer with no rows is a record of zeros: no traffic. A
///   missing `httpRequests1hGroups` is no rows; one that is present but not a
///   list (`null` included) is [`SourceError::Malformed`].
/// - A zone that was asked but is not in the answer has no record. It is
///   counted, and nothing is stored for it.
///
/// `zoneTag` must be a string of 32 lower-case hex characters, one of `asked`,
/// and seen once; else `Malformed`. A `Malformed` text names the dataset and
/// the field and never holds a value or a zone id from the answer.
pub fn zone_records(
    answer: &GraphqlAnswer,
    asked: &[String],
    period: Period,
) -> Result<(Vec<TrafficRecord>, usize), SourceError> {
    let mut found: BTreeMap<String, TrafficRecord> = BTreeMap::new();
    let zones = answer.data["viewer"]["zones"].as_array();
    for entry in zones.into_iter().flatten() {
        let tag = entry["zoneTag"]
            .as_str()
            .filter(|t| zone_id(t))
            .ok_or_else(|| bad(ZONE_REQUESTS, "zoneTag", "is missing or not a zone id"))?;
        if !asked.iter().any(|a| a == tag) {
            return Err(bad(
                ZONE_REQUESTS,
                "zoneTag",
                "is not a zone that was asked",
            ));
        }
        if found.contains_key(tag) {
            return Err(bad(ZONE_REQUESTS, "zoneTag", "is repeated"));
        }
        let mut record = TrafficRecord {
            zone: tag.to_string(),
            requests: 0,
            bytes: 0,
            statuses: StatusClasses::default(),
            period,
        };
        let groups: &[Value] = match entry.get(ZONE_REQUESTS) {
            None => &[],
            Some(Value::Array(rows)) => rows,
            Some(_) => return Err(bad(ZONE_REQUESTS, ZONE_REQUESTS, "is not a list")),
        };
        for row in groups {
            let requests = required_number(ZONE_REQUESTS, row, "sum", "requests", "sum.requests")?;
            let bytes = required_number(ZONE_REQUESTS, row, "sum", "bytes", "sum.bytes")?;
            record.requests = record.requests.saturating_add(requests);
            record.bytes = record.bytes.saturating_add(bytes);
            let map = &row["sum"]["responseStatusMap"];
            match map {
                Value::Null => {}
                Value::Array(items) => {
                    for item in items {
                        let status = whole(
                            &item["edgeResponseStatus"],
                            "sum.responseStatusMap.edgeResponseStatus",
                        )?;
                        let n = whole(&item["requests"], "sum.responseStatusMap.requests")?;
                        record.statuses.add(status, n);
                    }
                }
                _ => {
                    return Err(bad(ZONE_REQUESTS, "sum.responseStatusMap", "is not a list"));
                }
            }
        }
        found.insert(tag.to_string(), record);
    }
    let missing = asked.iter().filter(|a| !found.contains_key(*a)).count();
    Ok((found.into_values().collect(), missing))
}

// ---- the cost of a query ----

/// The longest query text `query_cost` reads.
pub const MAX_QUERY_BYTES: usize = 16 * 1024;
/// Most zones one `zoneTag_in` may name.
pub const MAX_ZONES: usize = 10;

/// The one text of every refusal by [`query_cost`].
const UNCOUNTABLE: &str = "cannot count the query's cost";

fn uncountable() -> SourceError {
    SourceError::Refused(UNCOUNTABLE.into())
}

/// One token of a query. Names, numbers and keywords are all `Word`; a string
/// keeps no text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tok<'a> {
    Word(&'a [u8]),
    Str,
    Punct(u8),
}

impl Tok<'_> {
    fn is_word(&self, text: &str) -> bool {
        matches!(self, Tok::Word(w) if *w == text.as_bytes())
    }
}

/// Skips a string whose opening quote is at `i`; the index after it.
fn skip_string(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes[i..].starts_with(b"\"\"\"") {
        let mut j = i + 3;
        while j < bytes.len() {
            if bytes[j..].starts_with(b"\\\"\"\"") {
                j += 4;
            } else if bytes[j..].starts_with(b"\"\"\"") {
                return Some(j + 3);
            } else {
                j += 1;
            }
        }
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'"' => return Some(j + 1),
            b'\n' | b'\r' => return None,
            _ => j += 1,
        }
    }
    None
}

/// Splits a query into tokens. `None` for anything it does not know: a
/// directive, a spread, an unterminated string, or a byte outside plain ASCII
/// (outside strings and comments).
fn lex(query: &str) -> Option<Vec<Tok<'_>>> {
    let bytes = query.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\n' | b'\r' | b',' => i += 1,
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'"' => {
                i = skip_string(bytes, i)?;
                out.push(Tok::Str);
            }
            b'.' => {
                if bytes.get(i + 1) == Some(&b'.') {
                    return None;
                }
                out.push(Tok::Punct(b));
                i += 1;
            }
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b':' | b'$' | b'!' | b'=' | b'|' | b'&'
            | b'-' | b'+' => {
                out.push(Tok::Punct(b));
                i += 1;
            }
            _ if b.is_ascii_alphanumeric() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                // The run is ASCII, so both ends are on boundaries.
                out.push(Tok::Word(&bytes[start..i]));
            }
            _ => return None,
        }
    }
    Some(out)
}

/// With `toks[start]` an opener, the index just after its matching closer.
/// `None` when the brackets do not match or are not closed.
fn skip_group(toks: &[Tok<'_>], start: usize) -> Option<usize> {
    let mut stack: Vec<u8> = Vec::new();
    for (offset, tok) in toks.get(start..)?.iter().enumerate() {
        let Tok::Punct(b) = tok else { continue };
        match b {
            b'{' => stack.push(b'}'),
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'}' | b')' | b']' => {
                if stack.pop() != Some(*b) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(start + offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Accounts,
    Zones,
}

/// How many scopes a block names, from the tokens between its parentheses.
/// The block must have exactly one top-level `filter` argument, and its
/// object must be exactly `{accountTag: <value>}` for accounts, or for zones
/// `{zoneTag: <value>}` (a `$name` there must name a string) or `{zoneTag_in: $name}` with `variables[name]` an
/// array of 1 to 10 strings. A value is a string or `$name`.
fn scope_count(scope: Scope, args: &[Tok<'_>], variables: &Value) -> Option<u32> {
    let mut depth = 0usize;
    let mut filter_at = None;
    let mut filters = 0;
    for (i, tok) in args.iter().enumerate() {
        match tok {
            Tok::Punct(b'{' | b'(' | b'[') => depth += 1,
            Tok::Punct(b'}' | b')' | b']') => depth = depth.checked_sub(1)?,
            t if depth == 0
                && t.is_word("filter")
                && args.get(i + 1) == Some(&Tok::Punct(b':')) =>
            {
                filters += 1;
                filter_at = Some(i + 2);
            }
            _ => {}
        }
    }
    if filters != 1 {
        return None;
    }
    let f = filter_at?;
    if args.get(f) != Some(&Tok::Punct(b'{')) || args.get(f + 2) != Some(&Tok::Punct(b':')) {
        return None;
    }
    let Some(Tok::Word(key)) = args.get(f + 1) else {
        return None;
    };
    // The value: a string, or `$name`; then the closing brace, and nothing
    // else in the filter.
    let (variable, after) = match (args.get(f + 3), args.get(f + 4)) {
        (Some(Tok::Str), _) => (None, f + 4),
        (Some(Tok::Punct(b'$')), Some(Tok::Word(name))) => (Some(*name), f + 5),
        _ => return None,
    };
    if args.get(after) != Some(&Tok::Punct(b'}')) {
        return None;
    }
    match (scope, *key) {
        (Scope::Accounts, b"accountTag") => Some(1),
        // A `$name` must name a string; a literal string is a string already.
        (Scope::Zones, b"zoneTag") => match variable {
            None => Some(1),
            Some(name) => {
                let name = std::str::from_utf8(name).ok()?;
                variables.get(name)?.is_string().then_some(1)
            }
        },
        (Scope::Zones, b"zoneTag_in") => {
            let name = std::str::from_utf8(variable?).ok()?;
            let zones = variables.get(name)?.as_array()?;
            if (1..=MAX_ZONES).contains(&zones.len()) && zones.iter().all(Value::is_string) {
                u32::try_from(zones.len()).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// What a request costs against Cloudflare's query limit.
///
/// Cloudflare counts the scopes of a query multiplied by the dataset nodes
/// they are applied to. So each `accounts` or `zones` block costs its number
/// of scopes times the number of dataset nodes in it, and the request costs
/// the sum. `analytics_request.json` costs 3: one account with two nodes, one
/// zone with one.
///
/// Only one form is accepted: a single `query` with the single root field
/// `viewer`, whose children are `accounts(...)` and `zones(...)` blocks, each
/// with one `filter` as [`scope_count`] describes, each with at least one
/// dataset node. The arguments and selections of a dataset node are skipped by
/// depth and never read. Anything else, including a query over 16 KiB, a
/// mutation, a subscription, a fragment or spread, a directive, an alias,
/// unbalanced brackets and an unterminated string, is `Refused` with one fixed
/// text, so that nothing uncounted is ever sent. It never panics and does not
/// recurse.
pub fn query_cost(request: &GraphqlRequest) -> Result<u32, SourceError> {
    cost(request).ok_or_else(uncountable)
}

fn cost(request: &GraphqlRequest) -> Option<u32> {
    if request.query.len() > MAX_QUERY_BYTES {
        return None;
    }
    let toks = lex(&request.query)?;
    let at = |i: usize| toks.get(i);
    let mut p = 0;
    // `query Name($v: T) {`, or a bare `{`.
    if at(p)?.is_word("query") {
        p += 1;
        if matches!(at(p), Some(Tok::Word(_))) {
            p += 1;
        }
        if at(p) == Some(&Tok::Punct(b'(')) {
            p = skip_group(&toks, p)?;
        }
    }
    if at(p) != Some(&Tok::Punct(b'{')) || !at(p + 1)?.is_word("viewer") {
        return None;
    }
    if at(p + 2) != Some(&Tok::Punct(b'{')) {
        return None;
    }
    p += 3;
    let mut total: u32 = 0;
    let mut blocks = 0;
    loop {
        match at(p)? {
            Tok::Punct(b'}') => {
                p += 1;
                break;
            }
            tok => {
                let scope = if tok.is_word("accounts") {
                    Scope::Accounts
                } else if tok.is_word("zones") {
                    Scope::Zones
                } else {
                    return None;
                };
                if at(p + 1) != Some(&Tok::Punct(b'(')) {
                    return None;
                }
                let close = skip_group(&toks, p + 1)?;
                let scopes = scope_count(scope, &toks[p + 2..close - 1], &request.variables)?;
                p = close;
                if at(p) != Some(&Tok::Punct(b'{')) {
                    return None;
                }
                p += 1;
                let mut nodes: u32 = 0;
                loop {
                    match at(p)? {
                        Tok::Punct(b'}') => {
                            p += 1;
                            break;
                        }
                        node if matches!(node, Tok::Word(_))
                            && !node.is_word("accounts")
                            && !node.is_word("zones") =>
                        {
                            nodes = nodes.checked_add(1)?;
                            p += 1;
                            if matches!(at(p), Some(Tok::Punct(b'('))) {
                                p = skip_group(&toks, p)?;
                            }
                            if matches!(at(p), Some(Tok::Punct(b'{'))) {
                                p = skip_group(&toks, p)?;
                            }
                        }
                        _ => return None,
                    }
                }
                if nodes == 0 {
                    return None;
                }
                total = total.checked_add(scopes.checked_mul(nodes)?)?;
                blocks += 1;
            }
        }
    }
    // The operation's own closing brace, and then nothing: one operation only.
    if blocks == 0 || at(p) != Some(&Tok::Punct(b'}')) || p + 1 != toks.len() {
        return None;
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(query: &str, variables: Value) -> GraphqlRequest {
        GraphqlRequest {
            query: query.into(),
            variables,
        }
    }

    fn cost_of(query: &str, variables: Value) -> Result<u32, SourceError> {
        query_cost(&req(query, variables))
    }

    fn refused(query: &str, variables: Value) {
        assert_eq!(
            cost_of(query, variables),
            Err(SourceError::Refused(UNCOUNTABLE.into())),
            "{query}"
        );
    }

    fn fixture(name: &str) -> GraphqlRequest {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/cloudflare")
            .join(name);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    const ONE: &str = "query Q($a: string!) { viewer { accounts(filter: {accountTag: $a}) { r2StorageAdaptiveGroups(limit: 1) { dimensions { bucketName } } } } }";

    #[test]
    fn the_fixtures_cost_three() {
        assert_eq!(query_cost(&fixture("analytics_request.json")), Ok(3));
        assert_eq!(query_cost(&fixture("r2_request.json")), Ok(3));
    }

    #[test]
    fn r2_request_asks_for_metadata_size() {
        assert!(fixture("r2_request.json").query.contains("metadataSize"));
    }

    #[test]
    fn a_zones_block_costs_its_zones_times_its_nodes() {
        let q =
            "query { viewer { zones(filter: {zoneTag_in: $zs}) { a(limit: 1) { x } b { y } } } }";
        let zones = json!({"zs": ["a", "b", "c", "d"]});
        assert_eq!(cost_of(q, zones), Ok(8));
        let one = "query { viewer { zones(filter: {zoneTag_in: $zs}) { a { x } } } }";
        assert_eq!(cost_of(one, json!({"zs": ["a", "b", "c", "d"]})), Ok(4));
        assert_eq!(cost_of(one, json!({"zs": ["a"]})), Ok(1));
        assert_eq!(
            cost_of(
                one,
                json!({"zs": ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]})
            ),
            Ok(10)
        );
    }

    #[test]
    fn a_literal_value_and_a_bare_query_are_counted() {
        let q = r#"{ viewer { zones(filter: {zoneTag: "<ZONE_ID>"}) { a { x } } accounts(filter: {accountTag: "<ACCOUNT_ID>"}) { b c } } }"#;
        assert_eq!(cost_of(q, Value::Null), Ok(3));
        assert_eq!(cost_of(ONE, Value::Null), Ok(1));
    }

    #[test]
    fn a_zone_tag_variable_must_name_a_string() {
        let q = "query { viewer { zones(filter: {zoneTag: $z}) { a { x } } } }";
        assert_eq!(cost_of(q, json!({"z": "abc"})), Ok(1));
        refused(q, json!({"z": 1}));
        refused(q, json!({"z": ["a"]}));
        refused(q, json!({"z": null}));
        refused(q, json!({}));
        refused(q, Value::Null);
    }

    #[test]
    fn a_zone_list_that_cannot_be_counted_is_refused() {
        let q = "query { viewer { zones(filter: {zoneTag_in: $zs}) { a { x } } } }";
        let eleven: Vec<String> = (0..11).map(|n| n.to_string()).collect();
        refused(q, json!({"zs": eleven}));
        refused(q, json!({"zs": []}));
        refused(q, json!({"zs": "a"}));
        refused(q, json!({"zs": [1, 2]}));
        refused(q, json!({}));
        refused(q, Value::Null);
        refused(
            r#"query { viewer { zones(filter: {zoneTag_in: ["a", "b"]}) { a { x } } } }"#,
            Value::Null,
        );
        refused(
            "query { viewer { zones(filter: {zoneTag_in: $zs, zoneTag: $z}) { a } } }",
            json!({"zs": ["a"]}),
        );
        refused(
            "query { viewer { zones(filter: {zoneTag_geq: $z}) { a } } }",
            Value::Null,
        );
        refused(
            "query { viewer { zones(filter: {zoneTag: $a $b}) { a } } }",
            Value::Null,
        );
        refused(
            "query { viewer { zones(filter: {zoneTag: [$a, $b]}) { a } } }",
            Value::Null,
        );
    }

    #[test]
    fn accounts_in_and_other_filters_are_refused() {
        refused(
            "query { viewer { accounts(filter: {accountTag_in: $a}) { x { y } } } }",
            json!({"a": ["a"]}),
        );
        refused(
            "query { viewer { accounts(filter: {accountTag: $a, other: 1}) { x { y } } } }",
            Value::Null,
        );
        refused(
            "query { viewer { accounts(filter: {}) { x } } }",
            Value::Null,
        );
        refused(
            "query { viewer { accounts(filter: {zoneTag: $a}) { x } } }",
            Value::Null,
        );
    }

    #[test]
    fn a_query_over_16_kib_is_refused() {
        let pad = " ".repeat(MAX_QUERY_BYTES);
        refused(&format!("{ONE}{pad}"), Value::Null);
        // Exactly the limit is still read.
        let pad = " ".repeat(MAX_QUERY_BYTES - ONE.len());
        assert_eq!(cost_of(&format!("{ONE}{pad}"), Value::Null), Ok(1));
    }

    #[test]
    fn more_than_one_operation_is_refused() {
        refused(&format!("{ONE} {ONE}"), Value::Null);
        refused(
            &format!("{ONE} query Other {{ viewer {{ x }} }}"),
            Value::Null,
        );
        refused(&format!("{ONE} {{ }}"), Value::Null);
        refused(&format!("{ONE} }}"), Value::Null);
    }

    #[test]
    fn a_mutation_a_subscription_and_a_fragment_are_refused() {
        for kind in ["mutation", "subscription", "fragment", "extend"] {
            refused(&ONE.replacen("query", kind, 1), Value::Null);
        }
        refused(&format!("{ONE} fragment F on T {{ a }}"), Value::Null);
    }

    #[test]
    fn a_spread_a_directive_and_an_alias_are_refused() {
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { ...F } } }",
            Value::Null,
        );
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { x { ... on T { y } } } } }",
            Value::Null,
        );
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { x @include(if: true) } } }",
            Value::Null,
        );
        refused(
            "query @cached { viewer { accounts(filter: {accountTag: $a}) { x } } }",
            Value::Null,
        );
        // On viewer, on a scope block, on a dataset node.
        refused(
            "query { v: viewer { accounts(filter: {accountTag: $a}) { x } } }",
            Value::Null,
        );
        refused(
            "query { viewer { a: accounts(filter: {accountTag: $a}) { x } } }",
            Value::Null,
        );
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { n: x { y } } } }",
            Value::Null,
        );
    }

    #[test]
    fn a_scope_block_without_a_filter_or_a_node_is_refused() {
        refused("query { viewer { accounts { x } } }", Value::Null);
        refused("query { viewer { accounts(limit: 1) { x } } }", Value::Null);
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { } } }",
            Value::Null,
        );
        refused("query { viewer { } }", Value::Null);
        // Two filters.
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}, filter: {accountTag: $b}) { x } } }",
            Value::Null,
        );
    }

    #[test]
    fn a_nested_scope_block_and_another_child_of_viewer_are_refused() {
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { zones(filter: {zoneTag: $z}) { x } } } }",
            Value::Null,
        );
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { accounts(filter: {accountTag: $a}) { x } } } }",
            Value::Null,
        );
        refused(
            "query { viewer { user { email } accounts(filter: {accountTag: $a}) { x } } }",
            Value::Null,
        );
        refused("query { other { x } }", Value::Null);
        refused(
            "query { viewer(a: 1) { accounts(filter: {accountTag: $a}) { x } } }",
            Value::Null,
        );
        refused(
            "query { viewer { accounts(filter: {accountTag: $a}) { x } } extra }",
            Value::Null,
        );
    }

    #[test]
    fn unbalanced_brackets_and_unterminated_strings_are_refused() {
        refused(&ONE[..ONE.len() - 1], Value::Null);
        refused(&format!("{ONE})"), Value::Null);
        refused(&ONE.replace("limit: 1", "limit: [1"), Value::Null);
        refused(&ONE.replace("limit: 1", "limit: (1"), Value::Null);
        refused(&ONE.replace("limit: 1", "limit: \"x"), Value::Null);
        refused(&ONE.replace("limit: 1", "limit: \"\"\"x"), Value::Null);
        refused(&ONE.replace("limit: 1", "limit: \"x\ny\""), Value::Null);
        refused(&ONE.replace("limit: 1", "limit: {a: 1)"), Value::Null);
        refused("", Value::Null);
        refused("query", Value::Null);
    }

    #[test]
    fn a_scope_word_inside_a_dataset_filter_changes_nothing() {
        let q = "query { viewer { accounts(filter: {accountTag: $a}) { d(filter: {accountTag: $b, zoneTag_in: $c, filter: 1}) { filter accounts zones } } } }";
        assert_eq!(cost_of(q, Value::Null), Ok(1));
    }

    #[test]
    fn strings_and_comments_hide_braces_and_hold_non_ascii() {
        let q = "# a comment with { and é and 日本\nquery { viewer { accounts(filter: {accountTag: $a}) { d(note: \"}}} é ( 日本\") { x } e(note: \"\"\"{ \\\"\"\" é \"\"\") { y } } } } # tail }";
        assert_eq!(cost_of(q, Value::Null), Ok(2));
        // Non-ASCII outside a string or comment is refused.
        refused(&ONE.replace("viewer", "viéwer"), Value::Null);
    }

    #[test]
    fn every_prefix_of_the_fixture_query_is_refused_without_a_panic() {
        for name in [
            "analytics_request.json",
            "r2_request.json",
            "zones_request.json",
        ] {
            let full = fixture(name);
            let query = full.query.clone();
            assert!(query_cost(&full).is_ok());
            for (end, _) in query.char_indices() {
                let prefix = req(&query[..end], full.variables.clone());
                assert!(query_cost(&prefix).is_err(), "prefix of {end} bytes");
            }
        }
    }

    #[test]
    fn every_prefix_of_a_non_ascii_query_returns_without_a_panic() {
        let q = "# é\nquery { viewer { accounts(filter: {accountTag: \"日本\"}) { d(n: \"é\") { x } } } }";
        assert_eq!(cost_of(q, Value::Null), Ok(1));
        for (end, _) in q.char_indices() {
            assert!(cost_of(&q[..end], Value::Null).is_err());
        }
    }

    #[test]
    fn the_budget_code_is_rate_limited_and_other_codes_stay_refused() {
        let budget = br#"{"data":null,"errors":[{"message":"m","extensions":{"code":"budget"}}]}"#;
        assert_eq!(
            parse_graphql_answer(budget),
            Err(SourceError::RateLimited { retry_after: None })
        );
        let other = br#"{"data":null,"errors":[{"message":"m","extensions":{"code":"authz"}}]}"#;
        assert_eq!(
            parse_graphql_answer(other),
            Err(SourceError::Refused(
                "graphql: 1 error(s), codes [authz]".into()
            ))
        );
    }
}
