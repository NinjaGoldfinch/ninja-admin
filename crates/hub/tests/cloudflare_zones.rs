//! The Cloudflare request collector (P4-03): its two boxes, over a scripted
//! `Cloudflare` double, or over `HttpCloudflare` with a counting wire. Nothing
//! here starts the real collector, and nothing touches the network. The
//! answers are hand-written (`fixtures/cloudflare/zones_*.json`); no real
//! answer has been seen.
//!
//! Every test takes one lock and reads the global log buffer from its own
//! start. Ids and tokens are put together at run time from a repeated piece,
//! so no mixed run of 32 hex characters stands in this file.

mod common;

use std::collections::VecDeque;
use std::future::Future;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use axum::http::{HeaderMap, Request};
use hub::collectors::cloudflare::{CATCH_UP_HOURS, CloudflareCollector, INTERVAL, hour_text};
use hub::collectors::cloudflare::{KEY as R2_KEY, SOURCE};
use hub::collectors::cloudflare_zones::{KEY, QUERY, ROW_LIMIT, ZonesPass};
use hub::config::{Config, Zone};
use hub::db::Db;
use hub::secrets::{CLOUDFLARE_TOKEN_VAR, Secrets};
use hub::sources::SourceError;
use hub::sources::cloudflare::{Cloudflare, GraphqlAnswer, GraphqlRequest, query_cost};
use hub::sources::cloudflare_http::{AnalyticsToken, BUDGET_QUERIES, HttpCloudflare};
use hub::sources::https::{RawAnswer, Wire};
use hub::storage::{DAY_MS, HOUR_MS, NEXT_HOUR_KEY as R2_MARKER};
use hub::stream::{self, is_stale};
use hub::traffic::{
    NEXT_HOUR_KEY, StatusClasses, TrafficRecord, rollup_rows, snapshot_body, write_hour,
};
use serde_json::{Value, json};

/// 10:00 UTC on some day.
const H0: u64 = 1_800_000_000_000 - 1_800_000_000_000 % DAY_MS + 10 * HOUR_MS;
/// Half past ten: the newest whole hour is 09:00.
const NOW: u64 = H0 + 30 * 60_000;
/// The newest whole hour at `NOW`.
const L: u64 = H0 - HOUR_MS;

fn account() -> String {
    "12ab".repeat(8)
}

fn token_text() -> String {
    format!("cfat_{}", "PlantedTok".repeat(3))
}

/// The zones of the fixture: one character repeated.
fn fa() -> String {
    "a".repeat(32)
}
fn fb() -> String {
    "b".repeat(32)
}
fn fc() -> String {
    "c".repeat(32)
}

/// Zone ids that are mixed hex, made at run time.
fn za() -> String {
    "ab12".repeat(8)
}
fn zb() -> String {
    "cd34".repeat(8)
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
    r2: Mutex<Reply>,
    zones: Mutex<Reply>,
    zone_queue: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<GraphqlRequest>>,
}

/// Answers the zone query from `zones` and any other from `r2`.
#[derive(Clone)]
struct Fake(Arc<Inner>);

impl Fake {
    fn new() -> Fake {
        Fake(Arc::new(Inner {
            r2: Mutex::new(Ok(r2_answer())),
            zones: Mutex::new(Ok(zones_answer())),
            zone_queue: Mutex::new(VecDeque::new()),
            seen: Mutex::new(Vec::new()),
        }))
    }
    fn set_zones(&self, reply: Reply) {
        *self.0.zones.lock().unwrap() = reply;
    }
    fn set_r2(&self, reply: Reply) {
        *self.0.r2.lock().unwrap() = reply;
    }
    fn seen(&self) -> Vec<GraphqlRequest> {
        self.0.seen.lock().unwrap().clone()
    }
    fn zone_requests(&self) -> Vec<GraphqlRequest> {
        self.seen()
            .into_iter()
            .filter(|r| r.query == QUERY)
            .collect()
    }
}

impl Cloudflare for Fake {
    async fn analytics(&self, request: &GraphqlRequest) -> Reply {
        self.0.seen.lock().unwrap().push(request.clone());
        if request.query == QUERY {
            let next = self.0.zone_queue.lock().unwrap().pop_front();
            next.unwrap_or_else(|| self.0.zones.lock().unwrap().clone())
        } else {
            self.0.r2.lock().unwrap().clone()
        }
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

fn answer(name: &str) -> GraphqlAnswer {
    let value: Value = serde_json::from_str(&fixture(name)).unwrap();
    GraphqlAnswer {
        data: value["data"].clone(),
    }
}

fn r2_answer() -> GraphqlAnswer {
    answer("r2_answer.json")
}

fn zones_answer() -> GraphqlAnswer {
    answer("zones_answer.json")
}

/// An answer with one row for each zone.
/// A zone, its requests, its bytes, and its `(status, requests)` pairs.
type ZoneRow = (String, u64, u64, Vec<(u64, u64)>);

fn answer_of(zones: &[ZoneRow]) -> GraphqlAnswer {
    let list: Vec<Value> = zones
        .iter()
        .map(|(zone, requests, bytes, statuses)| {
            let map: Vec<Value> = statuses
                .iter()
                .map(|(s, n)| json!({"edgeResponseStatus": s, "requests": n}))
                .collect();
            json!({"zoneTag": zone, "httpRequests1hGroups": [
                {"sum": {"requests": requests, "bytes": bytes, "responseStatusMap": map}}
            ]})
        })
        .collect();
    GraphqlAnswer {
        data: json!({"viewer": {"zones": list}}),
    }
}

fn db_path(name: &str) -> std::path::PathBuf {
    common::test_dir(name).join("hub.sqlite3")
}

/// Zones with no name.
fn plain(ids: &[String]) -> Vec<Zone> {
    ids.iter()
        .map(|id| Zone {
            id: id.clone(),
            name: None,
        })
        .collect()
}

fn named(id: String, name: &str) -> Zone {
    Zone {
        id,
        name: Some(name.to_string()),
    }
}

fn collector(name: &str, fake: &Fake, zones: Vec<String>) -> (CloudflareCollector<Fake>, Db) {
    let db = Db::open(&db_path(name)).unwrap();
    (
        CloudflareCollector::new(fake.clone(), db.clone(), account()).with_zones(plain(&zones)),
        db,
    )
}

fn fixture_zones() -> Vec<String> {
    vec![fa(), fb(), fc()]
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

fn from_of(r: &GraphqlRequest) -> String {
    r.variables["from"].as_str().unwrap().to_string()
}

fn record(zone: &str, hour: u64, requests: u64) -> TrafficRecord {
    let mut statuses = StatusClasses::default();
    statuses.add(200, requests);
    TrafficRecord {
        zone: zone.to_string(),
        requests,
        bytes: requests * 10,
        statuses,
        period: hub::storage::Period::new(hour, hour + HOUR_MS).unwrap(),
    }
}

// ---- box 1: reading requests, bytes and status classes ----

#[test]
fn the_query_is_the_fixtures_and_costs_two_for_each_zone() {
    let _g = begin();
    let fx: GraphqlRequest = serde_json::from_str(&fixture("zones_request.json")).unwrap();
    assert_eq!(fx.query, QUERY);
    assert_eq!(query_cost(&fx), Ok(6));
    let req = |n: usize| GraphqlRequest {
        query: QUERY.to_string(),
        variables: json!({
            "zoneTags": (0..n).map(|i| format!("{i:032x}")).collect::<Vec<_>>(),
            "from": "2026-12-13T00:00:00Z",
            "to": "2026-12-13T01:00:00Z",
        }),
    };
    assert_eq!(query_cost(&req(1)), Ok(2));
    assert_eq!(query_cost(&req(2)), Ok(4));
    assert_eq!(query_cost(&req(10)), Ok(20));
    assert!(query_cost(&req(11)).is_err());
    // No client address, path, country or other map.
    assert!(!QUERY.contains("clientIP"));
    assert!(!QUERY.contains("Path"));
    assert!(!QUERY.contains("Country"));
    assert_eq!(QUERY.matches("Map {").count(), 1);
    assert!(QUERY.contains("responseStatusMap {"));
    assert_eq!(ROW_LIMIT, 100);
}

#[test]
fn with_zones_each_pass_sends_the_r2_request_then_one_zone_request() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, _db) = collector("cfz_requests", &fake, fixture_zones());
    assert_eq!(c.zone_count(), 3);
    for n in 0..3u64 {
        run(c.pass(NOW + n * 1000));
        let seen = fake.seen();
        assert_eq!(seen.len() as u64, 2 * (n + 1));
        let (r2, zones) = (&seen[seen.len() - 2], &seen[seen.len() - 1]);
        assert_ne!(r2.query, QUERY);
        assert_eq!(zones.query, QUERY);
        let vars = zones.variables.as_object().unwrap();
        let mut keys: Vec<&str> = vars.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["from", "to", "zoneTags"]);
        assert_eq!(vars["zoneTags"], json!([fa(), fb(), fc()]));
        assert_eq!(query_cost(zones), Ok(6));
    }
    let first = &fake.zone_requests()[0];
    assert_eq!(first.variables["from"], hour_text(L).unwrap());
    assert_eq!(first.variables["to"], hour_text(L + HOUR_MS).unwrap());
}

#[test]
fn the_rows_and_the_snapshot_equal_the_records() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_rows", &fake, fixture_zones());
    run(c.pass(NOW));
    let rows = rollup_rows(&db, "hour", L).unwrap();
    // The third zone is not in the answer: no row, and not zeros.
    assert_eq!(rows.len(), 2);
    let a = &rows[0];
    assert_eq!(a.zone, fa());
    assert_eq!(
        (a.start_ms, a.end_ms, a.hours),
        (L as i64, (L + HOUR_MS) as i64, 1)
    );
    assert_eq!((a.requests, a.bytes), (1000, 5_242_880));
    // 200, 301, 404 and 499, 503, and the status 0.
    assert_eq!((a.c1xx, a.c2xx, a.c3xx), (0, 900, 50));
    assert_eq!((a.c4xx, a.c5xx, a.other), (35, 14, 1));
    let b = &rows[1];
    assert_eq!(b.zone, fb());
    assert_eq!((b.requests, b.bytes, b.c2xx, b.other), (0, 0, 0, 0));
    let snap = snapshot(&db);
    assert_eq!(
        snap.body.as_deref(),
        Some(snapshot_body(L, &rows, &Default::default()).as_str())
    );
    assert_eq!(snap.fetched_at_ms, Some(NOW as i64));
    let body = body(&db);
    assert_eq!(
        (body["start_ms"].as_u64(), body["end_ms"].as_u64()),
        (Some(L), Some(L + HOUR_MS))
    );
    let zones = body["zones"].as_array().unwrap();
    assert_eq!(zones.len(), 2);
    assert_eq!(zones[0]["zone"], fa());
    assert_eq!(zones[0]["requests"], 1000);
    assert_eq!(zones[0]["bytes"], 5_242_880);
    assert_eq!(zones[0]["statuses"]["2xx"], 900);
    assert_eq!(zones[0]["statuses"]["4xx"], 35);
    assert_eq!(zones[0]["statuses"]["other"], 1);
    // The R2 snapshot is its own.
    assert!(db.snapshot(SOURCE, R2_KEY).unwrap().is_some());
}

/// A counting wire that answers each query by its text.
#[derive(Clone)]
struct CountWire {
    sent: Arc<AtomicU64>,
    zone_asks: Arc<AtomicU64>,
    /// The body of each zone request, as sent.
    zone_bodies: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Wire for CountWire {
    fn send(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<RawAnswer, SourceError>> + Send {
        self.sent.fetch_add(1, Ordering::SeqCst);
        let text = String::from_utf8_lossy(request.body()).into_owned();
        let name = if text.contains("zoneTag_in") {
            self.zone_asks.fetch_add(1, Ordering::SeqCst);
            self.zone_bodies
                .lock()
                .unwrap()
                .push(request.body().clone());
            "zones_answer.json"
        } else {
            "r2_answer.json"
        };
        assert!(request.headers().get("authorization").is_some());
        let body = fixture(name).into_bytes();
        async move {
            Ok(RawAnswer {
                status: 200,
                headers: HeaderMap::new(),
                body,
            })
        }
    }
}

#[test]
fn over_the_client_ten_zones_for_three_hours_are_never_refused_by_the_budget() {
    let g = begin();
    let wire = CountWire {
        sent: Arc::new(AtomicU64::new(0)),
        zone_asks: Arc::new(AtomicU64::new(0)),
        zone_bodies: Arc::default(),
    };
    let secs = Arc::new(AtomicU64::new(NOW / 1000));
    let clock = secs.clone();
    let client = HttpCloudflare::with_wire(
        AnalyticsToken::new(&token_text()).unwrap(),
        wire.clone(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    let db = Db::open(&db_path("cfz_budget")).unwrap();
    let mut zones = vec![fa(), fb()];
    zones.extend((0..8).map(|i| format!("{i:032x}")));
    let mut c = CloudflareCollector::new(client, db.clone(), account()).with_zones(plain(&zones));
    assert_eq!(c.zone_count(), 10);
    let step = INTERVAL.as_millis() as u64;
    let passes = 3 * HOUR_MS / step;
    for n in 0..passes {
        let now = NOW + n * step;
        secs.store(now / 1000, Ordering::SeqCst);
        run(c.pass(now));
        assert_eq!(wire.sent.load(Ordering::SeqCst), 2 * (n + 1));
        assert_eq!(wire.zone_asks.load(Ordering::SeqCst), n + 1);
        assert_eq!(snapshot(&db).error, None, "pass {n}");
        assert_eq!(
            db.snapshot(SOURCE, R2_KEY).unwrap().unwrap().error,
            None,
            "pass {n}"
        );
    }
    // A pass costs 3 and 20; a window of 300 seconds holds at most two.
    let per_window = 300 / INTERVAL.as_secs() + 1;
    assert!(per_window * (3 + 20) <= u64::from(BUDGET_QUERIES));
    assert!(!g.log().contains(&token_text()));
}

#[test]
fn with_no_zones_one_request_is_sent_each_pass_and_no_zone_snapshot_appears() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_none", &fake, Vec::new());
    assert_eq!(c.zone_count(), 0);
    for n in 0..3u64 {
        run(c.pass(NOW + n));
        assert_eq!(fake.seen().len() as u64, n + 1);
    }
    assert!(fake.zone_requests().is_empty());
    assert!(db.snapshot(SOURCE, KEY).unwrap().is_none());
    assert_eq!(marker(&db), None);
}

// ---- box 2: hourly and daily rollups ----

#[test]
fn two_hours_give_two_hour_rows_and_one_day_row_with_summed_classes() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_two_hours", &fake, fixture_zones());
    run(c.pass(NOW));
    run(c.pass(NOW + HOUR_MS));
    // The first pass read L, the second the hour after.
    let froms: Vec<String> = fake.zone_requests().iter().map(from_of).collect();
    assert_eq!(
        froms,
        [hour_text(L).unwrap(), hour_text(L + HOUR_MS).unwrap()]
    );
    let day = L - L % DAY_MS;
    let hour_rows = |start| rollup_rows(&db, "hour", start).unwrap();
    assert_eq!(hour_rows(L).len(), 2);
    assert_eq!(hour_rows(L + HOUR_MS).len(), 2);
    let days = rollup_rows(&db, "day", day).unwrap();
    assert_eq!(days.len(), 2);
    let a = &days[0];
    assert_eq!(
        (a.hours, a.start_ms, a.end_ms),
        (2, day as i64, (day + DAY_MS) as i64)
    );
    assert_eq!(
        (a.requests, a.bytes, a.c2xx, a.c3xx, a.c4xx, a.c5xx, a.other),
        (2000, 10_485_760, 1800, 100, 70, 28, 2)
    );
    assert_eq!(
        (days[1].zone.as_str(), days[1].hours, days[1].requests),
        (fb().as_str(), 2, 0)
    );
}

#[test]
fn reading_an_hour_again_replaces_it_and_remakes_the_day() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_replace", &fake, vec![za(), zb()]);
    // No catch-up: the marker is already at the newest hour.
    write_hour(&db, L, &[], NOW, L + HOUR_MS).unwrap();
    fake.set_zones(Ok(answer_of(&[(za(), 10, 100, vec![(200, 10)])])));
    run(c.pass(NOW));
    fake.set_zones(Ok(answer_of(&[
        (za(), 25, 250, vec![(200, 20), (500, 5)]),
        (zb(), 3, 30, vec![(404, 3)]),
    ])));
    run(c.pass(NOW + 1000));
    let rows = rollup_rows(&db, "hour", L).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].requests, rows[0].c2xx, rows[0].c5xx), (25, 20, 5));
    let day = rollup_rows(&db, "day", L - L % DAY_MS).unwrap();
    assert_eq!(day.len(), 2);
    assert_eq!((day[0].requests, day[0].hours), (25, 1));
    // A zone that drops out of an answer keeps its row for the hour.
    fake.set_zones(Ok(answer_of(&[(za(), 26, 260, vec![(200, 26)])])));
    run(c.pass(NOW + 2000));
    let rows = rollup_rows(&db, "hour", L).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].requests, 26);
    assert_eq!(rows[1].requests, 3);
}

#[test]
fn the_day_rolls_over_at_midnight_utc() {
    let _g = begin();
    let db = Db::open(&db_path("cfz_midnight")).unwrap();
    let midnight = (NOW / DAY_MS) * DAY_MS;
    let now = midnight + 2 * DAY_MS;
    write_hour(
        &db,
        midnight - HOUR_MS,
        &[record(&za(), midnight - HOUR_MS, 5)],
        now,
        0,
    )
    .unwrap();
    write_hour(&db, midnight, &[record(&za(), midnight, 7)], now, 0).unwrap();
    let before = rollup_rows(&db, "day", midnight - DAY_MS).unwrap();
    let after = rollup_rows(&db, "day", midnight).unwrap();
    assert_eq!(
        (before.len(), before[0].hours, before[0].requests),
        (1, 1, 5)
    );
    assert_eq!((after.len(), after[0].hours, after[0].requests), (1, 1, 7));
}

#[test]
fn rows_are_pruned_at_14_days_for_hours_and_400_days_for_days() {
    let _g = begin();
    let db = Db::open(&db_path("cfz_prune")).unwrap();
    let now = 500 * DAY_MS + 5 * HOUR_MS;
    let old_hour = now - 14 * DAY_MS - 3 * HOUR_MS;
    let keep_hour = now - 14 * DAY_MS + HOUR_MS;
    let old_day = now - 400 * DAY_MS - 3 * HOUR_MS;
    for h in [old_hour, keep_hour, old_day] {
        write_hour(
            &db,
            h - h % HOUR_MS,
            &[record(&za(), h - h % HOUR_MS, 1)],
            h,
            0,
        )
        .unwrap();
    }
    write_hour(
        &db,
        now - now % HOUR_MS,
        &[record(&za(), now - now % HOUR_MS, 1)],
        now,
        0,
    )
    .unwrap();
    assert!(
        rollup_rows(&db, "hour", old_hour - old_hour % HOUR_MS)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        rollup_rows(&db, "hour", keep_hour - keep_hour % HOUR_MS)
            .unwrap()
            .len(),
        1
    );
    // The old day's row is older than 400 days; the hour's day is still held.
    assert!(
        rollup_rows(&db, "day", old_day - old_day % DAY_MS)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        rollup_rows(&db, "day", keep_hour - keep_hour % DAY_MS)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn values_above_i64_and_sums_saturate() {
    let _g = begin();
    let db = Db::open(&db_path("cfz_saturate")).unwrap();
    let mut big = record(&za(), L, 1);
    big.requests = u64::MAX;
    big.bytes = u64::MAX;
    big.statuses.add(503, u64::MAX);
    write_hour(&db, L, &[big.clone()], NOW, L).unwrap();
    let mut big2 = record(&za(), L + HOUR_MS, 1);
    big2.requests = u64::MAX;
    write_hour(&db, L + HOUR_MS, &[big2], NOW, L).unwrap();
    let hour = rollup_rows(&db, "hour", L).unwrap();
    assert_eq!(
        (hour[0].requests, hour[0].bytes, hour[0].c5xx),
        (i64::MAX, i64::MAX, i64::MAX)
    );
    let day = rollup_rows(&db, "day", L - L % DAY_MS).unwrap();
    assert_eq!((day[0].requests, day[0].hours), (i64::MAX, 2));
    // An hour that is not whole is refused and nothing is written.
    assert!(write_hour(&db, L + 1, &[big], NOW, L).is_err());
}

#[test]
fn a_first_pass_reads_the_newest_hour_then_catches_up_oldest_first_for_24_hours() {
    let g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_backfill", &fake, fixture_zones());
    for _ in 0..28 {
        run(c.pass(NOW));
    }
    let froms: Vec<String> = fake.zone_requests().iter().map(from_of).collect();
    let hour = |n: u64| hour_text(L - n * HOUR_MS).unwrap();
    assert_eq!(froms[0], hour(0));
    for (i, from) in froms[1..24].iter().enumerate() {
        assert_eq!(*from, hour(23 - i as u64), "pass {}", i + 2);
    }
    assert_eq!(CATCH_UP_HOURS, 24);
    assert!(froms[24..].iter().all(|f| *f == hour(0)));
    assert_eq!(marker(&db), Some((L + HOUR_MS).to_string()));
    for n in 0..24 {
        assert!(
            !rollup_rows(&db, "hour", L - n * HOUR_MS)
                .unwrap()
                .is_empty()
        );
    }
    assert!(
        rollup_rows(&db, "hour", L - 24 * HOUR_MS)
            .unwrap()
            .is_empty()
    );
    let log = g.log();
    assert_eq!(count(&log, "catching up on Cloudflare zone hours"), 1);
    assert_eq!(count(&log, "caught up on Cloudflare zone hours"), 1);
    // The snapshot never described a catch-up hour and never moved back.
    assert_eq!(body(&db)["start_ms"], L);
    // The R2 marker is its own and moved the same way.
    assert_eq!(db.meta(R2_MARKER).unwrap(), marker(&db));
    assert_ne!(R2_MARKER, NEXT_HOUR_KEY);
    assert_eq!(NEXT_HOUR_KEY, "cloudflare.zones.next_hour_ms");
}

#[test]
fn a_good_answer_with_no_zone_in_it_is_a_good_pass_and_moves_the_marker() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_empty_answer", &fake, vec![za()]);
    fake.set_zones(Ok(answer_of(&[])));
    // Catch up: the marker is the lowest hour, and moves once the first
    // (newest) hour has been read.
    run(c.pass(NOW));
    assert_eq!(snapshot(&db).error, None);
    assert_eq!(body(&db)["zones"], json!([]));
    run(c.pass(NOW));
    assert_eq!(marker(&db), Some((L - 22 * HOUR_MS).to_string()));
    assert!(rollup_rows(&db, "hour", L).unwrap().is_empty());
}

// ---- failures ----

fn every_error() -> Vec<Reply> {
    vec![
        Err(SourceError::Unavailable("HTTP 503".into())),
        Err(SourceError::RateLimited { retry_after: None }),
        Err(SourceError::Refused(
            "graphql: 1 error(s), codes [authz]".into(),
        )),
        Err(SourceError::Malformed(
            "httpRequests1hGroups: sum.bytes is missing".into(),
        )),
        // A zone that was not asked, a bad tag, a repeat, a bad number.
        Ok(answer_of(&[(zb(), 1, 1, vec![])])),
        Ok(answer_of(&[("nope".into(), 1, 1, vec![])])),
        Ok(answer_of(&[(za(), 1, 1, vec![]), (za(), 1, 1, vec![])])),
        Ok(GraphqlAnswer {
            data: json!({"viewer": {"zones": [{"zoneTag": za(), "httpRequests1hGroups": [{"sum": {"requests": "x", "bytes": 1}}]}]}}),
        }),
    ]
}

#[test]
fn a_failed_read_keeps_the_values_records_the_error_and_goes_stale_after_three_intervals() {
    let g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_failure", &fake, vec![za()]);
    fake.set_zones(Ok(answer_of(&[(za(), 9, 90, vec![(200, 9)])])));
    run(c.pass(NOW));
    let before = snapshot(&db);
    let rows = rollup_rows(&db, "hour", L).unwrap();
    let marker_before = marker(&db);
    let r2_before = db.snapshot(SOURCE, R2_KEY).unwrap().unwrap();
    for (n, reply) in every_error().into_iter().enumerate() {
        let at = NOW + 1000 * (n as u64 + 1);
        fake.set_zones(reply.clone());
        run(c.pass(at));
        let after = snapshot(&db);
        assert_eq!(after.body, before.body, "{reply:?}");
        assert_eq!(after.fetched_at_ms, before.fetched_at_ms);
        let error = after.error.clone().expect("an error");
        assert_eq!(after.error_at_ms, Some(at as i64));
        assert!(!error.contains(&za()) && !error.contains(&zb()), "{error}");
        assert_eq!(rollup_rows(&db, "hour", L).unwrap(), rows);
        assert_eq!(marker(&db), marker_before);
        // R2 went on well.
        let r2 = db.snapshot(SOURCE, R2_KEY).unwrap().unwrap();
        assert_eq!(r2.error, None);
        assert_eq!(r2.fetched_at_ms, Some(at as i64));
    }
    assert_eq!(r2_before.error, None);
    assert_eq!(
        count(&g.log(), "cannot read Cloudflare's zone analytics"),
        1
    );
    let interval = stream::Intervals::default().get(SOURCE).unwrap();
    let fetched = before.fetched_at_ms.unwrap();
    assert!(!is_stale(fetched, NOW + 900_000, interval));
    assert!(is_stale(fetched, NOW + 900_001, interval));
    // A later good pass clears the error and says so once.
    fake.set_zones(Ok(answer_of(&[(za(), 9, 90, vec![(200, 9)])])));
    run(c.pass(NOW + 600_000));
    let healed = snapshot(&db);
    assert_eq!((healed.error, healed.error_at_ms), (None, None));
    let infos = g
        .log()
        .lines()
        .filter(|l| l.contains(" INFO ") && l.contains("read Cloudflare's zone analytics"))
        .count();
    assert_eq!(infos, 2);
}

#[test]
fn a_first_pass_that_fails_leaves_an_error_and_no_body() {
    let _g = begin();
    let fake = Fake::new();
    fake.set_zones(Err(SourceError::Refused(
        "graphql: 1 error(s), codes [authz]".into(),
    )));
    let (mut c, db) = collector("cfz_first_fail", &fake, vec![za()]);
    run(c.pass(NOW));
    let snap = snapshot(&db);
    assert_eq!((snap.body, snap.fetched_at_ms), (None, None));
    assert!(snap.error.is_some());
    assert_eq!(marker(&db), None);
    // R2 is fine.
    assert_eq!(db.snapshot(SOURCE, R2_KEY).unwrap().unwrap().error, None);
}

#[test]
fn an_r2_failure_leaves_the_zones_and_a_zone_failure_leaves_r2() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_independent", &fake, fixture_zones());
    run(c.pass(NOW));
    let zones_before = snapshot(&db);
    let r2_before = db.snapshot(SOURCE, R2_KEY).unwrap().unwrap();
    let r2_marker = db.meta(R2_MARKER).unwrap();
    let zone_marker = marker(&db);
    // R2 fails.
    fake.set_r2(Err(SourceError::Unavailable("HTTP 503".into())));
    run(c.pass(NOW + 1000));
    assert!(
        db.snapshot(SOURCE, R2_KEY)
            .unwrap()
            .unwrap()
            .error
            .is_some()
    );
    assert_eq!(snapshot(&db).error, None);
    assert_ne!(marker(&db), zone_marker, "the zone marker moved on its own");
    assert_eq!(db.meta(R2_MARKER).unwrap(), r2_marker);
    // The zones fail, R2 heals.
    fake.set_r2(Ok(r2_answer()));
    fake.set_zones(Err(SourceError::Unavailable("HTTP 503".into())));
    let zone_marker = marker(&db);
    let r2_marker = db.meta(R2_MARKER).unwrap();
    run(c.pass(NOW + 2000));
    assert_eq!(db.snapshot(SOURCE, R2_KEY).unwrap().unwrap().error, None);
    assert!(snapshot(&db).error.is_some());
    assert_eq!(marker(&db), zone_marker);
    assert_ne!(db.meta(R2_MARKER).unwrap(), r2_marker);
    assert!(zones_before.body.is_some() && r2_before.body.is_some());
}

#[test]
fn a_snapshot_that_cannot_be_stored_records_the_failure() {
    let g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_put_fail", &fake, vec![za()]);
    rusqlite::Connection::open(
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("cfz_put_fail")
            .join("hub.sqlite3"),
    )
    .unwrap()
    .execute_batch(
        "CREATE TRIGGER no_body BEFORE INSERT ON snapshots WHEN NEW.body IS NOT NULL \
             BEGIN SELECT RAISE(ABORT, 'no'); END;",
    )
    .unwrap();
    fake.set_zones(Ok(answer_of(&[(za(), 1, 1, vec![(200, 1)])])));
    run(c.pass(NOW));
    let snap = snapshot(&db);
    assert_eq!(snap.body, None);
    assert!(snap.error.unwrap().contains("cannot store the snapshot"));
    assert!(
        g.log()
            .contains("cannot store the Cloudflare zone snapshot")
    );
}

#[test]
fn a_zone_missing_from_the_answer_is_warned_once_with_a_number() {
    let g = begin();
    let fake = Fake::new();
    let (mut c, _db) = collector("cfz_missing", &fake, fixture_zones());
    for n in 0..3 {
        run(c.pass(NOW + n));
    }
    let log = g.log();
    assert_eq!(
        count(
            &log,
            "zones that were asked for are not in Cloudflare's answer"
        ),
        1
    );
    assert!(log.contains("missing=1"));
}

#[test]
fn a_dataset_at_its_row_limit_warns_once_naming_the_dataset() {
    let g = begin();
    let fake = Fake::new();
    let (mut c, _db) = collector("cfz_limit", &fake, vec![za()]);
    let rows: Vec<Value> = (0..ROW_LIMIT)
        .map(|_| json!({"sum": {"requests": 1, "bytes": 1, "responseStatusMap": null}}))
        .collect();
    fake.set_zones(Ok(GraphqlAnswer {
        data: json!({"viewer": {"zones": [{"zoneTag": za(), "httpRequests1hGroups": rows}]}}),
    }));
    for n in 0..3 {
        run(c.pass(NOW + n));
    }
    let log = g.log();
    assert_eq!(count(&log, "came back at its row limit"), 1);
    assert!(log.contains("httpRequests1hGroups"));
}

#[test]
fn a_clock_outside_the_range_sends_no_zone_request_and_records_one_error() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_clock", &fake, vec![za()]);
    run(c.pass(1000));
    assert!(fake.zone_requests().is_empty());
    assert!(snapshot(&db).error.is_some());
}

#[test]
fn no_log_error_row_or_debug_holds_a_planted_id_token_or_query() {
    let g = begin();
    let fake = Fake::new();
    let with_name = vec![named(za(), "planted.example.com"), plain(&[zb()]).remove(0)];
    let db = Db::open(&db_path("cfz_leaks")).unwrap();
    let mut c =
        CloudflareCollector::new(fake.clone(), db.clone(), account()).with_zones(with_name.clone());
    fake.set_zones(Ok(answer_of(&[(za(), 4, 40, vec![(200, 4)])])));
    run(c.pass(NOW)); // good, with a missing zone, and the start of a catch-up
    run(c.pass(NOW));
    for (n, reply) in every_error().into_iter().enumerate() {
        fake.set_zones(reply);
        run(c.pass(NOW + 1000 * (n as u64 + 1)));
    }
    // Everything the hub wrote that is not a row or a snapshot body.
    let meta: Vec<String> = ["cloudflare.zones.next_hour_ms", R2_MARKER]
        .iter()
        .filter_map(|k| db.meta(k).unwrap())
        .collect();
    let error = snapshot(&db).error.unwrap_or_default();
    let secrets = [
        za(),
        zb(),
        account(),
        token_text(),
        "planted.example.com".to_string(),
    ];
    let mut debug = format!("{c:?} {:?}", ZonesPass::new(db.clone(), with_name.clone()));
    debug.push_str(&format!("{:?}", record(&za(), L, 1)));
    for row in rollup_rows(&db, "hour", L).unwrap() {
        debug.push_str(&format!("{row:?}"));
    }
    let config = Config::parse(
        &format!(
            "{}\n[cloudflare]\naccount_id = \"{}\"\n\
             zones = [{{ id = \"{}\", name = \"planted.example.com\" }}, \"{}\"]\n",
            common::config_text(&db_path("cfz_leaks_cfg")),
            account(),
            za(),
            zb()
        ),
        "t.toml",
    )
    .unwrap();
    let debug_config = format!("{config:?} {:?}", config.cloudflare);
    assert!(debug_config.contains("<set>"));
    let log = g.log();
    for secret in &secrets {
        for (what, text) in [
            ("log", &log),
            ("error", &error),
            ("debug", &debug),
            ("config debug", &debug_config),
            ("meta", &meta.join(" ")),
        ] {
            assert!(!text.contains(secret.as_str()), "{what} holds a secret");
        }
    }
    assert!(!log.contains("zoneTag_in"));
    // The ids are in the rows and the snapshot body, and nowhere else; the
    // name is in the snapshot body only.
    let body = snapshot(&db).body.unwrap();
    assert!(body.contains(&za()));
    assert!(body.contains("planted.example.com"));
}

#[test]
fn the_snapshot_lists_only_the_configured_zones_and_the_rollups_keep_the_rest() {
    let _g = begin();
    let fake = Fake::new();
    let (mut c, db) = collector("cfz_retain", &fake, vec![za(), zb()]);
    // A zone that is no longer configured has a row at the newest hour, and the
    // marker says the pass reads that same hour.
    write_hour(&db, L, &[record(&fc(), L, 9)], NOW, L).unwrap();
    fake.set_zones(Ok(answer_of(&[
        (za(), 4, 40, vec![(200, 4)]),
        (zb(), 5, 50, vec![(200, 5)]),
    ])));
    run(c.pass(NOW));
    let b = body(&db);
    let listed: Vec<&str> = b["zones"]
        .as_array()
        .unwrap()
        .iter()
        .map(|z| z["zone"].as_str().unwrap())
        .collect();
    let (a, bb) = (za(), zb());
    assert_eq!(listed, {
        let mut v = vec![a.as_str(), bb.as_str()];
        v.sort_unstable();
        v
    });
    assert_eq!(b["start_ms"], L);
    let rows = rollup_rows(&db, "hour", L).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().any(|r| r.zone == fc() && r.requests == 9));
}

// ---- the names ----

#[test]
fn seven_zones_with_no_name_have_a_null_name_in_the_snapshot() {
    let _g = begin();
    let ids: Vec<String> = (0..7).map(|i| format!("{i:032x}")).collect();
    let rows: Vec<ZoneRow> = ids
        .iter()
        .map(|id| (id.clone(), 1, 10, vec![(200, 1)]))
        .collect();
    let fake = Fake::new();
    fake.set_zones(Ok(answer_of(&rows)));
    let (mut c, db) = collector("cfz_plain_seven", &fake, ids);
    run(c.pass(NOW));
    let b = body(&db);
    let zones = b["zones"].as_array().unwrap();
    assert_eq!(zones.len(), 7);
    for z in zones {
        assert_eq!(z.as_object().unwrap().get("name"), Some(&Value::Null));
    }
}

#[test]
fn new_names_show_at_the_next_good_pass_after_a_restart() {
    let _g = begin();
    let fake = Fake::new();
    let db = Db::open(&db_path("cfz_rename")).unwrap();
    let start = |zones: Vec<Zone>| {
        CloudflareCollector::new(fake.clone(), db.clone(), account()).with_zones(zones)
    };
    let names = |db: &Db| -> Vec<Value> {
        body(db)["zones"]
            .as_array()
            .unwrap()
            .iter()
            .map(|z| z["name"].clone())
            .collect()
    };
    run(start(plain(&fixture_zones())).pass(NOW));
    assert_eq!(names(&db), [Value::Null, Value::Null]);
    let mut zones = plain(&fixture_zones());
    zones[1] = named(fb(), "example.com");
    let mut c = start(zones);
    // A failed read keeps the old body.
    fake.set_zones(Err(SourceError::Unavailable("HTTP 503".into())));
    run(c.pass(NOW + 1000));
    assert_eq!(names(&db), [Value::Null, Value::Null]);
    fake.set_zones(Ok(zones_answer()));
    run(c.pass(NOW + 2000));
    assert_eq!(names(&db), [Value::Null, json!("example.com")]);
}

#[test]
fn the_zone_request_is_the_same_bytes_with_and_without_names() {
    let _g = begin();
    let send = |test: &str, zones: Vec<Zone>| {
        let wire = CountWire {
            sent: Arc::new(AtomicU64::new(0)),
            zone_asks: Arc::new(AtomicU64::new(0)),
            zone_bodies: Arc::default(),
        };
        let client = HttpCloudflare::with_wire(
            AnalyticsToken::new(&token_text()).unwrap(),
            wire.clone(),
            Arc::new(|| NOW / 1000),
        );
        let db = Db::open(&db_path(test)).unwrap();
        let mut c = CloudflareCollector::new(client, db, account()).with_zones(zones);
        run(c.pass(NOW));
        std::mem::take(&mut *wire.zone_bodies.lock().unwrap())
    };
    let without = send("cfz_bytes_plain", plain(&[fa(), fb()]));
    let with = send(
        "cfz_bytes_named",
        vec![named(fa(), "example.com"), named(fb(), "www.example.com")],
    );
    assert_eq!(without.len(), 1);
    assert_eq!(without, with);
}

// ---- the stream and start-up ----

#[test]
fn the_zones_snapshot_is_on_the_traffic_topic() {
    assert_eq!(stream::topic(SOURCE, "zones"), Some("traffic"));
    assert_eq!(stream::topic(SOURCE, "r2"), Some("storage"));
    assert_eq!(stream::topic(SOURCE, "other"), None);
    assert_eq!(KEY, "zones");
}

fn config_for(name: &str, zones: &[String]) -> Config {
    let mut text = common::config_text(&db_path(name));
    text.push_str(&format!("\n[cloudflare]\naccount_id = \"{}\"\n", account()));
    if !zones.is_empty() {
        let list: Vec<String> = zones.iter().map(|z| format!("\"{z}\"")).collect();
        text.push_str(&format!("zones = [{}]\n", list.join(", ")));
    }
    Config::parse(&text, "t.toml").unwrap()
}

fn secrets_with_token() -> Secrets {
    Secrets::from_lookup(|k| (k == CLOUDFLARE_TOKEN_VAR).then(token_text)).unwrap()
}

#[test]
fn start_up_builds_the_zone_pass_only_with_zones_and_prunes_a_leftover_snapshot_without() {
    let g = begin();
    for zones in [vec![za(), zb()], Vec::new()] {
        let name = format!("cfz_startup_{}", zones.len());
        let config = config_for(&name, &zones);
        {
            let db = Db::open(&db_path(&name)).unwrap();
            db.put_snapshot(SOURCE, R2_KEY, "{}", 1).unwrap();
            db.put_snapshot(SOURCE, KEY, "{}", 1).unwrap();
        }
        let hub = hub::startup_with(
            &config,
            &secrets_with_token(),
            common::TestClock::new(NOW),
            common::FakeRandom::new(),
        )
        .map_err(|e| e.to_string())
        .unwrap();
        assert!(hub.runs_cloudflare());
        assert_eq!(hub.cloudflare_zones(), zones.len());
        assert!(hub.db.snapshot(SOURCE, R2_KEY).unwrap().is_some());
        assert_eq!(
            hub.db.snapshot(SOURCE, KEY).unwrap().is_some(),
            !zones.is_empty()
        );
    }
    let log = g.log();
    assert_eq!(
        count(&log, "the Cloudflare request collector reads zones"),
        1
    );
    assert!(log.contains("zones=2"));
    assert_eq!(count(&log, "no zones are set"), 1);
    for secret in [za(), zb(), account(), token_text()] {
        assert!(!log.contains(&secret));
    }
}
