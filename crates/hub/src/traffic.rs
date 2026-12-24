//! Requests at the edge of a Cloudflare zone (P4-03).
//!
//! One [`TrafficRecord`] is one zone over one [`Period`]: requests, bytes and
//! the requests split by the class of the HTTP status the edge returned. The
//! record derives no `Serialize`: its stored form is the `traffic_rollups`
//! table (migration 8), written by [`write_hour`], and its streamed form is
//! the snapshot body of [`snapshot_body`]. It mirrors [`crate::storage`].
//!
//! A zone id is in the rows and the snapshot body, and a zone's configured name
//! is in the snapshot body; neither is anywhere else the hub writes: nothing in
//! this module logs.

use std::collections::BTreeMap;
use std::fmt;

use rusqlite::params;
use serde::Serialize;

use crate::db::Db;
use crate::storage::{DAY_MS, DAY_ROWS_KEEP_DAYS, HOUR_MS, HOUR_ROWS_KEEP_DAYS, Period};
use crate::storage::{day_start, sat};

/// The `meta` key of the next hour to read: the start of an hour, in
/// milliseconds, as digits. Independent of the R2 marker.
pub const NEXT_HOUR_KEY: &str = "cloudflare.zones.next_hour_ms";

/// Requests counted by the class of their HTTP status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusClasses {
    pub c1xx: u64,
    pub c2xx: u64,
    pub c3xx: u64,
    pub c4xx: u64,
    pub c5xx: u64,
    /// A status outside 100 to 599.
    pub other: u64,
}

impl StatusClasses {
    /// Adds `n` requests of the HTTP status `status`: 100 to 599 count by
    /// hundreds, anything else counts as `other`. Saturates.
    pub fn add(&mut self, status: u64, n: u64) {
        let slot = match status {
            100..=199 => &mut self.c1xx,
            200..=299 => &mut self.c2xx,
            300..=399 => &mut self.c3xx,
            400..=499 => &mut self.c4xx,
            500..=599 => &mut self.c5xx,
            _ => &mut self.other,
        };
        *slot = slot.saturating_add(n);
    }
}

/// One zone over one period.
#[derive(Clone, PartialEq, Eq)]
pub struct TrafficRecord {
    /// The zone id: 32 lower-case hex characters.
    pub zone: String,
    /// Requests the edge answered, cached or not.
    pub requests: u64,
    /// Bytes the edge sent to clients.
    pub bytes: u64,
    pub statuses: StatusClasses,
    pub period: Period,
}

/// One row of `traffic_rollups`, as read back.
#[derive(Clone, PartialEq, Eq)]
pub struct TrafficRow {
    pub zone: String,
    pub start_ms: i64,
    pub end_ms: i64,
    /// How many hours the row covers: 1 for an hour row.
    pub hours: i64,
    pub requests: i64,
    pub bytes: i64,
    pub c1xx: i64,
    pub c2xx: i64,
    pub c3xx: i64,
    pub c4xx: i64,
    pub c5xx: i64,
    pub other: i64,
}

// Written by hand so a zone id never reaches a log line or a failed assertion.
impl fmt::Debug for TrafficRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrafficRecord")
            .field("zone", &format_args!("<set>"))
            .field("requests", &self.requests)
            .field("bytes", &self.bytes)
            .field("statuses", &self.statuses)
            .field("period", &self.period)
            .finish()
    }
}

impl fmt::Debug for TrafficRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrafficRow")
            .field("zone", &format_args!("<set>"))
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("hours", &self.hours)
            .field("requests", &self.requests)
            .field("bytes", &self.bytes)
            .field("c1xx", &self.c1xx)
            .field("c2xx", &self.c2xx)
            .field("c3xx", &self.c3xx)
            .field("c4xx", &self.c4xx)
            .field("c5xx", &self.c5xx)
            .field("other", &self.other)
            .finish()
    }
}

/// Writes one UTC hour, in one transaction:
///
/// 1. the hour's rows of the zones in `records` are replaced (a zone not in
///    `records` keeps what it has);
/// 2. that UTC day's rows are made again from its hour rows: every column is
///    summed (saturating) and `hours` is the count;
/// 3. `next_hour_ms` is stored in `meta` under [`NEXT_HOUR_KEY`];
/// 4. hour rows older than [`HOUR_ROWS_KEEP_DAYS`] and day rows older than
///    [`DAY_ROWS_KEEP_DAYS`], by their start measured from `now_ms`, are
///    deleted.
///
/// Values above `i64::MAX` are stored as `i64::MAX`. `hour_start_ms` must be on
/// a whole UTC hour. Nothing is logged here.
pub fn write_hour(
    db: &Db,
    hour_start_ms: u64,
    records: &[TrafficRecord],
    now_ms: u64,
    next_hour_ms: u64,
) -> Result<(), String> {
    if !hour_start_ms.is_multiple_of(HOUR_MS) || hour_start_ms > i64::MAX as u64 - DAY_MS {
        return Err("the hour does not start on a whole hour".into());
    }
    let hour = sat(hour_start_ms);
    let hour_end = sat(hour_start_ms + HOUR_MS);
    let day = day_start(hour_start_ms);
    let (day_lo, day_hi) = (sat(day), sat(day + DAY_MS));
    let now = sat(now_ms);

    let mut conn = db.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for record in records {
        tx.execute(
            "DELETE FROM traffic_rollups WHERE zone = ?1 AND grain = 'hour' AND start_ms = ?2",
            params![record.zone, hour],
        )
        .map_err(|e| e.to_string())?;
        let s = &record.statuses;
        tx.execute(
            "INSERT INTO traffic_rollups (zone, grain, start_ms, end_ms, hours, requests, bytes, \
             status_1xx, status_2xx, status_3xx, status_4xx, status_5xx, status_other, \
             updated_at_ms) VALUES (?1, 'hour', ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                record.zone,
                hour,
                hour_end,
                sat(record.requests),
                sat(record.bytes),
                sat(s.c1xx),
                sat(s.c2xx),
                sat(s.c3xx),
                sat(s.c4xx),
                sat(s.c5xx),
                sat(s.other),
                now,
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    // The day again, from its hours.
    let mut days: BTreeMap<String, [i64; 9]> = BTreeMap::new();
    {
        let mut stmt = tx
            .prepare(
                "SELECT zone, requests, bytes, status_1xx, status_2xx, status_3xx, status_4xx, \
                 status_5xx, status_other FROM traffic_rollups \
                 WHERE grain = 'hour' AND start_ms >= ?1 AND start_ms < ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![day_lo, day_hi], |r| {
                let mut v = [0i64; 8];
                for (i, slot) in v.iter_mut().enumerate() {
                    *slot = r.get(i + 1)?;
                }
                Ok((r.get::<_, String>(0)?, v))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (zone, v) = row.map_err(|e| e.to_string())?;
            // The ninth slot counts hours; the first eight are the sums.
            let acc = days.entry(zone).or_insert([0; 9]);
            for (sum, n) in acc.iter_mut().zip(v) {
                *sum = sum.saturating_add(n);
            }
            acc[8] += 1;
        }
    }
    // Hour rows of a day sit under this one transaction, so a zone with hour
    // rows gets a day row and a zone with none has no day row to keep.
    tx.execute(
        "DELETE FROM traffic_rollups WHERE grain = 'day' AND start_ms = ?1",
        params![day_lo],
    )
    .map_err(|e| e.to_string())?;
    for (zone, v) in days {
        tx.execute(
            "INSERT INTO traffic_rollups (zone, grain, start_ms, end_ms, hours, requests, bytes, \
             status_1xx, status_2xx, status_3xx, status_4xx, status_5xx, status_other, \
             updated_at_ms) VALUES (?1, 'day', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                zone, day_lo, day_hi, v[8], v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], now,
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![NEXT_HOUR_KEY, next_hour_ms.to_string()],
    )
    .map_err(|e| e.to_string())?;

    let hour_cutoff = sat(now_ms.saturating_sub(HOUR_ROWS_KEEP_DAYS.saturating_mul(DAY_MS)));
    let day_cutoff = sat(now_ms.saturating_sub(DAY_ROWS_KEEP_DAYS.saturating_mul(DAY_MS)));
    tx.execute(
        "DELETE FROM traffic_rollups WHERE grain = 'hour' AND start_ms < ?1",
        params![hour_cutoff],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM traffic_rollups WHERE grain = 'day' AND start_ms < ?1",
        params![day_cutoff],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// The rows of one grain (`"hour"` or `"day"`) that start at `start_ms`,
/// sorted by zone.
pub fn rollup_rows(db: &Db, grain: &str, start_ms: u64) -> Result<Vec<TrafficRow>, String> {
    let conn = db.lock();
    let mut stmt = conn
        .prepare(
            "SELECT zone, start_ms, end_ms, hours, requests, bytes, status_1xx, status_2xx, \
             status_3xx, status_4xx, status_5xx, status_other FROM traffic_rollups \
             WHERE grain = ?1 AND start_ms = ?2 ORDER BY zone",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![grain, sat(start_ms)], |r| {
            Ok(TrafficRow {
                zone: r.get(0)?,
                start_ms: r.get(1)?,
                end_ms: r.get(2)?,
                hours: r.get(3)?,
                requests: r.get(4)?,
                bytes: r.get(5)?,
                c1xx: r.get(6)?,
                c2xx: r.get(7)?,
                c3xx: r.get(8)?,
                c4xx: r.get(9)?,
                c5xx: r.get(10)?,
                other: r.get(11)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

#[derive(Debug, Serialize)]
struct StatusBody {
    #[serde(rename = "1xx")]
    c1xx: i64,
    #[serde(rename = "2xx")]
    c2xx: i64,
    #[serde(rename = "3xx")]
    c3xx: i64,
    #[serde(rename = "4xx")]
    c4xx: i64,
    #[serde(rename = "5xx")]
    c5xx: i64,
    other: i64,
}

// No `Debug`: it would print the id and the name.
#[derive(Serialize)]
struct ZoneBody<'a> {
    zone: &'a str,
    /// The configured name, or null.
    name: Option<&'a str>,
    requests: i64,
    bytes: i64,
    statuses: StatusBody,
}

#[derive(Serialize)]
struct SnapshotBody<'a> {
    start_ms: i64,
    end_ms: i64,
    zones: Vec<ZoneBody<'a>>,
}

/// The body of the `cloudflare`/`zones` snapshot: the hour that starts at
/// `hour_start_ms` and its zones, sorted by id, each with its name from
/// `names` (by zone id). It holds no time from the hub's clock, so it changes
/// only when the data or the names do.
pub fn snapshot_body(
    hour_start_ms: u64,
    rows: &[TrafficRow],
    names: &BTreeMap<String, String>,
) -> String {
    let mut zones: Vec<ZoneBody<'_>> = rows
        .iter()
        .map(|r| ZoneBody {
            zone: &r.zone,
            name: names.get(&r.zone).map(String::as_str),
            requests: r.requests,
            bytes: r.bytes,
            statuses: StatusBody {
                c1xx: r.c1xx,
                c2xx: r.c2xx,
                c3xx: r.c3xx,
                c4xx: r.c4xx,
                c5xx: r.c5xx,
                other: r.other,
            },
        })
        .collect();
    zones.sort_by(|a, b| a.zone.cmp(b.zone));
    let body = SnapshotBody {
        start_ms: sat(hour_start_ms),
        end_ms: sat(hour_start_ms.saturating_add(HOUR_MS)),
        zones,
    };
    // Plain data: it cannot fail to serialise.
    serde_json::to_string(&body).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_count_by_hundreds_and_the_rest_is_other() {
        let mut s = StatusClasses::default();
        for (status, n) in [
            (99, 1),
            (100, 2),
            (199, 3),
            (200, 4),
            (301, 5),
            (404, 6),
            (499, 7),
            (503, 8),
            (599, 9),
            (600, 10),
            (0, 11),
        ] {
            s.add(status, n);
        }
        assert_eq!((s.c1xx, s.c2xx, s.c3xx), (5, 4, 5));
        assert_eq!((s.c4xx, s.c5xx, s.other), (13, 17, 22));
        s.add(200, u64::MAX);
        assert_eq!(s.c2xx, u64::MAX);
    }

    #[test]
    fn debug_shows_no_zone_id() {
        let id = "0123456789abcdef".repeat(2);
        let record = TrafficRecord {
            zone: id.clone(),
            requests: 1,
            bytes: 2,
            statuses: StatusClasses::default(),
            period: Period::new(0, 1).unwrap(),
        };
        let row = TrafficRow {
            zone: id.clone(),
            start_ms: 0,
            end_ms: 1,
            hours: 1,
            requests: 1,
            bytes: 2,
            c1xx: 0,
            c2xx: 0,
            c3xx: 0,
            c4xx: 0,
            c5xx: 0,
            other: 0,
        };
        for text in [format!("{record:?}"), format!("{row:?}")] {
            assert!(!text.contains(&id), "{text}");
            assert!(!text.contains("0123456789abcdef"), "{text}");
            assert!(text.contains("<set>"), "{text}");
        }
    }
}
