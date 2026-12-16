//! The trend routes of the storage and traffic screens (P4-04): read-only
//! `GET /api/storage/trend` and `GET /api/traffic/trend`. **Proposed**: the
//! paths, the window and the caps.
//!
//! The snapshots carry the newest hour only. A trend needs the rollups, so
//! these routes read `storage_rollups` (migration 7) and `traffic_rollups`
//! (migration 8) and answer a fixed shape of bounded size:
//!
//! - day rows from the start of the UTC day [`TREND_DAYS`] - 1 days before
//!   the clock's day, hour rows from [`TREND_HOURS`] hours before the clock's
//!   hour, both measured from the hub's clock;
//! - at most [`MAX_TREND_BUCKETS`] buckets, and only the zones the config
//!   lists;
//! - no query parameter: any query string, an empty one included, is a `400`.
//!
//! The SQL text is fixed and every value is a bound parameter. Nothing here
//! logs an id, a bucket name or a zone: the one log line is fixed text. A GET
//! is not a write, so it is never audited.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rusqlite::params;
use serde::Serialize;

use crate::db::Db;
use crate::storage::{DAY_MS, HOUR_MS, Provider, day_start, sat};
use crate::stream::Clock;

/// Day rows in an answer, the current (partial) day included.
pub const TREND_DAYS: u64 = 30;
/// Hour rows in an answer.
pub const TREND_HOURS: u64 = 48;
/// Buckets in the storage answer; the first by name stay.
pub const MAX_TREND_BUCKETS: usize = 64;
/// A hard `LIMIT` on the rows one query reads.
pub const MAX_TREND_ROWS: i64 = 20_000;

/// What the routes read.
pub struct Trends {
    db: Db,
    clock: Arc<dyn Clock>,
    zones: Vec<String>,
}

impl Trends {
    pub fn new(db: Db, clock: Arc<dyn Clock>, zones: Vec<String>) -> Self {
        Self { db, clock, zones }
    }

    /// `(first day start, first hour start)` of the window at the clock's time.
    fn window(&self) -> (i64, i64) {
        let now = self.clock.now_ms();
        let day = day_start(now).saturating_sub((TREND_DAYS - 1) * DAY_MS);
        let hour = (now - now % HOUR_MS).saturating_sub(TREND_HOURS * HOUR_MS);
        (sat(day), sat(hour))
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct StoragePoint {
    pub start_ms: i64,
    pub hours: i64,
    pub bytes: Option<i64>,
    pub objects: Option<i64>,
    pub operations_total: u64,
    pub download_bytes: i64,
    pub upload_bytes: i64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct BucketTrend {
    pub bucket: String,
    pub day: Vec<StoragePoint>,
    pub hour: Vec<StoragePoint>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct StorageTrend {
    pub days: u64,
    pub hours: u64,
    pub truncated: bool,
    pub buckets: Vec<BucketTrend>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct TrafficPoint {
    pub start_ms: i64,
    pub hours: i64,
    pub requests: i64,
    pub bytes: i64,
    #[serde(rename = "1xx")]
    pub c1xx: i64,
    #[serde(rename = "2xx")]
    pub c2xx: i64,
    #[serde(rename = "3xx")]
    pub c3xx: i64,
    #[serde(rename = "4xx")]
    pub c4xx: i64,
    #[serde(rename = "5xx")]
    pub c5xx: i64,
    pub other: i64,
}

/// Written by hand: a zone id is not printed.
#[derive(Serialize, PartialEq)]
pub struct ZoneTrend {
    pub zone: String,
    pub day: Vec<TrafficPoint>,
    pub hour: Vec<TrafficPoint>,
}

impl std::fmt::Debug for ZoneTrend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZoneTrend")
            .field("zone", &format_args!("<set>"))
            .field("day", &self.day)
            .field("hour", &self.hour)
            .finish()
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct TrafficTrend {
    pub days: u64,
    pub hours: u64,
    pub zones: Vec<ZoneTrend>,
}

const STORAGE_ERROR: &str = "cannot read the storage rollups";
const TRAFFIC_ERROR: &str = "cannot read the traffic rollups";

/// The storage answer at the clock's time. Errors are fixed text.
pub fn storage_trend(t: &Trends) -> Result<StorageTrend, &'static str> {
    let (day_lo, hour_lo) = t.window();
    let conn = t.db.lock();
    let mut stmt = conn
        .prepare(
            "SELECT bucket, grain, start_ms, hours, bytes, objects, download_bytes, \
             upload_bytes, operations FROM storage_rollups \
             WHERE provider = ?1 AND ((grain = 'day' AND start_ms >= ?2) \
             OR (grain = 'hour' AND start_ms >= ?3)) \
             ORDER BY bucket, grain, start_ms LIMIT ?4",
        )
        .map_err(|_| STORAGE_ERROR)?;
    let rows = stmt
        .query_map(
            params![Provider::R2.as_str(), day_lo, hour_lo, MAX_TREND_ROWS],
            |r| {
                let ops: String = r.get(8)?;
                let ops: BTreeMap<String, u64> = serde_json::from_str(&ops).unwrap_or_default();
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    StoragePoint {
                        start_ms: r.get(2)?,
                        hours: r.get(3)?,
                        bytes: r.get(4)?,
                        objects: r.get(5)?,
                        operations_total: ops.values().fold(0u64, |s, n| s.saturating_add(*n)),
                        download_bytes: r.get(6)?,
                        upload_bytes: r.get(7)?,
                    },
                ))
            },
        )
        .map_err(|_| STORAGE_ERROR)?;
    let mut buckets: BTreeMap<String, BucketTrend> = BTreeMap::new();
    let mut read = 0i64;
    for row in rows {
        let (bucket, grain, point) = row.map_err(|_| STORAGE_ERROR)?;
        read += 1;
        let entry = buckets
            .entry(bucket.clone())
            .or_insert_with(|| BucketTrend {
                bucket,
                day: Vec::new(),
                hour: Vec::new(),
            });
        if grain == "day" {
            entry.day.push(point);
        } else {
            entry.hour.push(point);
        }
    }
    let mut truncated = read >= MAX_TREND_ROWS;
    let mut list: Vec<BucketTrend> = buckets.into_values().collect();
    if list.len() > MAX_TREND_BUCKETS {
        list.truncate(MAX_TREND_BUCKETS);
        truncated = true;
    }
    Ok(StorageTrend {
        days: TREND_DAYS,
        hours: TREND_HOURS,
        truncated,
        buckets: list,
    })
}

/// The traffic answer at the clock's time, for the configured zones only.
pub fn traffic_trend(t: &Trends) -> Result<TrafficTrend, &'static str> {
    let (day_lo, hour_lo) = t.window();
    let mut ids: Vec<&String> = t.zones.iter().collect();
    ids.sort();
    ids.dedup();
    let conn = t.db.lock();
    let mut stmt = conn
        .prepare(
            "SELECT grain, start_ms, hours, requests, bytes, status_1xx, status_2xx, \
             status_3xx, status_4xx, status_5xx, status_other FROM traffic_rollups \
             WHERE zone = ?1 AND ((grain = 'day' AND start_ms >= ?2) \
             OR (grain = 'hour' AND start_ms >= ?3)) \
             ORDER BY grain, start_ms LIMIT ?4",
        )
        .map_err(|_| TRAFFIC_ERROR)?;
    let mut zones = Vec::new();
    for id in ids {
        let rows = stmt
            .query_map(params![id, day_lo, hour_lo, MAX_TREND_ROWS], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    TrafficPoint {
                        start_ms: r.get(1)?,
                        hours: r.get(2)?,
                        requests: r.get(3)?,
                        bytes: r.get(4)?,
                        c1xx: r.get(5)?,
                        c2xx: r.get(6)?,
                        c3xx: r.get(7)?,
                        c4xx: r.get(8)?,
                        c5xx: r.get(9)?,
                        other: r.get(10)?,
                    },
                ))
            })
            .map_err(|_| TRAFFIC_ERROR)?;
        let mut zone = ZoneTrend {
            zone: id.clone(),
            day: Vec::new(),
            hour: Vec::new(),
        };
        for row in rows {
            let (grain, point) = row.map_err(|_| TRAFFIC_ERROR)?;
            if grain == "day" {
                zone.day.push(point);
            } else {
                zone.hour.push(point);
            }
        }
        zones.push(zone);
    }
    Ok(TrafficTrend {
        days: TREND_DAYS,
        hours: TREND_HOURS,
        zones,
    })
}

fn unavailable() -> Response {
    tracing::error!("cannot read the trend rollups");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "the trend is not available",
    )
        .into_response()
}

fn reply<T: Serialize>(result: Result<T, &'static str>) -> Response {
    let Ok(body) = result else {
        return unavailable();
    };
    match serde_json::to_string(&body) {
        Ok(text) => (
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )],
            text,
        )
            .into_response(),
        Err(_) => unavailable(),
    }
}

async fn handle<T, F>(state: Arc<Trends>, uri: Uri, read: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&Trends) -> Result<T, &'static str> + Send + 'static,
{
    // No query parameter exists: any query part, an empty one too, is refused.
    if uri.query().is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match tokio::task::spawn_blocking(move || read(&state)).await {
        Ok(result) => reply(result),
        Err(_) => unavailable(),
    }
}

async fn storage_handler(State(t): State<Arc<Trends>>, uri: Uri) -> Response {
    handle(t, uri, storage_trend_of).await
}

async fn traffic_handler(State(t): State<Arc<Trends>>, uri: Uri) -> Response {
    handle(t, uri, traffic_trend_of).await
}

fn storage_trend_of(t: &Trends) -> Result<StorageTrend, &'static str> {
    storage_trend(t)
}

fn traffic_trend_of(t: &Trends) -> Result<TrafficTrend, &'static str> {
    traffic_trend(t)
}

/// The two read routes, for the main listener, under the session guard.
pub fn router(trends: Arc<Trends>) -> Router {
    Router::new()
        .route("/api/storage/trend", get(storage_handler))
        .route("/api/traffic/trend", get(traffic_handler))
        .with_state(trends)
}
