//! The storage record and the Cloudflare client (P4-01).
//!
//! Everything runs over a scripted double of the `Wire` seam: no test opens a
//! connection, and no test sends a request the real wire would let through.
//! The fixtures are read through `CARGO_MANIFEST_DIR`.

use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request};
use http_body_util::Full;
use hub::sources::SourceError;
use hub::sources::cloudflare::{
    Cloudflare, GraphqlAnswer, GraphqlRequest, R2_BANDWIDTH, R2_OPERATIONS, R2_STORAGE,
    ZONE_REQUESTS, parse_graphql_answer, query_cost, r2_records, zone_records,
};
use hub::sources::cloudflare_http::{AnalyticsToken, HttpCloudflare, request};
use hub::sources::https::{
    CLOUDFLARE, CLOUDFLARE_GRAPHQL_URL, CLOUDFLARE_MAX_BODY, CLOUDFLARE_TOTAL_TIMEOUT,
    CloudflareWire, RawAnswer, Wire, read_capped_from, user_agent, with_timeout_from,
};
use hub::storage::{Egress, Period, Provider, StorageRecord};
use serde_json::{Value, json};
use tokio::sync::Barrier;

const T0: u64 = 1_700_000_000;
const TOKEN: &str = "cfat_PlantedAnalyticsTokenMarker0123456789";
const DAY: u64 = 86_400;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/cloudflare")
        .join(name)
}

fn fixture(name: &str) -> String {
    fs::read_to_string(fixture_path(name)).unwrap()
}

fn r2_request() -> GraphqlRequest {
    serde_json::from_str(&fixture("r2_request.json")).unwrap()
}

fn period() -> Period {
    Period::new(1_000, 2_000).unwrap()
}

// ---- the double ----

/// What the double answers with.
#[derive(Clone)]
enum Reply {
    Raw(u16, Vec<(&'static str, String)>, String),
    Error(SourceError),
}

impl Reply {
    fn make(&self) -> Result<RawAnswer, SourceError> {
        match self {
            Reply::Raw(status, headers, body) => {
                let mut map = HeaderMap::new();
                for (k, v) in headers {
                    map.insert(
                        HeaderName::from_bytes(k.as_bytes()).unwrap(),
                        HeaderValue::from_str(v).unwrap(),
                    );
                }
                Ok(RawAnswer {
                    status: *status,
                    headers: map,
                    body: body.as_bytes().to_vec(),
                })
            }
            Reply::Error(e) => Err(e.clone()),
        }
    }
}

fn status(code: u16) -> Reply {
    Reply::Raw(code, vec![], String::new())
}

fn good() -> Reply {
    Reply::Raw(200, vec![], fixture("r2_answer.json"))
}

fn limited_429() -> Reply {
    Reply::Raw(429, vec![], fixture("rate_limited.json"))
}

fn limited_429_after(value: &str) -> Reply {
    Reply::Raw(
        429,
        vec![("retry-after", value.into())],
        fixture("rate_limited.json"),
    )
}

fn budget_code() -> Reply {
    Reply::Raw(200, vec![], fixture("budget.json"))
}

/// What one request looked like.
#[derive(Clone)]
struct Seen {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

struct Script {
    queue: Mutex<VecDeque<Reply>>,
    otherwise: Mutex<Reply>,
    gate: Mutex<Option<Arc<Barrier>>>,
    seen: Mutex<Vec<Seen>>,
}

#[derive(Clone)]
struct Rec(Arc<Script>);

impl Rec {
    /// Answers with `reply` every time.
    fn always(reply: Reply) -> Self {
        Rec(Arc::new(Script {
            queue: Mutex::new(VecDeque::new()),
            otherwise: Mutex::new(reply),
            gate: Mutex::new(None),
            seen: Mutex::new(Vec::new()),
        }))
    }
    fn set(&self, reply: Reply) {
        *self.0.otherwise.lock().unwrap() = reply;
    }
    fn gate(&self, gate: Option<Arc<Barrier>>) {
        *self.0.gate.lock().unwrap() = gate;
    }
    fn seen(&self) -> Vec<Seen> {
        self.0.seen.lock().unwrap().clone()
    }
    fn sent(&self) -> usize {
        self.0.seen.lock().unwrap().len()
    }
}

impl Wire for Rec {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send {
        self.0.seen.lock().unwrap().push(Seen {
            method: request.method().clone(),
            uri: request.uri().to_string(),
            headers: request.headers().clone(),
            body: request.body().clone(),
        });
        let next = self.0.queue.lock().unwrap().pop_front();
        let reply = next.unwrap_or_else(|| self.0.otherwise.lock().unwrap().clone());
        let gate = self.0.gate.lock().unwrap().clone();
        async move {
            if let Some(gate) = gate {
                gate.wait().await;
            }
            reply.make()
        }
    }
}

// ---- the log ----

struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything logged by any test of this file, at TRACE. One global subscriber
/// is installed before the first test logs, so that no test races another for
/// the callsite's interest.
fn log_buffer() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Arc::new(Mutex::new(Vec::new()));
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Buf(writer.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
        log
    })
}

fn logged() -> String {
    String::from_utf8_lossy(&log_buffer().lock().unwrap()).into_owned()
}

fn token(text: &str) -> AnalyticsToken {
    AnalyticsToken::new(text).unwrap()
}

fn setup(reply: Reply) -> (HttpCloudflare<Rec>, Rec, Arc<AtomicU64>) {
    log_buffer();
    let rec = Rec::always(reply);
    let now = Arc::new(AtomicU64::new(T0));
    let clock = now.clone();
    let client = HttpCloudflare::with_wire(
        token(TOKEN),
        rec.clone(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    (client, rec, now)
}

fn text(e: &SourceError) -> String {
    format!("{e} {e:?}")
}

/// The wait of a `RateLimited` error, in seconds.
fn limited(result: Result<GraphqlAnswer, SourceError>) -> u64 {
    match result {
        Err(SourceError::RateLimited {
            retry_after: Some(wait),
        }) => wait.as_secs(),
        other => panic!("expected RateLimited with a wait, got {other:?}"),
    }
}

fn advance(now: &AtomicU64, secs: u64) {
    now.fetch_add(secs, Ordering::SeqCst);
}

// ---- box 1: the record shape and the mapping ----

fn record(
    bucket: &str,
    bytes: u64,
    objects: u64,
    operations: &[(&str, u64)],
    egress: (u64, u64),
) -> StorageRecord {
    StorageRecord {
        provider: Provider::R2,
        bucket: bucket.into(),
        bytes,
        objects,
        operations: operations
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect(),
        egress: Egress {
            download_bytes: egress.0,
            upload_bytes: egress.1,
        },
        period: period(),
    }
}

fn map(body: &str) -> Result<Vec<StorageRecord>, SourceError> {
    r2_records(&parse_graphql_answer(body.as_bytes()).unwrap(), period())
}

#[test]
fn the_r2_fixture_maps_to_one_record_for_each_bucket() {
    let records = map(&fixture("r2_answer.json")).unwrap();
    assert_eq!(
        records,
        vec![
            // Storage only: zeros for the rest.
            record("example-backups", 2_001_000_000, 40, &[], (0, 0)),
            // The largest of two storage rows, not their sum; requests and
            // bytes added up.
            record(
                "example-media",
                5_368_709_120,
                1200,
                &[
                    ("GetObject", 4500),
                    ("ListObjectsV2", 20),
                    ("PutObject", 300)
                ],
                (3_001_000_000, 200_500_000),
            ),
        ]
    );
    assert_eq!(records[1].operations_total(), 4820);
}

#[test]
fn the_older_analytics_fixture_maps_to_one_record_with_no_egress() {
    let records = map(&fixture("analytics.json")).unwrap();
    assert_eq!(
        records,
        vec![record(
            "example-bucket",
            5_368_709_120,
            1200,
            &[("GetObject", 4500), ("PutObject", 300)],
            (0, 0)
        )]
    );
    assert_eq!(records[0].period, period());
}

#[test]
fn the_mapping_reads_one_account_and_many_in_order() {
    let answer = GraphqlAnswer {
        data: json!({"viewer": {"accounts": [
            {R2_STORAGE: [{"dimensions": {"bucketName": "zzz-bucket"}, "max": {"objectCount": 1, "payloadSize": 2}}]},
            {R2_STORAGE: [{"dimensions": {"bucketName": "aaa-bucket"}, "max": {"objectCount": 3, "payloadSize": 4}}]}
        ]}}),
    };
    let records = r2_records(&answer, period()).unwrap();
    let names: Vec<_> = records.iter().map(|r| r.bucket.as_str()).collect();
    assert_eq!(names, ["aaa-bucket", "zzz-bucket"]);
    let empty = GraphqlAnswer {
        data: json!({"viewer": {"accounts": []}}),
    };
    assert!(r2_records(&empty, period()).unwrap().is_empty());
}

#[test]
fn additions_saturate() {
    let answer = rows(
        R2_BANDWIDTH,
        json!([
            {"dimensions": {"bucketName": "example-a"}, "sum": {"bytesDownload": u64::MAX, "bytesUpload": 1}},
            {"dimensions": {"bucketName": "example-a"}, "sum": {"bytesDownload": 5, "bytesUpload": u64::MAX}}
        ]),
    );
    let records = r2_records(&answer, period()).unwrap();
    assert_eq!(records[0].egress.download_bytes, u64::MAX);
    assert_eq!(records[0].egress.upload_bytes, u64::MAX);
    let answer = rows(
        R2_STORAGE,
        json!([{"dimensions": {"bucketName": "example-a"}, "max": {"objectCount": 1, "payloadSize": u64::MAX, "metadataSize": 9}}]),
    );
    assert_eq!(r2_records(&answer, period()).unwrap()[0].bytes, u64::MAX);
}

fn rows(dataset: &str, rows: Value) -> GraphqlAnswer {
    GraphqlAnswer {
        data: json!({"viewer": {"accounts": [{ dataset: rows }]}}),
    }
}

/// The text of the `Malformed` error for `rows`.
fn malformed(dataset: &str, rows_json: Value) -> String {
    match r2_records(&rows(dataset, rows_json), period()) {
        Err(SourceError::Malformed(why)) => why,
        other => panic!("expected Malformed, got {other:?}"),
    }
}

fn storage_row(bucket: Value, max: Value) -> Value {
    json!([{"dimensions": {"bucketName": bucket}, "max": max}])
}

fn ops_row(bucket: Value, action: Value, requests: Value) -> Value {
    json!([{"dimensions": {"bucketName": bucket, "actionType": action}, "sum": {"requests": requests}}])
}

fn bandwidth_row(bucket: Value, down: Value, up: Value) -> Value {
    json!([{"dimensions": {"bucketName": bucket}, "sum": {"bytesDownload": down, "bytesUpload": up}}])
}

const GOOD_MAX: fn() -> Value = || json!({"objectCount": 1, "payloadSize": 2});

#[test]
fn a_bad_bucket_name_is_malformed_in_every_dataset() {
    let long = "a".repeat(64);
    for name in [
        "ab",
        "Abcdef",
        "-abc",
        "abc-",
        "a_bcd",
        "eu_ab",
        "eu__abc",
        "EU_abc",
        "eu_abc_def",
        "_abc",
        "eu_",
        "abcdefghijklmnopq_abc",
        "eu_-abc",
        "a.bcd",
        "a bcd",
        "abcé",
        long.as_str(),
    ] {
        for (dataset, rows) in [
            (R2_STORAGE, storage_row(json!(name), GOOD_MAX())),
            (
                R2_OPERATIONS,
                ops_row(json!(name), json!("GetObject"), json!(1)),
            ),
            (R2_BANDWIDTH, bandwidth_row(json!(name), json!(1), json!(1))),
        ] {
            let why = malformed(dataset, rows);
            assert_eq!(
                why,
                format!("{dataset}: dimensions.bucketName is not a valid bucket name")
            );
            assert!(!why.contains(name) || name.len() <= 2, "{why}");
        }
    }
    // The edges of the rule are accepted.
    let ok = "a".repeat(63);
    // A jurisdiction prefix is part of the name.
    for name in [
        "abc",
        "a-c",
        "a1b",
        ok.as_str(),
        "eu_abc",
        "fedramp_my-bucket",
    ] {
        let answer = rows(R2_STORAGE, storage_row(json!(name), GOOD_MAX()));
        assert_eq!(r2_records(&answer, period()).unwrap()[0].bucket, name);
    }
}

#[test]
fn a_missing_bucket_name_is_malformed_but_an_empty_one_is_skipped() {
    let missing = json!([{"dimensions": {}, "max": GOOD_MAX()}]);
    assert_eq!(
        malformed(R2_STORAGE, missing),
        "r2StorageAdaptiveGroups: dimensions.bucketName is missing"
    );
    assert_eq!(
        malformed(R2_OPERATIONS, json!([{"sum": {"requests": 1}}])),
        "r2OperationsAdaptiveGroups: dimensions.bucketName is missing"
    );
    assert_eq!(
        malformed(R2_BANDWIDTH, bandwidth_row(json!(7), json!(1), json!(1))),
        "r2BandwidthUsageAdaptiveGroups: dimensions.bucketName is missing"
    );
    assert_eq!(
        malformed(R2_BANDWIDTH, bandwidth_row(Value::Null, json!(1), json!(1))),
        "r2BandwidthUsageAdaptiveGroups: dimensions.bucketName is missing"
    );
    // The empty name is a guess: a row for the account itself. Skipped in all
    // three datasets, even where its numbers would be wrong.
    for (dataset, rows) in [
        (
            R2_STORAGE,
            storage_row(json!(""), json!({"objectCount": -1})),
        ),
        (
            R2_OPERATIONS,
            ops_row(json!(""), json!("ListBuckets"), json!(5)),
        ),
        (R2_BANDWIDTH, bandwidth_row(json!(""), json!(1), json!(1))),
    ] {
        let answer = rows_for(dataset, rows);
        assert!(r2_records(&answer, period()).unwrap().is_empty());
    }
    // Next to a real bucket it leaves that bucket alone.
    let answer = rows(
        R2_OPERATIONS,
        json!([
            {"dimensions": {"bucketName": "", "actionType": "ListBuckets"}, "sum": {"requests": 5}},
            {"dimensions": {"bucketName": "example-a", "actionType": "GetObject"}, "sum": {"requests": 2}}
        ]),
    );
    let records = r2_records(&answer, period()).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].operations_total(), 2);
}

fn rows_for(dataset: &str, rows_json: Value) -> GraphqlAnswer {
    rows(dataset, rows_json)
}

#[test]
fn a_bad_action_type_is_malformed() {
    let long = "a".repeat(65);
    for action in [
        "",
        "Get Object",
        "Get/Object",
        "GetObjectÉ",
        "a.b",
        long.as_str(),
    ] {
        assert_eq!(
            malformed(
                R2_OPERATIONS,
                ops_row(json!("example-a"), json!(action), json!(1))
            ),
            "r2OperationsAdaptiveGroups: dimensions.actionType is not a valid action type"
        );
    }
    for missing in [Value::Null, json!(5)] {
        assert_eq!(
            malformed(
                R2_OPERATIONS,
                ops_row(json!("example-a"), missing, json!(1))
            ),
            "r2OperationsAdaptiveGroups: dimensions.actionType is missing"
        );
    }
    let ok = "a".repeat(64);
    for action in ["GetObject", "Put_Object-2", "x", ok.as_str()] {
        let answer = rows(
            R2_OPERATIONS,
            ops_row(json!("example-a"), json!(action), json!(1)),
        );
        let records = r2_records(&answer, period()).unwrap();
        assert!(records[0].operations.contains_key(action));
    }
}

#[test]
fn a_required_number_must_be_a_whole_non_negative_number() {
    for (dataset, label, make) in [
        (
            R2_STORAGE,
            "max.objectCount",
            (|v| {
                storage_row(
                    json!("example-a"),
                    json!({"objectCount": v, "payloadSize": 2}),
                )
            }) as fn(Value) -> Value,
        ),
        (R2_STORAGE, "max.payloadSize", |v| {
            storage_row(
                json!("example-a"),
                json!({"objectCount": 1, "payloadSize": v}),
            )
        }),
        (R2_OPERATIONS, "sum.requests", |v| {
            ops_row(json!("example-a"), json!("GetObject"), v)
        }),
        (R2_BANDWIDTH, "sum.bytesDownload", |v| {
            bandwidth_row(json!("example-a"), v, json!(1))
        }),
        (R2_BANDWIDTH, "sum.bytesUpload", |v| {
            bandwidth_row(json!("example-a"), json!(1), v)
        }),
    ] {
        for bad in [
            json!(-1),
            json!(1.5),
            json!(1.0),
            json!("MARKER7"),
            json!(true),
            json!([1]),
        ] {
            assert_eq!(
                malformed(dataset, make(bad)),
                format!("{dataset}: {label} is not a whole number")
            );
        }
        // Null is missing, and missing is an error.
        assert_eq!(
            malformed(dataset, make(Value::Null)),
            format!("{dataset}: {label} is missing")
        );
    }
    // A missing group at all.
    assert_eq!(
        malformed(
            R2_STORAGE,
            json!([{"dimensions": {"bucketName": "example-a"}}])
        ),
        "r2StorageAdaptiveGroups: max.objectCount is missing"
    );
}

#[test]
fn an_optional_number_may_be_null_or_absent_but_not_wrong() {
    for max in [
        json!({"objectCount": 1, "payloadSize": 2}),
        json!({"objectCount": 1, "payloadSize": 2, "metadataSize": null, "uploadCount": null}),
        json!({"objectCount": 1, "payloadSize": 2, "metadataSize": 3, "uploadCount": 4}),
    ] {
        let answer = rows(R2_STORAGE, storage_row(json!("example-a"), max));
        assert!(r2_records(&answer, period()).is_ok());
    }
    for (field, bad) in [
        ("metadataSize", json!(-1)),
        ("metadataSize", json!(0.5)),
        ("metadataSize", json!("MARKER7")),
        ("uploadCount", json!(-1)),
        ("uploadCount", json!("MARKER7")),
    ] {
        let mut max = json!({"objectCount": 1, "payloadSize": 2});
        max[field] = bad;
        assert_eq!(
            malformed(R2_STORAGE, storage_row(json!("example-a"), max)),
            format!("r2StorageAdaptiveGroups: max.{field} is not a whole number")
        );
    }
}

#[test]
fn a_malformed_text_never_holds_a_value_from_the_answer() {
    let marker = "PLANTEDMARKER";
    let cases = [
        storage_row(json!(format!("{marker}-bucket!")), GOOD_MAX()),
        storage_row(
            json!("example-a"),
            json!({"objectCount": marker, "payloadSize": 2}),
        ),
        storage_row(
            json!("example-a"),
            json!({"objectCount": 1, "payloadSize": 2, "metadataSize": marker}),
        ),
        storage_row(
            json!("example-a"),
            json!({"objectCount": 1, "payloadSize": 2, "uploadCount": marker}),
        ),
    ];
    for rows_json in cases {
        let why = malformed(R2_STORAGE, rows_json);
        assert!(!why.contains(marker), "{why}");
    }
    let ops = [
        ops_row(json!(format!("{marker}!")), json!("GetObject"), json!(1)),
        ops_row(json!("example-a"), json!(format!("{marker} !")), json!(1)),
        ops_row(json!("example-a"), json!("GetObject"), json!(marker)),
    ];
    for rows_json in ops {
        let why = malformed(R2_OPERATIONS, rows_json);
        assert!(!why.contains(marker), "{why}");
    }
    let bandwidth = [
        bandwidth_row(json!(format!("{marker}!")), json!(1), json!(1)),
        bandwidth_row(json!("example-a"), json!(marker), json!(1)),
        bandwidth_row(json!("example-a"), json!(1), json!(marker)),
    ];
    for rows_json in bandwidth {
        let why = malformed(R2_BANDWIDTH, rows_json);
        assert!(!why.contains(marker), "{why}");
    }
}

// ---- box 2: the request ----

#[test]
fn the_token_is_checked_without_echoing_it() {
    assert!(AnalyticsToken::new("  abc  ").is_ok());
    let long = "x".repeat(4097);
    for bad in ["", "   ", "has space", "tab\there", "éé", long.as_str()] {
        let why = AnalyticsToken::new(bad).unwrap_err();
        assert!(!why.contains(bad) || bad.is_empty());
        assert!(!why.contains("4097"), "no length: {why}");
    }
    assert!(AnalyticsToken::new(&"x".repeat(4096)).is_ok());
    assert_eq!(format!("{:?}", token(TOKEN)), "AnalyticsToken(<redacted>)");
}

#[tokio::test]
async fn one_call_sends_one_post_with_all_three_datasets() {
    log_buffer();
    let (client, rec, _) = setup(good());
    let answer = client.analytics(&r2_request()).await.unwrap();
    let seen = rec.seen();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert_eq!(s.method, Method::POST);
    assert_eq!(s.uri, CLOUDFLARE_GRAPHQL_URL);
    assert_eq!(s.uri, "https://api.cloudflare.com/client/v4/graphql");

    let mut names: Vec<_> = s.headers.keys().map(|k| k.as_str().to_string()).collect();
    names.sort();
    assert_eq!(
        names,
        ["accept", "authorization", "content-type", "user-agent"]
    );
    let auth = &s.headers["authorization"];
    assert!(auth.is_sensitive());
    assert_eq!(auth.to_str().unwrap(), format!("Bearer {TOKEN}"));
    assert_eq!(s.headers["content-type"], "application/json");
    assert_eq!(s.headers["accept"], "application/json");
    assert_eq!(s.headers["user-agent"].to_str().unwrap(), user_agent());
    assert!(user_agent().starts_with("ninja-admin-hub/"));

    // The body is the request and nothing else.
    let body: GraphqlRequest = serde_json::from_slice(&s.body).unwrap();
    assert_eq!(body, r2_request());
    assert_eq!(s.body, serde_json::to_vec(&r2_request()).unwrap());
    for dataset in [R2_STORAGE, R2_OPERATIONS, R2_BANDWIDTH] {
        assert!(body.query.contains(dataset));
    }
    // The token is in the header and nowhere else.
    assert!(!String::from_utf8_lossy(&s.body).contains(TOKEN));
    assert!(!s.uri.contains(TOKEN));

    // The rows are read back.
    assert_eq!(answer.rows(R2_STORAGE).len(), 3);
    assert_eq!(answer.rows(R2_OPERATIONS).len(), 4);
    assert_eq!(answer.rows(R2_BANDWIDTH).len(), 2);
}

#[tokio::test]
async fn each_status_maps_to_its_own_error_and_sends_once() {
    log_buffer();
    let cases: Vec<(Reply, SourceError)> = vec![
        (status(401), SourceError::Refused("HTTP 401".into())),
        (status(403), SourceError::Refused("HTTP 403".into())),
        (status(404), SourceError::Refused("HTTP 404".into())),
        (status(400), SourceError::Refused("HTTP 400".into())),
        (
            Reply::Raw(
                302,
                vec![("location", "https://example.com/x".into())],
                String::new(),
            ),
            SourceError::Refused("redirect not followed".into()),
        ),
        (
            status(301),
            SourceError::Refused("redirect not followed".into()),
        ),
        (status(500), SourceError::Unavailable("HTTP 500".into())),
        (status(503), SourceError::Unavailable("HTTP 503".into())),
        (status(204), SourceError::Unavailable("HTTP 204".into())),
        (
            Reply::Error(SourceError::Unavailable("cannot reach Cloudflare".into())),
            SourceError::Unavailable("cannot reach Cloudflare".into()),
        ),
        (
            Reply::Raw(
                200,
                vec![],
                r#"{"data":null,"errors":[{"message":"m","extensions":{"code":"authz"}}]}"#.into(),
            ),
            SourceError::Refused("graphql: 1 error(s), codes [authz]".into()),
        ),
    ];
    for (reply, expected) in cases {
        let (client, rec, _) = setup(reply);
        assert_eq!(client.analytics(&r2_request()).await.unwrap_err(), expected);
        assert_eq!(rec.sent(), 1);
        // None of them starts a pause: the next call goes out.
        assert_eq!(client.analytics(&r2_request()).await.unwrap_err(), expected);
        assert_eq!(rec.sent(), 2);
    }
}

#[tokio::test]
async fn a_200_that_is_not_json_is_malformed_with_a_position_only() {
    log_buffer();
    let (client, _, _) = setup(Reply::Raw(200, vec![], "PLANTEDMARKER not json".into()));
    let err = client.analytics(&r2_request()).await.unwrap_err();
    assert!(matches!(err, SourceError::Malformed(_)), "{err:?}");
    assert!(!text(&err).contains("PLANTEDMARKER"));
    assert!(text(&err).contains("line 1 column"));
}

#[tokio::test]
async fn a_query_whose_cost_cannot_be_counted_sends_nothing() {
    log_buffer();
    let (client, rec, _) = setup(good());
    for query in [
        "query { viewer { other { x } } }",
        "mutation { viewer { accounts(filter: {accountTag: $a}) { x } } }",
        "",
    ] {
        let request = GraphqlRequest {
            query: query.into(),
            variables: Value::Null,
        };
        assert_eq!(
            client.analytics(&request).await.unwrap_err(),
            SourceError::Refused("cannot count the query's cost".into())
        );
    }
    assert_eq!(rec.sent(), 0);
}

// ---- the planted secrets ----

const WORD: &str = "plantedqueryword";
const ACCOUNT: &str = "acct-planted-marker-7f3";
const MESSAGE: &str = "PlantedErrorMessageMarker";

#[tokio::test]
async fn no_error_debug_output_or_log_line_holds_the_token_or_anything_from_a_request_or_answer() {
    log_buffer();
    let (client, rec, now) = setup(good());
    let query = GraphqlRequest {
        query: format!(
            "query {WORD}($a: string!) {{ viewer {{ accounts(filter: {{accountTag: $a}}) {{ r2StorageAdaptiveGroups(limit: 1) {{ dimensions {{ bucketName }} }} }} }} }}"
        ),
        variables: json!({"a": ACCOUNT}),
    };
    let uncountable = GraphqlRequest {
        query: format!("query {WORD} {{ viewer {{ {WORD} {{ x }} }} }}"),
        variables: json!({"a": ACCOUNT}),
    };
    let message_body = format!(r#"{{"data":null,"errors":[{{"message":"{MESSAGE}"}}]}}"#);
    let budget_body = format!(
        r#"{{"data":null,"errors":[{{"message":"{MESSAGE}","extensions":{{"code":"budget"}}}}]}}"#
    );
    let authz_body = format!(
        r#"{{"data":null,"errors":[{{"message":"{MESSAGE}","extensions":{{"code":"authz"}}}}]}}"#
    );
    let replies = [
        good(),
        Reply::Raw(
            429,
            vec![("retry-after", MESSAGE.into())],
            message_body.clone(),
        ),
        Reply::Raw(503, vec![], message_body.clone()),
        Reply::Raw(401, vec![], message_body.clone()),
        Reply::Raw(
            302,
            vec![("location", format!("https://example.com/{MESSAGE}"))],
            String::new(),
        ),
        Reply::Raw(200, vec![], budget_body),
        Reply::Raw(200, vec![], authz_body),
        Reply::Raw(200, vec![], format!("{MESSAGE} not json")),
        Reply::Error(SourceError::Unavailable("cannot reach Cloudflare".into())),
    ];
    let mut shown = String::new();
    for reply in replies {
        rec.set(reply);
        // Far enough on that no earlier pause or spending is left.
        advance(&now, 2 * 3600);
        if let Err(e) = client.analytics(&query).await {
            shown.push_str(&text(&e));
        }
    }
    shown.push_str(&text(&client.analytics(&uncountable).await.unwrap_err()));
    // The token's own failure text and the types' Debug.
    shown.push_str(&format!("{:?} {:?}", token(TOKEN), client));
    let built = request(&token(TOKEN), &query).unwrap();
    shown.push_str(&format!("{built:?}"));
    shown.push_str(AnalyticsToken::new(&format!("{TOKEN} {TOKEN}")).unwrap_err());

    let log = logged();
    // A positive control: the back-off line is there, so an empty capture
    // cannot pass.
    assert!(log.contains("backing off"), "{log}");
    for marker in [TOKEN, MESSAGE, ACCOUNT, WORD] {
        assert!(!shown.contains(marker), "{marker} in the errors or Debug");
        assert!(!log.contains(marker), "{marker} in the log");
    }
    assert!(shown.contains("<redacted>"));
    assert!(rec.sent() >= 8);
}

// ---- the wire ----

#[tokio::test]
async fn the_cloudflare_wire_refuses_anything_but_its_one_post_without_connecting() {
    log_buffer();
    let wire = CloudflareWire::new();
    let cases = [
        (Method::GET, CLOUDFLARE_GRAPHQL_URL),
        (Method::PUT, CLOUDFLARE_GRAPHQL_URL),
        (Method::POST, "http://api.cloudflare.com/client/v4/graphql"),
        (
            Method::POST,
            "https://api.cloudflare.com.example.com/client/v4/graphql",
        ),
        (Method::POST, "https://example.com/client/v4/graphql"),
        (Method::POST, "https://API.CLOUDFLARE.COM/client/v4/graphql"),
        (Method::POST, "https://api.cloudflare.com/CLIENT/v4/graphql"),
        (Method::POST, "https://api.cloudflare.com/client/v4/other"),
        (
            Method::POST,
            "https://api.cloudflare.com/client/v4/graphql/",
        ),
        (
            Method::POST,
            "https://api.cloudflare.com:8443/client/v4/graphql",
        ),
        (
            Method::POST,
            "https://api.cloudflare.com:443/client/v4/graphql",
        ),
        (
            Method::POST,
            "https://api.cloudflare.com/client/v4/graphql?x=1",
        ),
        (
            Method::POST,
            "https://user@api.cloudflare.com/client/v4/graphql",
        ),
        (Method::POST, "/client/v4/graphql"),
    ];
    for (method, uri) in cases {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Vec::new())
            .unwrap();
        let err = wire.send(request).await.unwrap_err();
        assert_eq!(
            err,
            SourceError::Refused("the Cloudflare wire sends only its GraphQL POST".into())
        );
        assert!(!text(&err).contains("example"));
    }
}

/// The `http` crate lower-cases the scheme, so `HTTPS://` is the same URL, to
/// the same fixed host, as `https://`: the wire cannot see the difference, and
/// it does no harm. The host and the path keep their case and are refused.
#[test]
fn an_upper_case_scheme_is_the_same_url_after_parsing() {
    for url in [
        "HTTPS://api.cloudflare.com/client/v4/graphql",
        "Https://api.cloudflare.com/client/v4/graphql",
    ] {
        let uri: axum::http::Uri = url.parse().unwrap();
        assert_eq!(uri.to_string(), CLOUDFLARE_GRAPHQL_URL);
    }
}

#[tokio::test]
async fn the_cloudflare_peer_gives_its_own_fixed_text_and_limits() {
    log_buffer();
    let timed_out = with_timeout_from(
        CLOUDFLARE,
        Duration::from_millis(5),
        std::future::pending::<Result<(), SourceError>>(),
    )
    .await;
    assert_eq!(
        timed_out,
        Err(SourceError::Unavailable(
            "Cloudflare did not answer in time".into()
        ))
    );
    let body = Full::new(Bytes::from(vec![0u8; 11]));
    assert_eq!(
        read_capped_from(CLOUDFLARE, body, 10).await,
        Err(SourceError::Unavailable(
            "Cloudflare's answer is too large".into()
        ))
    );
    let body = Full::new(Bytes::from(vec![7u8; 10]));
    assert_eq!(
        read_capped_from(CLOUDFLARE, body, 10).await,
        Ok(vec![7u8; 10])
    );
    assert_eq!(CLOUDFLARE_TOTAL_TIMEOUT, Duration::from_secs(30));
    assert_eq!(CLOUDFLARE_MAX_BODY, 2 * 1024 * 1024);
}

// ---- box 3: the budget and the back-off ----

#[tokio::test]
async fn the_budget_allows_33_queries_of_cost_3_and_refuses_the_34th_without_sending() {
    log_buffer();
    let (client, rec, now) = setup(good());
    for _ in 0..33 {
        client.analytics(&r2_request()).await.unwrap();
    }
    assert_eq!(rec.sent(), 33);
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    assert_eq!(rec.sent(), 33);
    advance(&now, 299);
    assert_eq!(limited(client.analytics(&r2_request()).await), 1);
    assert_eq!(rec.sent(), 33);
    advance(&now, 1);
    client.analytics(&r2_request()).await.unwrap();
    assert_eq!(rec.sent(), 34);
}

#[tokio::test]
async fn the_wait_is_until_enough_cost_has_left_the_window() {
    log_buffer();
    let (client, rec, now) = setup(good());
    client.analytics(&r2_request()).await.unwrap();
    advance(&now, 100);
    for _ in 0..32 {
        client.analytics(&r2_request()).await.unwrap();
    }
    // 99 spent; the first 3 leave 200 seconds from now.
    assert_eq!(limited(client.analytics(&r2_request()).await), 200);
    assert_eq!(rec.sent(), 33);
    advance(&now, 200);
    client.analytics(&r2_request()).await.unwrap();
    assert_eq!(rec.sent(), 34);
}

#[tokio::test]
async fn a_query_costing_more_than_the_whole_budget_is_refused_without_sending() {
    log_buffer();
    let (client, rec, _) = setup(good());
    let zones: Vec<String> = (0..10).map(|n| format!("zone{n}")).collect();
    let request = GraphqlRequest {
        query: "query { viewer { zones(filter: {zoneTag_in: $z}) { a b c d e f g h i j k } } }"
            .into(),
        variables: json!({"z": zones}),
    };
    assert_eq!(
        client.analytics(&request).await.unwrap_err(),
        SourceError::Refused("the query costs more than the budget".into())
    );
    assert_eq!(rec.sent(), 0);
}

#[tokio::test]
async fn a_429_pauses_for_300_600_1200_2400_then_3600_and_never_retries() {
    log_buffer();
    let (client, rec, now) = setup(limited_429());
    let mut sent = 0;
    for pause in [300, 600, 1200, 2400, 3600, 3600] {
        assert_eq!(limited(client.analytics(&r2_request()).await), pause);
        sent += 1;
        assert_eq!(rec.sent(), sent, "one request for each call");
        // Inside the pause nothing is sent.
        assert_eq!(limited(client.analytics(&r2_request()).await), pause);
        advance(&now, pause - 1);
        assert_eq!(limited(client.analytics(&r2_request()).await), 1);
        assert_eq!(rec.sent(), sent);
        advance(&now, 1);
    }
}

#[tokio::test]
async fn a_good_answer_sets_the_pause_back_to_300() {
    log_buffer();
    let (client, rec, now) = setup(limited_429());
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    advance(&now, 300);
    assert_eq!(limited(client.analytics(&r2_request()).await), 600);
    advance(&now, 600);
    rec.set(good());
    client.analytics(&r2_request()).await.unwrap();
    rec.set(limited_429());
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
}

#[tokio::test]
async fn the_budget_code_backs_off_the_same_way() {
    log_buffer();
    let (client, rec, now) = setup(budget_code());
    for (n, pause) in [300, 600, 1200].into_iter().enumerate() {
        assert_eq!(limited(client.analytics(&r2_request()).await), pause);
        assert_eq!(rec.sent(), n + 1);
        assert_eq!(limited(client.analytics(&r2_request()).await), pause);
        assert_eq!(rec.sent(), n + 1);
        advance(&now, pause);
    }
    rec.set(good());
    client.analytics(&r2_request()).await.unwrap();
    rec.set(budget_code());
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
}

#[tokio::test]
async fn only_a_clean_200_resets_the_count() {
    log_buffer();
    let (client, rec, now) = setup(limited_429());
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    advance(&now, 300);
    let not_good = [
        Reply::Raw(
            200,
            vec![],
            r#"{"data":null,"errors":[{"message":"m","extensions":{"code":"authz"}}]}"#.into(),
        ),
        status(401),
        status(404),
        status(503),
        status(302),
        Reply::Error(SourceError::Unavailable("cannot reach Cloudflare".into())),
        Reply::Raw(200, vec![], "not json".into()),
    ];
    for reply in not_good {
        rec.set(reply);
        assert!(client.analytics(&r2_request()).await.is_err());
    }
    // The count is still 1, so the next refusal is the second.
    rec.set(limited_429());
    assert_eq!(limited(client.analytics(&r2_request()).await), 600);
}

#[tokio::test]
async fn a_503_is_unavailable_and_starts_no_pause() {
    log_buffer();
    let (client, rec, _) = setup(status(503));
    for n in 1..=5 {
        assert_eq!(
            client.analytics(&r2_request()).await.unwrap_err(),
            SourceError::Unavailable("HTTP 503".into())
        );
        assert_eq!(rec.sent(), n);
    }
}

#[tokio::test]
async fn a_hundred_refusals_in_a_row_still_pause_3600_seconds() {
    log_buffer();
    let (client, rec, now) = setup(limited_429());
    let mut last = 0;
    for _ in 0..100 {
        last = limited(client.analytics(&r2_request()).await);
        advance(&now, last);
    }
    assert_eq!(last, 3600);
    assert_eq!(rec.sent(), 100);
    assert_eq!(limited(client.analytics(&r2_request()).await), 3600);
}

#[tokio::test]
async fn retry_after_can_lengthen_a_pause_up_to_3600_and_never_shorten_it() {
    log_buffer();
    // (header, the seconds it asks for once capped; 0 when it is ignored)
    let cases = [
        ("1000", 1000),
        ("10", 10),
        ("3600", 3600),
        ("99999", 3600),
        ("99999999999999999999999999999999", 3600),
        ("0", 0),
        ("soon", 0),
        ("12s", 0),
        ("-5", 0),
        ("1e3", 0),
        ("1.5", 0),
        (" 1000", 0),
        ("", 0),
    ];
    for (header, asked) in cases {
        let (client, rec, now) = setup(limited_429_after(header));
        let first = 300u64.max(asked);
        assert_eq!(
            limited(client.analytics(&r2_request()).await),
            first,
            "{header:?}"
        );
        assert_eq!(limited(client.analytics(&r2_request()).await), first);
        assert_eq!(rec.sent(), 1);
        advance(&now, first);
        // The client's own second step is 600; the header can only raise it.
        let second = 600u64.max(asked);
        assert_eq!(
            limited(client.analytics(&r2_request()).await),
            second,
            "{header:?}"
        );
    }
}

#[tokio::test]
async fn the_retry_after_text_is_never_logged() {
    log_buffer();
    let (client, _, _) = setup(limited_429_after("424242"));
    assert_eq!(limited(client.analytics(&r2_request()).await), 3600);
    assert!(logged().contains("pause_secs=3600"));
}

#[tokio::test]
async fn a_clock_that_goes_back_a_day_cannot_stretch_a_pause() {
    log_buffer();
    let (client, rec, now) = setup(limited_429());
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    now.store(T0 - DAY, Ordering::SeqCst);
    // The pause ends no later than its own length after the clock's reading.
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    assert_eq!(rec.sent(), 1);
    advance(&now, 299);
    assert_eq!(limited(client.analytics(&r2_request()).await), 1);
    advance(&now, 1);
    rec.set(good());
    client.analytics(&r2_request()).await.unwrap();
    assert_eq!(rec.sent(), 2);
}

#[tokio::test]
async fn a_clock_that_goes_forward_a_day_ends_the_pause_and_empties_the_window() {
    log_buffer();
    let (client, rec, now) = setup(limited_429());
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    rec.set(good());
    advance(&now, DAY);
    for _ in 0..33 {
        client.analytics(&r2_request()).await.unwrap();
    }
    assert_eq!(rec.sent(), 34);
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    advance(&now, DAY);
    client.analytics(&r2_request()).await.unwrap();
    assert_eq!(rec.sent(), 35);
}

#[tokio::test]
async fn spending_stamped_later_than_now_counts_as_spent_now() {
    log_buffer();
    let (client, rec, now) = setup(good());
    advance(&now, 1000);
    for _ in 0..33 {
        client.analytics(&r2_request()).await.unwrap();
    }
    now.store(T0, Ordering::SeqCst);
    assert_eq!(limited(client.analytics(&r2_request()).await), 300);
    assert_eq!(rec.sent(), 33);
    advance(&now, 300);
    client.analytics(&r2_request()).await.unwrap();
    assert_eq!(rec.sent(), 34);
}

#[tokio::test]
async fn two_refusals_in_flight_count_once() {
    log_buffer();
    let (client, rec, now) = setup(limited_429());
    rec.gate(Some(Arc::new(Barrier::new(2))));
    let request = r2_request();
    let (a, b) = tokio::join!(client.analytics(&request), client.analytics(&request));
    assert_eq!(rec.sent(), 2);
    assert_eq!(limited(a), 300);
    assert_eq!(limited(b), 300);
    // The second refusal did not lengthen the pause or count again.
    rec.gate(None);
    assert_eq!(limited(client.analytics(&request).await), 300);
    advance(&now, 300);
    assert_eq!(limited(client.analytics(&request).await), 600);
}

// ---- the zone dataset (P4-03) ----
//
// The request and answer fixtures are hand-written; no real answer was seen.

fn zone_ids() -> Vec<String> {
    vec!["a".repeat(32), "b".repeat(32), "c".repeat(32)]
}

fn zones_of(
    body: &str,
    asked: &[String],
) -> Result<(Vec<hub::traffic::TrafficRecord>, usize), SourceError> {
    zone_records(
        &parse_graphql_answer(body.as_bytes()).unwrap(),
        asked,
        period(),
    )
}

fn zone_answer(zones: Value) -> String {
    json!({"data": {"viewer": {"zones": zones}}}).to_string()
}

#[test]
fn the_zones_fixture_maps_to_one_record_for_each_zone_in_the_answer() {
    let (records, missing) = zones_of(&fixture("zones_answer.json"), &zone_ids()).unwrap();
    assert_eq!(missing, 1);
    assert_eq!(records.len(), 2);
    let a = &records[0];
    assert_eq!(a.zone, "a".repeat(32));
    assert_eq!((a.requests, a.bytes), (1000, 5_242_880));
    let s = a.statuses;
    // 200; 301; 404 and 499; 503; and the status 0.
    assert_eq!(
        (s.c1xx, s.c2xx, s.c3xx, s.c4xx, s.c5xx, s.other),
        (0, 900, 50, 35, 14, 1)
    );
    assert_eq!(a.period, period());
    // A zone with no rows is a record of zeros.
    let b = &records[1];
    assert_eq!(b.zone, "b".repeat(32));
    assert_eq!(
        (b.requests, b.bytes, b.statuses),
        (0, 0, Default::default())
    );
}

#[test]
fn rows_are_added_up_and_a_missing_status_map_is_empty() {
    let z = "a".repeat(32);
    let rows = json!([{"zoneTag": z, "httpRequests1hGroups": [
        {"sum": {"requests": 3, "bytes": 30, "responseStatusMap": null}},
        {"sum": {"requests": 4, "bytes": 40}},
        {"sum": {"requests": 5, "bytes": 50, "responseStatusMap": [
            {"edgeResponseStatus": 520, "requests": 2},
            {"edgeResponseStatus": 100, "requests": 1},
            {"edgeResponseStatus": 600, "requests": 7},
        ]}},
    ]}]);
    let (records, missing) = zones_of(&zone_answer(rows), std::slice::from_ref(&z)).unwrap();
    assert_eq!(missing, 0);
    let r = &records[0];
    assert_eq!((r.requests, r.bytes), (12, 120));
    assert_eq!(
        (r.statuses.c5xx, r.statuses.c1xx, r.statuses.other),
        (2, 1, 7)
    );
    // No zones at all is a good answer, and every asked zone is missing.
    let (records, missing) = zones_of(&zone_answer(json!([])), &zone_ids()).unwrap();
    assert_eq!((records.len(), missing), (0, 3));
}

#[test]
fn a_groups_key_that_is_not_a_list_is_malformed_and_a_missing_one_is_zeros() {
    let z = "a".repeat(32);
    for bad in [json!(null), json!({}), json!(5), json!("x")] {
        let case = json!([{"zoneTag": z, "httpRequests1hGroups": bad}]);
        let err = zones_of(&zone_answer(case), std::slice::from_ref(&z)).unwrap_err();
        let SourceError::Malformed(text) = err else {
            panic!("not malformed: {bad}");
        };
        assert!(text.starts_with(ZONE_REQUESTS), "{text}");
        assert!(!text.contains(z.as_str()), "{text}");
    }
    let case = json!([{"zoneTag": z}]);
    let (records, missing) = zones_of(&zone_answer(case), std::slice::from_ref(&z)).unwrap();
    assert_eq!(missing, 0);
    assert_eq!(
        (records[0].requests, records[0].bytes, records[0].statuses),
        (0, 0, Default::default())
    );
}

#[test]
fn a_bad_zone_answer_is_malformed_and_the_text_holds_no_value_or_id() {
    let z = "a".repeat(32);
    let other = "d".repeat(32);
    let group = |sum: Value| json!([{"zoneTag": z, "httpRequests1hGroups": [{"sum": sum}]}]);
    let cases = [
        group(json!({"bytes": 1})),
        group(json!({"requests": 1})),
        group(json!({"requests": "SECRETVALUE", "bytes": 1})),
        group(json!({"requests": 1.5, "bytes": 1})),
        group(json!({"requests": -1, "bytes": 1})),
        group(json!({"requests": 1, "bytes": 1, "responseStatusMap": "SECRETVALUE"})),
        group(json!({"requests": 1, "bytes": 1, "responseStatusMap": [{"requests": 1}]})),
        group(
            json!({"requests": 1, "bytes": 1, "responseStatusMap": [{"edgeResponseStatus": "SECRETVALUE", "requests": 1}]}),
        ),
        group(
            json!({"requests": 1, "bytes": 1, "responseStatusMap": [{"edgeResponseStatus": 200}]}),
        ),
        // A tag that was not asked, is not a string, is not a zone id, or repeats.
        json!([{"zoneTag": other, "httpRequests1hGroups": []}]),
        json!([{"httpRequests1hGroups": []}]),
        json!([{"zoneTag": 5, "httpRequests1hGroups": []}]),
        json!([{"zoneTag": "SECRETVALUE", "httpRequests1hGroups": []}]),
        json!([{"zoneTag": "A".repeat(32), "httpRequests1hGroups": []}]),
        json!([{"zoneTag": z, "httpRequests1hGroups": []}, {"zoneTag": z, "httpRequests1hGroups": []}]),
    ];
    for case in cases {
        let err = zones_of(&zone_answer(case.clone()), std::slice::from_ref(&z)).unwrap_err();
        let SourceError::Malformed(text) = err else {
            panic!("not malformed: {case}");
        };
        assert!(text.starts_with(ZONE_REQUESTS), "{text}");
        for secret in ["SECRETVALUE", z.as_str(), other.as_str()] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}

#[test]
fn the_zones_request_costs_two_for_each_zone_and_eleven_zones_are_refused() {
    let req: GraphqlRequest = serde_json::from_str(&fixture("zones_request.json")).unwrap();
    assert_eq!(query_cost(&req), Ok(6));
    for (n, cost) in [(1usize, 2u32), (2, 4), (10, 20)] {
        let mut r = req.clone();
        r.variables["zoneTags"] = json!((0..n).map(|i| format!("{i:032x}")).collect::<Vec<_>>());
        assert_eq!(query_cost(&r), Ok(cost), "{n} zones");
    }
    let mut r = req;
    r.variables["zoneTags"] = json!((0..11).map(|i| format!("{i:032x}")).collect::<Vec<_>>());
    assert!(query_cost(&r).is_err());
}
