//! The Cloudflare R2 collector (P4-02): its three boxes, over a scripted
//! `Cloudflare` double, or over `HttpCloudflare` with a counting wire. Nothing
//! here starts the real collector, and nothing touches the network.
//!
//! Every test takes one lock and reads the global log buffer from its own
//! start, so a count of log lines is exact. Ids and tokens are put together at
//! run time, so no run of 32 hex characters stands in this file.

mod common;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use axum::http::{HeaderMap, Request};
use hub::collectors::cloudflare::{
    BANDWIDTH_LIMIT, CATCH_UP_HOURS, CloudflareCollector, INTERVAL, Intervals, KEY,
    OPERATIONS_LIMIT, QUERY, SOURCE, STORAGE_LIMIT, hour_text,
};
use hub::config::Config;
use hub::db::Db;
use hub::secrets::{CLOUDFLARE_TOKEN_VAR, Secrets};
use hub::sources::SourceError;
use hub::sources::cloudflare::{Cloudflare, GraphqlAnswer, GraphqlRequest, query_cost, r2_records};
use hub::sources::cloudflare_http::{AnalyticsToken, BUDGET_QUERIES, HttpCloudflare};
use hub::sources::https::{RawAnswer, Wire};
use hub::storage::{
    DAY_MS, Egress, HOUR_MS, MAX_OPERATION_TYPES, NEXT_HOUR_KEY, Period, Provider, StorageRecord,
    day_start, rollup_rows, write_hour,
};
use hub::stream::{self, is_stale};
use serde_json::{Value, json};

/// 10:00 UTC on some day.
const H0: u64 = 1_800_000_000_000 - 1_800_000_000_000 % DAY_MS + 10 * HOUR_MS;
/// Half past ten: the newest whole hour is 09:00.
const NOW: u64 = H0 + 30 * 60_000;
/// The newest whole hour at `NOW`.
const L: u64 = H0 - HOUR_MS;

fn account() -> String {
    "ab12".repeat(8)
}

fn token_text() -> String {
    format!("cfat_{}", "PlantedTok".repeat(3))
}

// ---- the log, and the lock ----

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

/// One global subscriber at TRACE, installed before anything can log.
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

static SERIAL: Mutex<()> = Mutex::new(());

struct Begun {
    _lock: MutexGuard<'static, ()>,
    start: usize,
}

impl Begun {
    /// What was logged since this test began.
    fn log(&self) -> String {
        let log = log_buffer().lock().unwrap();
        String::from_utf8_lossy(&log[self.start..]).into_owned()
    }
}

fn begin() -> Begun {
    log_buffer();
    let lock = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let start = log_buffer().lock().unwrap().len();
    Begun { _lock: lock, start }
}

fn run<F: Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

// ---- the double ----

type Reply = Result<GraphqlAnswer, SourceError>;

struct Inner {
    queue: Mutex<VecDeque<Reply>>,
    otherwise: Mutex<Reply>,
    seen: Mutex<Vec<GraphqlRequest>>,
}

#[derive(Clone)]
struct Fake(Arc<Inner>);

impl Fake {
    fn always(reply: Reply) -> Fake {
        Fake(Arc::new(Inner {
            queue: Mutex::new(VecDeque::new()),
            otherwise: Mutex::new(reply),
            seen: Mutex::new(Vec::new()),
        }))
    }
    fn good() -> Fake {
        Fake::always(Ok(good_answer()))
    }
    fn set(&self, reply: Reply) {
        *self.0.otherwise.lock().unwrap() = reply;
    }
    fn push(&self, reply: Reply) {
        self.0.queue.lock().unwrap().push_back(reply);
    }
    fn seen(&self) -> Vec<GraphqlRequest> {
        self.0.seen.lock().unwrap().clone()
    }
}

impl Cloudflare for Fake {
    async fn analytics(&self, request: &GraphqlRequest) -> Reply {
        self.0.seen.lock().unwrap().push(request.clone());
        let next = self.0.queue.lock().unwrap().pop_front();
        next.unwrap_or_else(|| self.0.otherwise.lock().unwrap().clone())
    }
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/cloudflare")
            .join(name),
    )
    .unwrap()
}

fn good_answer() -> GraphqlAnswer {
    let value: Value = serde_json::from_str(&fixture("r2_answer.json")).unwrap();
    GraphqlAnswer {
        data: value["data"].clone(),
    }
}

fn answer_of(storage: Value, operations: Value, bandwidth: Value) -> GraphqlAnswer {
    GraphqlAnswer {
        data: json!({"viewer": {"accounts": [{
            "r2StorageAdaptiveGroups": storage,
            "r2OperationsAdaptiveGroups": operations,
            "r2BandwidthUsageAdaptiveGroups": bandwidth,
        }]}}),
    }
}

fn db_path(name: &str) -> std::path::PathBuf {
    common::test_dir(name).join("hub.sqlite3")
}

fn collector(name: &str, fake: &Fake) -> (CloudflareCollector<Fake>, Db) {
    let db = Db::open(&db_path(name)).unwrap();
    (
        CloudflareCollector::new(fake.clone(), db.clone(), account()),
        db,
    )
}

fn snapshot(db: &Db) -> hub::db::Snapshot {
    db.snapshot(SOURCE, KEY).unwrap().unwrap()
}

fn body(db: &Db) -> Value {
    serde_json::from_str(&snapshot(db).body.unwrap()).unwrap()
}

fn marker(db: &Db) -> Option<String> {
    db.meta(NEXT_HOUR_KEY).unwrap()
}

/// The `from` hour of a request, as a text.
fn from_of(r: &GraphqlRequest) -> String {
    r.variables["from"].as_str().unwrap().to_string()
}

// ---- box 1: reading, one request a pass, inside the budget ----

#[test]
fn one_pass_stores_hour_rows_and_a_snapshot_equal_to_the_records() {
    let g = begin();
    let fake = Fake::good();
    let (mut c, db) = collector("cfc_one_pass", &fake);
    run(c.pass(NOW));
    let records = r2_records(&good_answer(), Period::new(L, L + HOUR_MS).unwrap()).unwrap();
    assert!(records.len() >= 2);
    let rows = rollup_rows(&db, Provider::R2, "hour", L).unwrap();
    assert_eq!(rows.len(), records.len());
    for (row, rec) in rows.iter().zip(&records) {
        assert_eq!(row.bucket, rec.bucket);
        assert_eq!(row.bytes, Some(rec.bytes as i64));
        assert_eq!(row.objects, Some(rec.objects as i64));
        assert_eq!(row.operations, rec.operations);
        assert_eq!(row.download_bytes, rec.egress.download_bytes as i64);
        assert_eq!(row.upload_bytes, rec.egress.upload_bytes as i64);
        assert_eq!((row.start_ms, row.end_ms), (L as i64, (L + HOUR_MS) as i64));
    }
    assert_eq!(
        rollup_rows(&db, Provider::R2, "day", day_start(L))
            .unwrap()
            .len(),
        rows.len()
    );
    let snap = snapshot(&db);
    assert_eq!(snap.error, None);
    assert_eq!(snap.fetched_at_ms, Some(NOW as i64));
    let b = body(&db);
    assert_eq!(b["provider"], "r2");
    assert_eq!(b["start_ms"], L);
    assert_eq!(b["end_ms"], L + HOUR_MS);
    let buckets = b["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), records.len());
    for (item, rec) in buckets.iter().zip(&records) {
        assert_eq!(item["bucket"], rec.bucket.as_str());
        assert_eq!(item["bytes"], rec.bytes);
        assert_eq!(item["objects"], rec.objects);
        assert_eq!(item["operations_total"], rec.operations_total());
        assert_eq!(item["download_bytes"], rec.egress.download_bytes);
        assert_eq!(item["upload_bytes"], rec.egress.upload_bytes);
    }
    assert!(!g.log().contains(&account()));
}

#[test]
fn each_pass_sends_exactly_one_request_of_the_fixture_query_and_three_variables() {
    let _g = begin();
    let fixture_request: GraphqlRequest =
        serde_json::from_str(&fixture("r2_request.json")).unwrap();
    assert_eq!(QUERY, fixture_request.query);
    let fake = Fake::good();
    let (mut c, _db) = collector("cfc_request", &fake);
    for _ in 0..3 {
        run(c.pass(NOW));
    }
    let seen = fake.seen();
    assert_eq!(seen.len(), 3);
    for r in &seen {
        assert_eq!(r.query, fixture_request.query);
        for dataset in [
            "r2StorageAdaptiveGroups",
            "r2OperationsAdaptiveGroups",
            "r2BandwidthUsageAdaptiveGroups",
        ] {
            assert!(r.query.contains(dataset));
        }
        let vars = r.variables.as_object().unwrap();
        let names: BTreeSet<&str> = vars.keys().map(String::as_str).collect();
        assert_eq!(names, BTreeSet::from(["accountTag", "from", "to"]));
        assert_eq!(vars["accountTag"], account().as_str());
        assert_eq!(query_cost(r), Ok(3));
    }
    assert_eq!(from_of(&seen[0]), hour_text(L).unwrap());
    assert_eq!(
        seen[0].variables["to"],
        hour_text(L + HOUR_MS).unwrap().as_str()
    );
}

#[test]
fn the_limits_are_those_of_the_query() {
    assert!(QUERY.contains(&format!("r2StorageAdaptiveGroups(limit: {STORAGE_LIMIT},")));
    assert!(QUERY.contains(&format!(
        "r2OperationsAdaptiveGroups(limit: {OPERATIONS_LIMIT},"
    )));
    assert!(QUERY.contains(&format!(
        "r2BandwidthUsageAdaptiveGroups(limit: {BANDWIDTH_LIMIT},"
    )));
}

/// A wire that counts what it is sent and answers with one fixed status.
#[derive(Clone)]
struct CountWire {
    sent: Arc<AtomicU64>,
    status: Arc<AtomicU64>,
}

impl Wire for CountWire {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send {
        self.sent.fetch_add(1, Ordering::SeqCst);
        let status = self.status.load(Ordering::SeqCst) as u16;
        let body = if status == 200 {
            fixture("r2_answer.json").into_bytes()
        } else {
            Vec::new()
        };
        assert!(request.headers().get("authorization").is_some());
        async move {
            Ok(RawAnswer {
                status,
                headers: HeaderMap::new(),
                body,
            })
        }
    }
}

#[test]
fn over_the_client_every_pass_of_three_hours_sends_one_request_and_none_is_refused() {
    let g = begin();
    let wire = CountWire {
        sent: Arc::new(AtomicU64::new(0)),
        status: Arc::new(AtomicU64::new(200)),
    };
    let secs = Arc::new(AtomicU64::new(NOW / 1000));
    let clock = secs.clone();
    let client = HttpCloudflare::with_wire(
        AnalyticsToken::new(&token_text()).unwrap(),
        wire.clone(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    let db = Db::open(&db_path("cfc_budget")).unwrap();
    let mut c = CloudflareCollector::new(client, db.clone(), account());
    let step = INTERVAL.as_millis() as u64;
    let passes = 3 * HOUR_MS / step;
    for n in 0..passes {
        let now = NOW + n * step;
        secs.store(now / 1000, Ordering::SeqCst);
        run(c.pass(now));
        assert_eq!(wire.sent.load(Ordering::SeqCst), n + 1);
        assert_eq!(snapshot(&db).error, None, "pass {n}");
    }
    // A pass costs 3 and a window of 300 seconds holds at most this many.
    let per_window = 300 / INTERVAL.as_secs() + 1;
    assert!(3 * per_window <= u64::from(BUDGET_QUERIES));
    assert!(!g.log().contains(&token_text()));
    assert!(!g.log().contains(&account()));
}

fn config_for(name: &str, with_table: bool) -> Config {
    let mut text = common::config_text(&db_path(name));
    if with_table {
        text.push_str(&format!("\n[cloudflare]\naccount_id = \"{}\"\n", account()));
    }
    Config::parse(&text, "t.toml").unwrap()
}

fn secrets_with(token: bool) -> Secrets {
    Secrets::from_lookup(|k| (token && k == CLOUDFLARE_TOKEN_VAR).then(token_text)).unwrap()
}

#[test]
fn startup_builds_the_collector_only_with_both_the_table_and_the_token() {
    let g = begin();
    for (table, token, runs) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, true, true),
    ] {
        let name = format!("cfc_startup_{table}_{token}");
        let config = config_for(&name, table);
        // Rows from an earlier run: the snapshot of a collector that is off
        // goes, the rollups stay.
        {
            let db = Db::open(&db_path(&name)).unwrap();
            db.put_snapshot(SOURCE, KEY, "{}", 1).unwrap();
            write_hour(
                &db,
                Provider::R2,
                L,
                &[rec("abc", L)],
                &BTreeSet::new(),
                NOW,
                L,
            )
            .unwrap();
        }
        let hub = hub::startup_with(
            &config,
            &secrets_with(token),
            common::TestClock::new(NOW),
            common::FakeRandom::new(),
        )
        .map_err(|e| e.to_string())
        .unwrap();
        assert_eq!(hub.runs_cloudflare(), runs, "{table} {token}");
        assert_eq!(hub.db.snapshot(SOURCE, KEY).unwrap().is_some(), runs);
        assert_eq!(
            rollup_rows(&hub.db, Provider::R2, "hour", L).unwrap().len(),
            1
        );
    }
    let log = g.log();
    assert_eq!(count(&log, "the Cloudflare collector runs"), 1);
    assert!(log.contains(&format!("{CLOUDFLARE_TOKEN_VAR} is not set")));
    assert!(log.contains("[cloudflare] is not set"));
    assert!(!log.contains(&token_text()));
    assert!(!log.contains(&account()));
}

// ---- box 2: rollups, retention, no object listing ----

fn rec(bucket: &str, hour: u64) -> StorageRecord {
    StorageRecord {
        provider: Provider::R2,
        bucket: bucket.into(),
        bytes: 0,
        objects: 0,
        operations: BTreeMap::new(),
        egress: Egress::default(),
        period: Period::new(hour, hour + HOUR_MS).unwrap(),
    }
}

fn full(
    bucket: &str,
    hour: u64,
    bytes: u64,
    objects: u64,
    ops: &[(&str, u64)],
    down: u64,
    up: u64,
) -> StorageRecord {
    StorageRecord {
        bytes,
        objects,
        operations: ops.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        egress: Egress {
            download_bytes: down,
            upload_bytes: up,
        },
        ..rec(bucket, hour)
    }
}

fn sized(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn two_hours_of_one_day_give_two_hour_rows_and_one_day_row() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_two_hours")).unwrap();
    let (h1, h2) = (day_start(NOW) + HOUR_MS, day_start(NOW) + 2 * HOUR_MS);
    let a = full(
        "abc",
        h1,
        100,
        5,
        &[("GetObject", 10), ("PutObject", 1)],
        7,
        3,
    );
    let b = full("abc", h2, 80, 9, &[("GetObject", 5)], 2, 1);
    let other = full("xyz", h2, 1, 1, &[], 0, 0);
    write_hour(
        &db,
        Provider::R2,
        h1,
        &[a],
        &sized(&["abc"]),
        NOW,
        h1 + HOUR_MS,
    )
    .unwrap();
    write_hour(
        &db,
        Provider::R2,
        h2,
        &[b, other],
        &sized(&["abc", "xyz"]),
        NOW,
        h2 + HOUR_MS,
    )
    .unwrap();
    assert_eq!(rollup_rows(&db, Provider::R2, "hour", h1).unwrap().len(), 1);
    assert_eq!(rollup_rows(&db, Provider::R2, "hour", h2).unwrap().len(), 2);
    let days = rollup_rows(&db, Provider::R2, "day", day_start(h1)).unwrap();
    assert_eq!(days.len(), 2);
    let abc = &days[0];
    assert_eq!(abc.bucket, "abc");
    assert_eq!((abc.hours, abc.bytes, abc.objects), (2, Some(100), Some(9)));
    assert_eq!((abc.download_bytes, abc.upload_bytes), (9, 4));
    assert_eq!(abc.operations["GetObject"], 15);
    assert_eq!(abc.operations["PutObject"], 1);
    assert_eq!(abc.end_ms - abc.start_ms, DAY_MS as i64);
    assert_eq!(days[1].hours, 1);
    assert_eq!(marker(&db), Some((h2 + HOUR_MS).to_string()));
}

#[test]
fn reading_an_hour_again_replaces_it_and_a_bucket_that_is_gone_goes() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_replace")).unwrap();
    let h = day_start(NOW) + 3 * HOUR_MS;
    let both = [
        full("abc", h, 10, 1, &[("A", 1)], 1, 1),
        full("xyz", h, 20, 2, &[], 0, 0),
    ];
    write_hour(&db, Provider::R2, h, &both, &sized(&["abc", "xyz"]), NOW, h).unwrap();
    let again = [full("abc", h, 30, 3, &[("A", 5)], 4, 4)];
    write_hour(&db, Provider::R2, h, &again, &sized(&["abc"]), NOW, h).unwrap();
    let rows = rollup_rows(&db, Provider::R2, "hour", h).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].bytes, rows[0].operations["A"]), (Some(30), 5));
    let days = rollup_rows(&db, Provider::R2, "day", day_start(h)).unwrap();
    assert_eq!(days.len(), 1);
    assert_eq!(
        (days[0].bytes, days[0].hours, days[0].download_bytes),
        (Some(30), 1, 4)
    );
    // A good answer with no bucket: no hour row, no day row, the marker moves.
    write_hour(&db, Provider::R2, h, &[], &sized(&[]), NOW, h + HOUR_MS).unwrap();
    assert!(
        rollup_rows(&db, Provider::R2, "hour", h)
            .unwrap()
            .is_empty()
    );
    assert!(
        rollup_rows(&db, Provider::R2, "day", day_start(h))
            .unwrap()
            .is_empty()
    );
    assert_eq!(marker(&db), Some((h + HOUR_MS).to_string()));
}

#[test]
fn the_day_rolls_over_at_midnight_utc() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_rollover")).unwrap();
    let midnight = day_start(NOW);
    let (late, early) = (midnight - HOUR_MS, midnight);
    write_hour(
        &db,
        Provider::R2,
        late,
        &[full("abc", late, 5, 1, &[], 1, 0)],
        &sized(&["abc"]),
        NOW,
        early,
    )
    .unwrap();
    write_hour(
        &db,
        Provider::R2,
        early,
        &[full("abc", early, 6, 1, &[], 2, 0)],
        &sized(&["abc"]),
        NOW,
        early + HOUR_MS,
    )
    .unwrap();
    let before = rollup_rows(&db, Provider::R2, "day", midnight - DAY_MS).unwrap();
    let after = rollup_rows(&db, Provider::R2, "day", midnight).unwrap();
    assert_eq!(
        (before.len(), before[0].hours, before[0].download_bytes),
        (1, 1, 1)
    );
    assert_eq!(
        (after.len(), after[0].hours, after[0].download_bytes),
        (1, 1, 2)
    );
}

#[test]
fn a_size_that_is_not_known_is_stored_as_null_and_a_day_keeps_the_known_ones() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_unknown")).unwrap();
    let d = day_start(NOW);
    let (h1, h2) = (d + HOUR_MS, d + 2 * HOUR_MS);
    // Hour one has no size; hour two has.
    write_hour(
        &db,
        Provider::R2,
        h1,
        &[full("abc", h1, 0, 0, &[("A", 3)], 9, 0)],
        &sized(&[]),
        NOW,
        h1,
    )
    .unwrap();
    let hour = rollup_rows(&db, Provider::R2, "hour", h1).unwrap();
    assert_eq!((hour[0].bytes, hour[0].objects), (None, None));
    assert_eq!((hour[0].operations["A"], hour[0].download_bytes), (3, 9));
    let day = rollup_rows(&db, Provider::R2, "day", d).unwrap();
    assert_eq!(
        (day[0].bytes, day[0].objects, day[0].hours),
        (None, None, 1)
    );
    write_hour(
        &db,
        Provider::R2,
        h2,
        &[full("abc", h2, 50, 4, &[], 0, 0)],
        &sized(&["abc"]),
        NOW,
        h2,
    )
    .unwrap();
    let day = rollup_rows(&db, Provider::R2, "day", d).unwrap();
    assert_eq!(
        (day[0].bytes, day[0].objects, day[0].hours),
        (Some(50), Some(4), 2)
    );
    // And the snapshot body has nulls for the hour with no size.
    let rows = rollup_rows(&db, Provider::R2, "hour", h1).unwrap();
    let text = hub::storage::snapshot_body(Provider::R2, h1, &rows);
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["buckets"][0]["bytes"], Value::Null);
    assert_eq!(value["buckets"][0]["objects"], Value::Null);
    assert_eq!(value["buckets"][0]["operations_total"], 3);
}

#[test]
fn a_pass_stores_null_for_a_bucket_with_no_storage_row() {
    let _g = begin();
    let answer = answer_of(
        json!([]),
        json!([{"dimensions": {"bucketName": "quiet-one", "actionType": "GetObject"}, "sum": {"requests": 4}}]),
        json!([]),
    );
    let fake = Fake::always(Ok(answer));
    let (mut c, db) = collector("cfc_null_pass", &fake);
    run(c.pass(NOW));
    let rows = rollup_rows(&db, Provider::R2, "hour", L).unwrap();
    assert_eq!(
        (rows.len(), rows[0].bytes, rows[0].objects),
        (1, None, None)
    );
    assert_eq!(body(&db)["buckets"][0]["bytes"], Value::Null);
}

#[test]
fn rows_are_pruned_at_14_days_for_hours_and_400_days_for_days_counted_from_start() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_retention")).unwrap();
    let now = day_start(NOW);
    let put = |hour: u64, at: u64| {
        write_hour(
            &db,
            Provider::R2,
            hour,
            &[rec("abc", hour)],
            &sized(&["abc"]),
            at,
            hour,
        )
        .unwrap();
    };
    let hour_edge = now - 14 * DAY_MS;
    put(hour_edge - HOUR_MS, hour_edge - HOUR_MS);
    put(hour_edge, hour_edge);
    let day_edge = day_start(now) - 400 * DAY_MS;
    put(day_edge - DAY_MS + HOUR_MS, day_edge - DAY_MS + HOUR_MS);
    put(day_edge + HOUR_MS, day_edge + HOUR_MS);
    // Everything above is written with its own time, so nothing was pruned yet
    // except what its own write passed. Now write at `now`.
    put(now - HOUR_MS, now);
    let hours = |h| rollup_rows(&db, Provider::R2, "hour", h).unwrap().len();
    let days = |d| rollup_rows(&db, Provider::R2, "day", d).unwrap().len();
    assert_eq!(hours(hour_edge - HOUR_MS), 0);
    assert_eq!(hours(hour_edge), 1);
    assert_eq!(hours(now - HOUR_MS), 1);
    assert_eq!(days(day_start(now - 14 * DAY_MS)), 1);
    // The day of the older hour started 401 days ago: gone. The newer one began
    // exactly 400 days ago: kept, though its hour row is long gone.
    assert_eq!(days(day_edge - DAY_MS), 0);
    assert_eq!(days(day_edge), 1);
    assert_eq!(hours(day_edge + HOUR_MS), 0);
}

#[test]
fn values_above_i64_saturate_and_sums_saturate() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_saturate")).unwrap();
    let d = day_start(NOW);
    let (h1, h2) = (d + HOUR_MS, d + 2 * HOUR_MS);
    let big = |h| {
        full(
            "abc",
            h,
            u64::MAX,
            u64::MAX,
            &[("A", u64::MAX)],
            u64::MAX,
            u64::MAX,
        )
    };
    write_hour(&db, Provider::R2, h1, &[big(h1)], &sized(&["abc"]), NOW, h1).unwrap();
    write_hour(&db, Provider::R2, h2, &[big(h2)], &sized(&["abc"]), NOW, h2).unwrap();
    let hour = &rollup_rows(&db, Provider::R2, "hour", h1).unwrap()[0];
    assert_eq!(hour.bytes, Some(i64::MAX));
    assert_eq!(hour.download_bytes, i64::MAX);
    let day = &rollup_rows(&db, Provider::R2, "day", d).unwrap()[0];
    assert_eq!((day.download_bytes, day.upload_bytes), (i64::MAX, i64::MAX));
    assert_eq!(day.operations["A"], u64::MAX);
}

#[test]
fn a_row_keeps_at_most_128_action_types_the_most_requested_first() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_ops_cap")).unwrap();
    let h = day_start(NOW) + HOUR_MS;
    let names: Vec<String> = (0..200).map(|i| format!("Action{i:03}")).collect();
    let ops: Vec<(&str, u64)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i as u64 + 1))
        .collect();
    let ties: Vec<(&str, u64)> = names.iter().map(|n| (n.as_str(), 1)).collect();
    let records = [
        full("abc", h, 1, 1, &ops, 0, 0),
        full("tie", h, 1, 1, &ties, 0, 0),
    ];
    let dropped = write_hour(
        &db,
        Provider::R2,
        h,
        &records,
        &sized(&["abc", "tie"]),
        NOW,
        h,
    )
    .unwrap();
    assert_eq!(dropped, 2 * (200 - MAX_OPERATION_TYPES));
    let rows = rollup_rows(&db, Provider::R2, "hour", h).unwrap();
    let abc = &rows[0].operations;
    assert_eq!(abc.len(), 128);
    assert!(abc.values().all(|n| *n >= 73));
    // Ties go by name: the first 128 names stay.
    let tie: Vec<&String> = rows[1].operations.keys().collect();
    assert_eq!(tie, names.iter().take(128).collect::<Vec<_>>());
    // The day row was made from the trimmed hours.
    let day = &rollup_rows(&db, Provider::R2, "day", day_start(h)).unwrap()[0];
    assert_eq!(day.operations.len(), 128);
}

#[test]
fn an_hour_that_is_not_whole_is_refused_and_nothing_is_written() {
    let _g = begin();
    let db = Db::open(&db_path("cfc_not_whole")).unwrap();
    let r = write_hour(
        &db,
        Provider::R2,
        L + 1,
        &[rec("abc", L)],
        &sized(&[]),
        NOW,
        L,
    );
    assert!(r.is_err());
    assert_eq!(marker(&db), None);
}

#[test]
fn a_first_pass_reads_the_newest_hour_then_catches_up_oldest_first_for_24_hours() {
    let g = begin();
    let fake = Fake::good();
    let (mut c, db) = collector("cfc_backfill", &fake);
    for _ in 0..28 {
        run(c.pass(NOW));
    }
    let froms: Vec<String> = fake.seen().iter().map(from_of).collect();
    let hour = |n: u64| hour_text(L - n * HOUR_MS).unwrap();
    assert_eq!(froms[0], hour(0));
    for (i, from) in froms[1..24].iter().enumerate() {
        assert_eq!(*from, hour(23 - i as u64), "pass {}", i + 2);
    }
    assert_eq!(CATCH_UP_HOURS, 24);
    // After that the newest hour is read again, each time.
    assert!(froms[24..].iter().all(|f| *f == hour(0)));
    assert_eq!(marker(&db), Some((L + HOUR_MS).to_string()));
    // Every hour of the 24 has rows.
    for n in 0..24 {
        assert!(
            !rollup_rows(&db, Provider::R2, "hour", L - n * HOUR_MS)
                .unwrap()
                .is_empty()
        );
    }
    assert!(
        rollup_rows(&db, Provider::R2, "hour", L - 24 * HOUR_MS)
            .unwrap()
            .is_empty()
    );
    let log = g.log();
    assert_eq!(count(&log, "catching up on Cloudflare R2 hours"), 1);
    assert_eq!(count(&log, "caught up on Cloudflare R2 hours"), 1);
    // The snapshot never described a catch-up hour.
    assert_eq!(body(&db)["start_ms"], L);
}

#[test]
fn when_the_hour_turns_in_a_catch_up_the_new_hour_is_read_next_and_the_catch_up_goes_on() {
    let _g = begin();
    let fake = Fake::good();
    let (mut c, db) = collector("cfc_turn", &fake);
    for _ in 0..3 {
        run(c.pass(NOW));
    }
    let mut starts = vec![body(&db)["start_ms"].as_u64().unwrap()];
    run(c.pass(NOW + HOUR_MS));
    starts.push(body(&db)["start_ms"].as_u64().unwrap());
    run(c.pass(NOW + HOUR_MS));
    starts.push(body(&db)["start_ms"].as_u64().unwrap());
    let froms: Vec<String> = fake.seen().iter().map(from_of).collect();
    let hour = |t: u64| hour_text(t).unwrap();
    assert_eq!(
        froms[..3],
        [hour(L), hour(L - 23 * HOUR_MS), hour(L - 22 * HOUR_MS)]
    );
    assert_eq!(froms[3], hour(L + HOUR_MS));
    assert_eq!(froms[4], hour(L - 21 * HOUR_MS));
    assert!(starts.windows(2).all(|w| w[0] <= w[1]), "{starts:?}");
    assert_eq!(*starts.last().unwrap(), L + HOUR_MS);
}

#[test]
fn a_marker_that_is_garbage_or_far_off_is_clamped_or_taken_as_missing() {
    let _g = begin();
    let fake = Fake::good();
    let (mut c, db) = collector("cfc_marker", &fake);
    run(c.pass(NOW));
    let conn = rusqlite::Connection::open(db_path_of("cfc_marker")).unwrap();
    let set = |v: &str| {
        conn.execute(
            "UPDATE meta SET value = ?1 WHERE key = ?2",
            (v, NEXT_HOUR_KEY),
        )
        .unwrap();
    };
    let lowest = hour_text(L - 23 * HOUR_MS).unwrap();
    let next_from = |c: &mut CloudflareCollector<Fake>| {
        run(c.pass(NOW));
        from_of(fake.seen().last().unwrap())
    };
    for bad in ["x", "", "-5", "123", " 7200000", "99999999999999999999999"] {
        set(bad);
        assert_eq!(next_from(&mut c), lowest, "{bad:?}");
    }
    // Long ago: clamped to the lowest. In the future: clamped to just after
    // the newest, so the newest is read.
    set("3600000");
    assert_eq!(next_from(&mut c), lowest);
    set(&(L + 50 * HOUR_MS).to_string());
    assert_eq!(next_from(&mut c), hour_text(L).unwrap());
    assert_eq!(marker(&db), Some((L + HOUR_MS).to_string()));
}

fn db_path_of(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(name)
        .join("hub.sqlite3")
}

#[test]
fn no_request_of_any_pass_names_an_object_listing_api_or_a_dataset_but_the_three() {
    let _g = begin();
    let fake = Fake::good();
    fake.push(Err(SourceError::Unavailable("x".into())));
    fake.push(Err(SourceError::RateLimited { retry_after: None }));
    fake.push(Err(SourceError::Malformed("x".into())));
    fake.push(Err(SourceError::Refused("x".into())));
    let (mut c, _db) = collector("cfc_no_listing", &fake);
    for n in 0..60 {
        run(c.pass(NOW + (n / 5) * HOUR_MS));
    }
    let seen = fake.seen();
    assert_eq!(seen.len(), 60);
    for r in &seen {
        let text = serde_json::to_string(r).unwrap().to_lowercase();
        for needle in [
            "objectname",
            "listobjects",
            "listbuckets",
            "s3",
            "/r2/buckets",
            "cloudflarestorage",
            "accesskey",
        ] {
            assert!(!text.contains(needle), "{needle}");
        }
        assert_eq!(query_cost(r), Ok(3));
        let datasets: BTreeSet<&str> = r
            .query
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.starts_with("r2") && w.ends_with("Groups"))
            .collect();
        assert_eq!(
            datasets,
            BTreeSet::from([
                "r2BandwidthUsageAdaptiveGroups",
                "r2OperationsAdaptiveGroups",
                "r2StorageAdaptiveGroups",
            ])
        );
    }
}

#[test]
fn the_secrets_debug_names_no_r2_or_s3_key() {
    let _g = begin();
    let text = format!("{:?}", secrets_with(true)).to_uppercase();
    for needle in ["R2_", "S3", "ACCESS_KEY", "SECRET_KEY", "B2_"] {
        assert!(!text.contains(needle), "{needle}");
    }
    assert!(!text.contains(&token_text().to_uppercase()));
    assert!(text.contains("CLOUDFLARE_TOKEN"));
}

#[test]
fn the_date_helper_writes_whole_hours_and_refuses_after_the_year_9999() {
    let h = HOUR_MS;
    assert_eq!(hour_text(0).unwrap(), "1970-01-01T00:00:00Z");
    assert_eq!(hour_text(h - 1).unwrap(), "1970-01-01T00:00:00Z");
    // 2000-02-29T23: day 11016 since the epoch.
    assert_eq!(
        hour_text(11_016 * DAY_MS + 23 * h).unwrap(),
        "2000-02-29T23:00:00Z"
    );
    // 2026-12-16T02: day 20803.
    assert_eq!(
        hour_text(20_803 * DAY_MS + 2 * h).unwrap(),
        "2026-12-16T02:00:00Z"
    );
    // 2100-03-01T00: day 47541.
    assert_eq!(hour_text(47_541 * DAY_MS).unwrap(), "2100-03-01T00:00:00Z");
    assert_eq!(
        hour_text(253_402_300_799_000).unwrap(),
        "9999-12-31T23:00:00Z"
    );
    assert_eq!(hour_text(253_402_300_800_000), None);
    assert_eq!(hour_text(u64::MAX), None);
}

#[test]
fn a_clock_outside_the_range_sends_nothing_records_one_fixed_error_and_never_panics() {
    let g = begin();
    let fake = Fake::good();
    let (mut c, db) = collector("cfc_clock", &fake);
    for now in [0, 1, DAY_MS - 1, 253_402_300_800_000, u64::MAX] {
        run(c.pass(now));
    }
    assert!(fake.seen().is_empty());
    let snap = snapshot(&db);
    assert_eq!(snap.body, None);
    assert_eq!(
        snap.error.as_deref(),
        Some("the clock is outside the range the collector reads")
    );
    assert_eq!(count(&g.log(), "cannot read Cloudflare's R2 analytics"), 1);
    // The edges that are allowed send one request each.
    run(c.pass(DAY_MS));
    run(c.pass(253_402_300_799_000));
    assert_eq!(fake.seen().len(), 2);
    assert_eq!(from_of(&fake.seen()[0]), "1970-01-01T23:00:00Z");
}

#[test]
fn the_info_line_comes_once_after_a_start_and_once_after_a_failure_and_a_full_dataset_warns_once() {
    let g = begin();
    let fake = Fake::good();
    let (mut c, _db) = collector("cfc_lines", &fake);
    let ok = "INFO hub::collectors::cloudflare: read Cloudflare's R2 analytics";
    let bad = "WARN hub::collectors::cloudflare: cannot read Cloudflare's R2 analytics";
    for _ in 0..3 {
        run(c.pass(NOW));
    }
    assert_eq!((count(&g.log(), ok), count(&g.log(), bad)), (1, 0));
    fake.set(Err(SourceError::Unavailable("down".into())));
    for _ in 0..3 {
        run(c.pass(NOW));
    }
    assert_eq!((count(&g.log(), ok), count(&g.log(), bad)), (1, 1));
    fake.set(Ok(good_answer()));
    for _ in 0..3 {
        run(c.pass(NOW));
    }
    assert_eq!((count(&g.log(), ok), count(&g.log(), bad)), (2, 1));
    assert!(g.log().contains("buckets="));

    // A dataset that comes back at its limit warns once until it stops.
    let rows = |n: usize| -> Value {
        (0..n)
            .map(|i| {
                json!({"dimensions": {"bucketName": format!("bucket-{i:03}")},
                            "max": {"objectCount": 1, "payloadSize": 1}})
            })
            .collect::<Vec<_>>()
            .into()
    };
    let before = count(&g.log(), "row limit");
    let fake = Fake::always(Ok(answer_of(rows(STORAGE_LIMIT), json!([]), json!([]))));
    let (mut c, _db) = collector("cfc_limit", &fake);
    for _ in 0..3 {
        run(c.pass(NOW));
    }
    assert_eq!(count(&g.log(), "row limit"), before + 1);
    fake.set(Ok(answer_of(rows(STORAGE_LIMIT - 1), json!([]), json!([]))));
    run(c.pass(NOW));
    fake.set(Ok(answer_of(rows(STORAGE_LIMIT), json!([]), json!([]))));
    run(c.pass(NOW));
    assert_eq!(count(&g.log(), "row limit"), before + 2);
    // Bucket names are in rows and the body, never in a log line.
    assert!(!g.log().contains("bucket-0"));
    assert!(!g.log().contains("example-media"));
}

// ---- box 3: a failure keeps the last values, and they go stale ----

fn every_error() -> Vec<Reply> {
    vec![
        Err(SourceError::Refused(
            "graphql: 1 error(s), codes [authz]".into(),
        )),
        Err(SourceError::Unavailable("HTTP 503".into())),
        Err(SourceError::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(300)),
        }),
        Err(SourceError::Malformed("graphql answer: no data".into())),
        // A good answer that cannot be mapped.
        Ok(answer_of(
            json!([{"dimensions": {"bucketName": "A"}, "max": {"objectCount": 1, "payloadSize": 1}}]),
            json!([]),
            json!([]),
        )),
    ]
}

#[test]
fn a_failed_pass_keeps_the_values_sets_the_error_and_leaves_the_rows_and_the_marker() {
    let _g = begin();
    let fake = Fake::good();
    let (mut c, db) = collector("cfc_failure", &fake);
    run(c.pass(NOW));
    let before = snapshot(&db);
    let rows = rollup_rows(&db, Provider::R2, "hour", L).unwrap();
    let marker_before = marker(&db);
    for (n, reply) in every_error().into_iter().enumerate() {
        let at = NOW + 1000 * (n as u64 + 1);
        fake.set(reply.clone());
        run(c.pass(at));
        let after = snapshot(&db);
        assert_eq!(after.body, before.body, "{reply:?}");
        assert_eq!(after.fetched_at_ms, before.fetched_at_ms);
        assert!(after.error.is_some(), "{reply:?}");
        assert_eq!(after.error_at_ms, Some(at as i64));
        assert_eq!(rollup_rows(&db, Provider::R2, "hour", L).unwrap(), rows);
        assert_eq!(marker(&db), marker_before);
    }
    // The stream's rule: stale only after three intervals and a millisecond.
    let interval = stream::Intervals::default().get(SOURCE).unwrap();
    assert_eq!(interval, 300_000);
    let fetched = before.fetched_at_ms.unwrap();
    assert!(!is_stale(fetched, NOW + 900_000, interval));
    assert!(is_stale(fetched, NOW + 900_001, interval));
    // A later good pass clears the error and moves the fetch time.
    fake.set(Ok(good_answer()));
    run(c.pass(NOW + 600_000));
    let healed = snapshot(&db);
    assert_eq!((healed.error, healed.error_at_ms), (None, None));
    assert_eq!(healed.fetched_at_ms, Some((NOW + 600_000) as i64));
}

#[test]
fn a_first_pass_that_fails_leaves_an_error_and_no_body() {
    let _g = begin();
    let fake = Fake::always(Err(SourceError::Unavailable("HTTP 503".into())));
    let (mut c, db) = collector("cfc_first_fail", &fake);
    run(c.pass(NOW));
    let snap = snapshot(&db);
    assert_eq!((snap.body, snap.fetched_at_ms), (None, None));
    assert_eq!(snap.error.as_deref(), Some("unavailable: HTTP 503"));
    assert!(
        rollup_rows(&db, Provider::R2, "hour", L)
            .unwrap()
            .is_empty()
    );
    assert_eq!(marker(&db), None);
}

#[test]
fn the_client_budget_and_a_refusal_pause_come_back_as_a_failed_pass_that_keeps_the_values() {
    let g = begin();
    let wire = CountWire {
        sent: Arc::new(AtomicU64::new(0)),
        status: Arc::new(AtomicU64::new(200)),
    };
    let secs = Arc::new(AtomicU64::new(NOW / 1000));
    let clock = secs.clone();
    let client = HttpCloudflare::with_wire(
        AnalyticsToken::new(&token_text()).unwrap(),
        wire.clone(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    let db = Db::open(&db_path("cfc_pause")).unwrap();
    let mut c = CloudflareCollector::new(client, db.clone(), account());
    run(c.pass(NOW));
    let good = snapshot(&db);
    wire.status.store(429, Ordering::SeqCst);
    run(c.pass(NOW + 1000));
    secs.store(NOW / 1000 + 1, Ordering::SeqCst);
    // During the pause nothing is sent.
    let sent = wire.sent.load(Ordering::SeqCst);
    run(c.pass(NOW + 2000));
    assert_eq!(wire.sent.load(Ordering::SeqCst), sent);
    let after = snapshot(&db);
    assert_eq!(after.body, good.body);
    assert_eq!(after.fetched_at_ms, good.fetched_at_ms);
    assert!(after.error.unwrap().starts_with("rate limited"));
    // Neither the token nor the account id is in any log line or any row.
    assert!(!g.log().contains(&token_text()));
    assert!(!g.log().contains(&account()));
    let dump = dump_all(&db_path_of("cfc_pause"));
    assert!(!dump.contains(&token_text()));
    assert!(!dump.contains(&account()));
}

/// Every column of every row of the three tables, as text.
fn dump_all(path: &std::path::Path) -> String {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut out = String::new();
    for table in ["storage_rollups", "snapshots", "meta"] {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let n = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            for i in 0..n {
                out.push_str(&format!("{:?}|", r.get_ref(i).unwrap()));
            }
            out.push('\n');
        }
    }
    out
}

#[test]
fn no_log_row_debug_or_error_holds_the_planted_token_or_account_id() {
    let g = begin();
    let fake = Fake::good();
    let (mut c, _db) = collector("cfc_leaks", &fake);
    for reply in every_error() {
        fake.push(reply);
    }
    for n in 0..30 {
        run(c.pass(NOW + n * 1000));
    }
    let mut all = g.log();
    all.push_str(&dump_all(&db_path_of("cfc_leaks")));
    all.push_str(&format!("{c:?}"));
    all.push_str(&format!("{:?}", secrets_with(true)));
    all.push_str(&format!(
        "{:?}",
        AnalyticsToken::new(&token_text()).unwrap()
    ));
    for reply in every_error() {
        all.push_str(&format!("{reply:?}"));
    }
    assert!(!all.contains(&token_text()));
    assert!(!all.contains(&account()));
    assert!(!all.contains(&token_text()[5..]));
    // Config and secrets errors never echo the values either.
    let bad_id = format!("{}Z", &account()[..31]);
    let text = format!(
        "{}\n[cloudflare]\naccount_id = \"{bad_id}\"\n",
        common::config_text(&db_path_of("cfc_leaks"))
    );
    let err = Config::parse(&text, "t.toml").unwrap_err();
    assert!(!err.contains(&bad_id));
    let bad =
        Secrets::from_lookup(|k| (k == CLOUDFLARE_TOKEN_VAR).then(|| "bad token é".to_string()));
    let err = bad.unwrap_err().to_string();
    assert!(err.contains(CLOUDFLARE_TOKEN_VAR));
    assert!(!err.contains("bad token"));
}

#[test]
fn the_intervals_default_to_the_proposed_five_minutes() {
    assert_eq!(
        Intervals::default().pass,
        std::time::Duration::from_secs(300)
    );
    assert_eq!(INTERVAL, Intervals::default().pass);
}

#[test]
fn a_snapshot_that_cannot_be_stored_records_the_failure() {
    let g = begin();
    let fake = Fake::good();
    let (mut c, db) = collector("cfc_put_fail", &fake);
    rusqlite::Connection::open(
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("cfc_put_fail")
            .join("hub.sqlite3"),
    )
    .unwrap()
    .execute_batch(
        "CREATE TRIGGER no_body BEFORE INSERT ON snapshots WHEN NEW.body IS NOT NULL \
         BEGIN SELECT RAISE(ABORT, 'no'); END;",
    )
    .unwrap();
    run(c.pass(NOW));
    let snap = snapshot(&db);
    assert_eq!(snap.body, None);
    assert!(snap.error.unwrap().contains("cannot store the snapshot"));
    assert!(g.log().contains("cannot store the Cloudflare snapshot"));
}
