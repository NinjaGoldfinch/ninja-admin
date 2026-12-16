//! Storage at a provider: the buckets the owner keeps at Cloudflare R2 (and, one
//! day, at Backblaze B2). This is not the hub's own `[storage]` config table
//! and not its database.
//!
//! One [`StorageRecord`] is one bucket over one [`Period`]. The shape is
//! provider-neutral and lives in the hub, not in the contract crate, because
//! only the hub reads providers and no service ever sends this type. The
//! record derives no `Serialize`: its stored form is the `storage_rollups`
//! table (migration 7), written by [`write_hour`], and its streamed form is the
//! snapshot body of [`snapshot_body`] (P4-02).
//!
//! [`crate::sources::cloudflare::r2_records`] builds the records from
//! Cloudflare's three R2 datasets.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::params;
use serde::Serialize;

use crate::db::Db;

/// Whose bucket it is. Open to B2 later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// Cloudflare R2.
    R2,
}

impl Provider {
    /// The name stored in the `provider` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::R2 => "r2",
        }
    }
}

/// A span of time in unix milliseconds, the integer type
/// [`crate::stream::Clock::now_ms`] uses. Half open: `start_ms` is inside it
/// and `end_ms` is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    start_ms: u64,
    end_ms: u64,
}

impl Period {
    /// A period, or `None` unless `start_ms < end_ms`.
    pub fn new(start_ms: u64, end_ms: u64) -> Option<Self> {
        (start_ms < end_ms).then_some(Self { start_ms, end_ms })
    }

    pub fn start_ms(&self) -> u64 {
        self.start_ms
    }

    pub fn end_ms(&self) -> u64 {
        self.end_ms
    }
}

/// Bytes sent out of and into a bucket over a period.
///
/// `download_bytes` is the egress the storage screens mean: bytes read out of
/// the bucket. `upload_bytes` is kept beside it. Both are a **lower bound**:
/// Cloudflare leaves out transfers under 100 KiB from its bandwidth dataset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Egress {
    pub download_bytes: u64,
    pub upload_bytes: u64,
}

/// One bucket over one period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageRecord {
    pub provider: Provider,
    pub bucket: String,
    /// Stored bytes: payload and metadata. A level, not a flow: the largest
    /// value seen in the period.
    pub bytes: u64,
    /// Stored objects: the largest count seen in the period.
    pub objects: u64,
    /// Requests over the period for each action type, as the provider names
    /// them (for R2, `GetObject`, `PutObject` and so on). Not split into
    /// pricing classes: a screen can derive those from the names.
    pub operations: BTreeMap<String, u64>,
    pub egress: Egress,
    pub period: Period,
}

impl StorageRecord {
    /// All requests, of every action type. Saturates.
    pub fn operations_total(&self) -> u64 {
        self.operations
            .values()
            .fold(0u64, |sum, n| sum.saturating_add(*n))
    }
}

// ---- rollups (P4-02) ----

/// One hour in milliseconds.
pub const HOUR_MS: u64 = 3_600_000;
/// One UTC day in milliseconds.
pub const DAY_MS: u64 = 24 * HOUR_MS;
/// How long hour rows are kept, in days. **Proposed**.
pub const HOUR_ROWS_KEEP_DAYS: u64 = 14;
/// How long day rows are kept, in days. **Proposed**.
pub const DAY_ROWS_KEEP_DAYS: u64 = 400;
/// The most action types a row keeps. The ones with most requests stay.
pub const MAX_OPERATION_TYPES: usize = 128;
/// The `meta` key of the next hour to read: the start of an hour, in
/// milliseconds, as digits.
pub const NEXT_HOUR_KEY: &str = "cloudflare.r2.next_hour_ms";

/// A value as SQLite's integer: above `i64::MAX` it is `i64::MAX`.
pub(crate) fn sat(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// The start of the UTC day that holds `ms`.
pub fn day_start(ms: u64) -> u64 {
    ms - ms % DAY_MS
}

/// One row of `storage_rollups`, as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupRow {
    pub bucket: String,
    pub start_ms: i64,
    pub end_ms: i64,
    /// How many hours the row covers: 1 for an hour row.
    pub hours: i64,
    /// `None` when Cloudflare sent no size for the hour (or for any hour of
    /// the day).
    pub bytes: Option<i64>,
    pub objects: Option<i64>,
    pub download_bytes: i64,
    pub upload_bytes: i64,
    pub operations: BTreeMap<String, u64>,
}

/// The `limit` action types with the most requests (ties by name), and how
/// many were left out.
fn trim_operations(mut operations: BTreeMap<String, u64>) -> (BTreeMap<String, u64>, usize) {
    if operations.len() <= MAX_OPERATION_TYPES {
        return (operations, 0);
    }
    let mut ranked: Vec<(&String, &u64)> = operations.iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let drop: Vec<String> = ranked[MAX_OPERATION_TYPES..]
        .iter()
        .map(|(k, _)| (*k).clone())
        .collect();
    for k in &drop {
        operations.remove(k);
    }
    (operations, drop.len())
}

/// Writes one UTC hour of `provider`, in one transaction:
///
/// 1. the hour's rows are replaced by one row for each record. A bucket that is
///    in `with_size` has its `bytes` and `objects`, any other has them NULL;
/// 2. that UTC day's rows are made again from its hour rows: `bytes` and
///    `objects` are the largest of the hours that know them (NULL when none
///    does), operations and egress are summed, `hours` is the count;
/// 3. `next_hour_ms` is stored in `meta` under [`NEXT_HOUR_KEY`];
/// 4. hour rows older than [`HOUR_ROWS_KEEP_DAYS`] and day rows older than
///    [`DAY_ROWS_KEEP_DAYS`], by their start measured from `now_ms`, are
///    deleted.
///
/// Values above `i64::MAX` are stored as `i64::MAX` and sums saturate. A row
/// keeps at most [`MAX_OPERATION_TYPES`] action types. The result is how many
/// action types were left out of rows in all: hour rows and day rows are added
/// together, so it is a sum over rows, not a count of types. `hour_start_ms` must be on a
/// whole UTC hour. Nothing is logged here.
pub fn write_hour(
    db: &Db,
    provider: Provider,
    hour_start_ms: u64,
    records: &[StorageRecord],
    with_size: &BTreeSet<String>,
    now_ms: u64,
    next_hour_ms: u64,
) -> Result<usize, String> {
    if !hour_start_ms.is_multiple_of(HOUR_MS) || hour_start_ms > i64::MAX as u64 - DAY_MS {
        return Err("the hour does not start on a whole hour".into());
    }
    let provider = provider.as_str();
    let hour = sat(hour_start_ms);
    let hour_end = sat(hour_start_ms + HOUR_MS);
    let day = day_start(hour_start_ms);
    let (day_lo, day_hi) = (sat(day), sat(day + DAY_MS));
    let now = sat(now_ms);
    let mut dropped = 0usize;

    let mut conn = db.lock();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM storage_rollups WHERE provider = ?1 AND grain = 'hour' AND start_ms = ?2",
        params![provider, hour],
    )
    .map_err(|e| e.to_string())?;
    for record in records {
        let known = with_size.contains(&record.bucket);
        let (ops, cut) = trim_operations(record.operations.clone());
        dropped += cut;
        let ops = serde_json::to_string(&ops).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO storage_rollups (provider, bucket, grain, start_ms, end_ms, hours, \
             bytes, objects, download_bytes, upload_bytes, operations, updated_at_ms) \
             VALUES (?1, ?2, 'hour', ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                provider,
                record.bucket,
                hour,
                hour_end,
                known.then(|| sat(record.bytes)),
                known.then(|| sat(record.objects)),
                sat(record.egress.download_bytes),
                sat(record.egress.upload_bytes),
                ops,
                now,
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    // The day again, from its hours.
    struct Acc {
        bytes: Option<i64>,
        objects: Option<i64>,
        down: i64,
        up: i64,
        hours: i64,
        ops: BTreeMap<String, u64>,
    }
    let mut days: BTreeMap<String, Acc> = BTreeMap::new();
    {
        let mut stmt = tx
            .prepare(
                "SELECT bucket, bytes, objects, download_bytes, upload_bytes, operations \
                 FROM storage_rollups WHERE provider = ?1 AND grain = 'hour' \
                 AND start_ms >= ?2 AND start_ms < ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![provider, day_lo, day_hi], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (bucket, bytes, objects, down, up, ops) = row.map_err(|e| e.to_string())?;
            let ops: BTreeMap<String, u64> = serde_json::from_str(&ops).unwrap_or_default();
            let acc = days.entry(bucket).or_insert(Acc {
                bytes: None,
                objects: None,
                down: 0,
                up: 0,
                hours: 0,
                ops: BTreeMap::new(),
            });
            acc.bytes = acc.bytes.max(bytes);
            acc.objects = acc.objects.max(objects);
            acc.down = acc.down.saturating_add(down);
            acc.up = acc.up.saturating_add(up);
            acc.hours += 1;
            for (k, v) in ops {
                let n = acc.ops.entry(k).or_insert(0);
                *n = n.saturating_add(v);
            }
        }
    }
    tx.execute(
        "DELETE FROM storage_rollups WHERE provider = ?1 AND grain = 'day' AND start_ms = ?2",
        params![provider, day_lo],
    )
    .map_err(|e| e.to_string())?;
    for (bucket, acc) in days {
        let (ops, cut) = trim_operations(acc.ops);
        dropped += cut;
        let ops = serde_json::to_string(&ops).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO storage_rollups (provider, bucket, grain, start_ms, end_ms, hours, \
             bytes, objects, download_bytes, upload_bytes, operations, updated_at_ms) \
             VALUES (?1, ?2, 'day', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                provider,
                bucket,
                day_lo,
                day_hi,
                acc.hours,
                acc.bytes,
                acc.objects,
                acc.down,
                acc.up,
                ops,
                now,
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
        "DELETE FROM storage_rollups WHERE provider = ?1 AND grain = 'hour' AND start_ms < ?2",
        params![provider, hour_cutoff],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM storage_rollups WHERE provider = ?1 AND grain = 'day' AND start_ms < ?2",
        params![provider, day_cutoff],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(dropped)
}

/// The rows of one grain (`"hour"` or `"day"`) of `provider` that start at
/// `start_ms`, sorted by bucket.
pub fn rollup_rows(
    db: &Db,
    provider: Provider,
    grain: &str,
    start_ms: u64,
) -> Result<Vec<RollupRow>, String> {
    let conn = db.lock();
    let mut stmt = conn
        .prepare(
            "SELECT bucket, start_ms, end_ms, hours, bytes, objects, download_bytes, \
             upload_bytes, operations FROM storage_rollups \
             WHERE provider = ?1 AND grain = ?2 AND start_ms = ?3 ORDER BY bucket",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![provider.as_str(), grain, sat(start_ms)], |r| {
            let ops: String = r.get(8)?;
            Ok(RollupRow {
                bucket: r.get(0)?,
                start_ms: r.get(1)?,
                end_ms: r.get(2)?,
                hours: r.get(3)?,
                bytes: r.get(4)?,
                objects: r.get(5)?,
                download_bytes: r.get(6)?,
                upload_bytes: r.get(7)?,
                operations: serde_json::from_str(&ops).unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// One bucket in the snapshot body.
#[derive(Debug, Serialize)]
struct BucketBody<'a> {
    bucket: &'a str,
    bytes: Option<i64>,
    objects: Option<i64>,
    operations: &'a BTreeMap<String, u64>,
    operations_total: u64,
    download_bytes: i64,
    upload_bytes: i64,
}

#[derive(Debug, Serialize)]
struct SnapshotBody<'a> {
    provider: &'static str,
    start_ms: i64,
    end_ms: i64,
    buckets: Vec<BucketBody<'a>>,
}

/// The body of the `cloudflare`/`r2` snapshot: the hour that starts at
/// `hour_start_ms` and its buckets, sorted by name. It holds no time from the
/// hub's clock, so it changes only when the data does.
pub fn snapshot_body(provider: Provider, hour_start_ms: u64, rows: &[RollupRow]) -> String {
    let mut buckets: Vec<BucketBody<'_>> = rows
        .iter()
        .map(|r| BucketBody {
            bucket: &r.bucket,
            bytes: r.bytes,
            objects: r.objects,
            operations: &r.operations,
            operations_total: r
                .operations
                .values()
                .fold(0u64, |sum, n| sum.saturating_add(*n)),
            download_bytes: r.download_bytes,
            upload_bytes: r.upload_bytes,
        })
        .collect();
    buckets.sort_by(|a, b| a.bucket.cmp(b.bucket));
    let body = SnapshotBody {
        provider: provider.as_str(),
        start_ms: sat(hour_start_ms),
        end_ms: sat(hour_start_ms.saturating_add(HOUR_MS)),
        buckets,
    };
    // Plain data: it cannot fail to serialise.
    serde_json::to_string(&body).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_needs_start_before_end() {
        assert!(Period::new(1, 2).is_some());
        assert!(Period::new(2, 2).is_none());
        assert!(Period::new(3, 2).is_none());
        let p = Period::new(1, 2).unwrap();
        assert_eq!((p.start_ms(), p.end_ms()), (1, 2));
    }

    #[test]
    fn operations_total_adds_and_saturates() {
        let mut record = StorageRecord {
            provider: Provider::R2,
            bucket: "example-bucket".into(),
            bytes: 0,
            objects: 0,
            operations: BTreeMap::new(),
            egress: Egress::default(),
            period: Period::new(0, 1).unwrap(),
        };
        record.operations.insert("GetObject".into(), 5);
        record.operations.insert("PutObject".into(), 7);
        assert_eq!(record.operations_total(), 12);
        record.operations.insert("X".into(), u64::MAX);
        assert_eq!(record.operations_total(), u64::MAX);
    }
}
