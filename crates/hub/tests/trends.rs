//! P4-04: the trend routes `GET /api/storage/trend` and `GET /api/traffic/trend`.
//! Rows are seeded through `storage::write_hour` and `traffic::write_hour`; the
//! hub is started with `startup_with`, a fake clock and a signed-in session.
//! No network.

mod common;

use std::collections::BTreeSet;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

use axum::http::StatusCode;
use hub::config::Config;
use hub::storage::{self, DAY_MS, Egress, HOUR_MS, Period, Provider, StorageRecord, day_start};
use hub::traffic::{self, StatusClasses, TrafficRecord};
use rusqlite::Connection;
use serde_json::{Value, json};

use common::{FakeRandom, T0, TestClock, get_as, post_as, send};

/// Mixed hex, made at run time.
fn za() -> String {
    "ab12".repeat(8)
}
fn zb() -> String {
    "cd34".repeat(8)
}
fn zc() -> String {
    "ef56".repeat(8)
}
fn account() -> String {
    "12ab".repeat(8)
}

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

fn log_text() -> String {
    String::from_utf8_lossy(&log_buffer().lock().unwrap()).into_owned()
}

struct Rig {
    hub: hub::Hub,
    cookie: String,
    db_path: std::path::PathBuf,
}

async fn rig(name: &str, with_cloudflare: bool) -> Rig {
    log_buffer();
    let dir = common::test_dir(name);
    let db_path = dir.join("hub.sqlite3");
    let mut text = common::config_text(&db_path) + &common::auth_config_text();
    if with_cloudflare {
        text += &format!(
            "\n[cloudflare]\naccount_id = \"{}\"\n\
             zones = [{{ id = \"{}\", name = \"example.com\" }}, \"{}\"]\n",
            account(),
            za(),
            zb()
        );
    }
    let config = Config::parse(&text, "t").unwrap();
    let clock: Arc<TestClock> = TestClock::new(T0);
    let hub = hub::startup_with(
        &config,
        &common::secrets_with_setup_code(),
        clock,
        FakeRandom::new(),
    )
    .unwrap();
    let cookie = common::sign_in(&hub).await;
    Rig {
        hub,
        cookie,
        db_path,
    }
}

impl Rig {
    fn audit_rows(&self) -> i64 {
        Connection::open(&self.db_path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM audit", [], |r| r.get(0))
            .unwrap()
    }

    async fn get(&self, path: &str) -> common::Reply {
        get_as(&self.hub.public, path, Some(&self.cookie)).await
    }
}

fn hour_of(ms: u64) -> u64 {
    ms - ms % HOUR_MS
}

fn s_record(bucket: &str, hour: u64, bytes: u64, ops: &[(&str, u64)]) -> StorageRecord {
    StorageRecord {
        provider: Provider::R2,
        bucket: bucket.to_string(),
        bytes,
        objects: bytes / 10,
        operations: ops.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        egress: Egress {
            download_bytes: 7,
            upload_bytes: 3,
        },
        period: Period::new(hour, hour + HOUR_MS).unwrap(),
    }
}

fn put_storage(rig: &Rig, hour: u64, records: &[StorageRecord], sized: &[&str]) {
    let with_size: BTreeSet<String> = sized.iter().map(|s| s.to_string()).collect();
    storage::write_hour(
        &rig.hub.db,
        Provider::R2,
        hour,
        records,
        &with_size,
        T0,
        hour + HOUR_MS,
    )
    .unwrap();
}

fn t_record(zone: &str, hour: u64, requests: u64) -> TrafficRecord {
    let mut statuses = StatusClasses::default();
    statuses.add(200, requests);
    statuses.add(503, 1);
    TrafficRecord {
        zone: zone.to_string(),
        requests: requests + 1,
        bytes: requests * 100,
        statuses,
        period: Period::new(hour, hour + HOUR_MS).unwrap(),
    }
}

fn put_traffic(rig: &Rig, hour: u64, records: &[TrafficRecord]) {
    traffic::write_hour(&rig.hub.db, hour, records, T0, hour + HOUR_MS).unwrap();
}

#[tokio::test]
async fn without_a_session_both_routes_are_401_with_an_empty_body_and_admin_has_none() {
    let r = rig("trends_guard", true).await;
    for path in ["/api/storage/trend", "/api/traffic/trend"] {
        let res = get_as(&r.hub.public, path, None).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(res.body.is_empty(), "{path}");
        let res = get_as(&r.hub.admin, path, None).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn the_storage_answer_has_the_fixed_shape_ascending_nulls_kept_and_the_window() {
    let r = rig("trends_storage", true).await;
    let h0 = hour_of(T0);
    // Five hours up to now; the bucket has no size in the middle one.
    for k in (0..5u64).rev() {
        let hour = h0 - k * HOUR_MS;
        let sized: &[&str] = if k == 2 { &[] } else { &["alpha"] };
        put_storage(
            &r,
            hour,
            &[s_record(
                "alpha",
                hour,
                1000 + k,
                &[("GetObject", 5), ("PutObject", 2)],
            )],
            sized,
        );
    }
    // Older than the 48 hours: its hour row is out, and its day row is out when
    // the day is older than 30 days.
    put_storage(
        &r,
        h0 - 49 * HOUR_MS,
        &[s_record("alpha", h0 - 49 * HOUR_MS, 5, &[])],
        &["alpha"],
    );
    put_storage(
        &r,
        h0 - 40 * DAY_MS,
        &[s_record("alpha", h0 - 40 * DAY_MS, 6, &[])],
        &["alpha"],
    );
    let res = r.get("/api/storage/trend").await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.headers["content-type"], "application/json");
    assert_eq!(res.headers["cache-control"], "no-store");
    let v = res.json();
    assert_eq!(
        (v["days"].clone(), v["hours"].clone()),
        (json!(30), json!(48))
    );
    assert_eq!(v["truncated"], json!(false));
    let buckets = v["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 1);
    let b = &buckets[0];
    assert_eq!(b["bucket"], "alpha");
    let hours: Vec<i64> = b["hour"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["start_ms"].as_i64().unwrap())
        .collect();
    let want: Vec<i64> = (0..5u64)
        .rev()
        .map(|k| i64::try_from(h0 - k * HOUR_MS).unwrap())
        .collect();
    assert_eq!(hours, want);
    // Exact shape of one point, and the null.
    assert_eq!(
        b["hour"][4],
        json!({
            "start_ms": h0,
            "hours": 1,
            "bytes": 1000,
            "objects": 100,
            "operations_total": 7,
            "download_bytes": 7,
            "upload_bytes": 3,
        })
    );
    assert_eq!(b["hour"][2]["bytes"], Value::Null);
    assert_eq!(b["hour"][2]["objects"], Value::Null);
    // Day rows: the day of the clock (and the day before, when the five hours
    // cross midnight) and never the 40-day-old one.
    let day_now = i64::try_from(day_start(T0)).unwrap();
    let days: Vec<i64> = b["day"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["start_ms"].as_i64().unwrap())
        .collect();
    assert!(days.contains(&day_now));
    let old = i64::try_from(day_start(h0 - 40 * DAY_MS)).unwrap();
    assert!(!days.contains(&old));
    assert!(days.windows(2).all(|w| w[0] < w[1]));
    // The 49-hour-old hour row is out, but it fed its day row.
    assert!(
        b["hour"].as_array().unwrap().iter().all(|p| {
            p["start_ms"].as_i64().unwrap() >= i64::try_from(h0 - 48 * HOUR_MS).unwrap()
        })
    );
}

#[tokio::test]
async fn more_than_64_buckets_give_64_and_truncated() {
    let r = rig("trends_cap", true).await;
    let h0 = hour_of(T0);
    let names: Vec<String> = (0..65).map(|i| format!("bucket-{i:03}")).collect();
    let records: Vec<StorageRecord> = names.iter().map(|n| s_record(n, h0, 10, &[])).collect();
    let sized: Vec<&str> = names.iter().map(String::as_str).collect();
    put_storage(&r, h0, &records, &sized);
    let v = r.get("/api/storage/trend").await.json();
    assert_eq!(v["truncated"], json!(true));
    let got: Vec<&str> = v["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["bucket"].as_str().unwrap())
        .collect();
    assert_eq!(got.len(), 64);
    assert_eq!(got[0], "bucket-000");
    assert_eq!(got[63], "bucket-063");
}

#[tokio::test]
async fn the_traffic_answer_has_the_fixed_shape_and_only_configured_zones() {
    let r = rig("trends_traffic", true).await;
    let h0 = hour_of(T0);
    for k in (0..3u64).rev() {
        let hour = h0 - k * HOUR_MS;
        put_traffic(
            &r,
            hour,
            &[
                t_record(&za(), hour, 10 + k),
                t_record(&zb(), hour, 1),
                t_record(&zc(), hour, 99),
            ],
        );
    }
    put_traffic(
        &r,
        h0 - 49 * HOUR_MS,
        &[t_record(&za(), h0 - 49 * HOUR_MS, 4)],
    );
    let res = r.get("/api/traffic/trend").await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.headers["content-type"], "application/json");
    let v = res.json();
    assert_eq!(
        (v["days"].clone(), v["hours"].clone()),
        (json!(30), json!(48))
    );
    let zones = v["zones"].as_array().unwrap();
    let ids: Vec<&str> = zones.iter().map(|z| z["zone"].as_str().unwrap()).collect();
    assert_eq!(ids, [za().as_str(), zb().as_str()]);
    // A configured name does not change the answer: it is in the snapshot only.
    for z in zones {
        let mut keys: Vec<&str> = z.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["day", "hour", "zone"]);
    }
    let a = &zones[0];
    let hours: Vec<i64> = a["hour"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["start_ms"].as_i64().unwrap())
        .collect();
    assert_eq!(hours.len(), 3);
    assert!(hours.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        a["hour"][2],
        json!({
            "start_ms": h0,
            "hours": 1,
            "requests": 11,
            "bytes": 1000,
            "1xx": 0,
            "2xx": 10,
            "3xx": 0,
            "4xx": 0,
            "5xx": 1,
            "other": 0,
        })
    );
    assert!(!a["day"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn without_a_cloudflare_table_the_traffic_answer_is_an_empty_list() {
    let r = rig("trends_none", false).await;
    let v = r.get("/api/traffic/trend").await.json();
    assert_eq!(v["zones"], json!([]));
    let v = r.get("/api/storage/trend").await.json();
    assert_eq!(v["buckets"], json!([]));
}

#[tokio::test]
async fn any_query_string_is_400_with_an_empty_body() {
    let r = rig("trends_query", true).await;
    for path in ["/api/storage/trend", "/api/traffic/trend"] {
        for q in ["?days=400", "?x=1'--", "?"] {
            let res = r.get(&format!("{path}{q}")).await;
            assert_eq!(res.status, StatusCode::BAD_REQUEST, "{path}{q}");
            assert!(res.body.is_empty(), "{path}{q}");
        }
    }
}

#[tokio::test]
async fn a_post_is_405_with_a_session_and_401_without_and_nothing_is_audited() {
    let r = rig("trends_post", true).await;
    let h0 = hour_of(T0);
    put_traffic(&r, h0, &[t_record(&za(), h0, 3)]);
    let before = r.audit_rows();
    for path in ["/api/storage/trend", "/api/traffic/trend"] {
        let res = post_as(&r.hub.public, path, Some(&r.cookie), &json!({})).await;
        assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
        let res = post_as(&r.hub.public, path, None, &json!({})).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{path}");
        // A GET is never audited, with a session or without.
        assert_eq!(r.get(path).await.status, StatusCode::OK);
        let res = send(
            &r.hub.public,
            "GET",
            path,
            &[("host", common::HOST)],
            vec![],
        )
        .await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(r.audit_rows(), before);
}

#[tokio::test]
async fn no_zone_id_reaches_the_log_not_even_when_the_database_fails() {
    let r = rig("trends_log", true).await;
    let h0 = hour_of(T0);
    put_traffic(&r, h0, &[t_record(&za(), h0, 3), t_record(&zb(), h0, 4)]);
    put_storage(&r, h0, &[s_record("alpha", h0, 10, &[])], &["alpha"]);
    for path in ["/api/storage/trend", "/api/traffic/trend"] {
        assert_eq!(r.get(path).await.status, StatusCode::OK);
    }
    // Break both tables, through a second connection to the same file.
    let conn = Connection::open(&r.db_path).unwrap();
    conn.execute_batch("DROP TABLE storage_rollups; DROP TABLE traffic_rollups;")
        .unwrap();
    for path in ["/api/storage/trend", "/api/traffic/trend"] {
        let res = r.get(path).await;
        assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(res.text(), "the trend is not available");
    }
    let log = log_text();
    assert!(log.contains("cannot read the trend rollups"));
    for id in [za(), zb(), zc(), account()] {
        assert!(!log.contains(&id));
    }
    assert!(!log.contains("alpha"));
}
