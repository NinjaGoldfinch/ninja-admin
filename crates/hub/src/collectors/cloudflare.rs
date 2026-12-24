//! The Cloudflare R2 collector (P4-02).
//!
//! Every [`INTERVAL`] it sends one GraphQL request, of cost 3, for R2's three
//! datasets over one whole UTC hour (and, when the config lists zones, a second
//! request for their requests, of cost 2 for each zone, from
//! [`super::cloudflare_zones`]; both go through the one client and its one
//! budget), and stores the answer as hourly and daily
//! rollups of each bucket's [`StorageRecord`](crate::storage::StorageRecord)
//! (see [`crate::storage::write_hour`]). The newest hour is also kept as the
//! snapshot `cloudflare`/`r2`, which the stream sends on the topic `storage`.
//!
//! - **Only analytics.** The collector calls [`Cloudflare::analytics`] and
//!   nothing else. It never lists a bucket's objects, and the hub holds no R2
//!   or S3 key (D7). The query is one constant ([`QUERY`]), equal to
//!   `fixtures/cloudflare/r2_request.json`, and only its three variables
//!   change: no text is built at run time, and no dimension names an object.
//! - **Which hour.** `L` is the newest whole UTC hour. The first pass after a
//!   start reads `L`; then, while the marker (`meta` `cloudflare.r2.next_hour_ms`)
//!   is before `L`, each pass reads the marker's hour, oldest first, up to
//!   [`CATCH_UP_HOURS`] back; after that each pass reads `L` again, so data
//!   that arrives late is picked up until the hour turns. The marker moves on
//!   only when the hour read is the marker's own.
//! - **The snapshot** is written after each good pass from the rows of the last
//!   newest hour read, so it never describes a catch-up hour.
//! - **A failed pass** (any error, the client's own budget and pause included)
//!   writes no row, leaves the marker, keeps the snapshot's body and fetch
//!   time, and records the error. The stream marks it stale after three
//!   intervals.
//! - **Logs** hold fixed text and numbers only: never the token, the account
//!   id, the query, a variable, a bucket name or text from an answer.
//!
//! The 5 minute interval, the hour as the unit, the 24 hour catch-up, and the
//! names `cloudflare` and `r2` are **Proposed**, not agreed.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use serde_json::json;
use tokio::sync::watch;

use crate::collectors::cloudflare_zones::ZonesPass;
use crate::config::Zone;
use crate::db::Db;
use crate::sources::SourceError;
use crate::sources::cloudflare::{
    Cloudflare, GraphqlAnswer, GraphqlRequest, R2_BANDWIDTH, R2_OPERATIONS, R2_STORAGE, r2_records,
    r2_storage_buckets,
};
use crate::storage::{
    DAY_MS, HOUR_MS, NEXT_HOUR_KEY, Period, Provider, rollup_rows, snapshot_body, write_hour,
};
use crate::stream::Clock;

/// The `source` column of this collector's snapshot.
pub const SOURCE: &str = "cloudflare";
/// The snapshot's key.
pub const KEY: &str = "r2";

/// How often a pass runs. **Proposed**, not agreed. The stream's stale rule is
/// this times three.
pub const INTERVAL: Duration = Duration::from_secs(300);

/// How many hours back a first pass fills in: the newest and the 23 before it.
pub const CATCH_UP_HOURS: u64 = 24;

/// The row limits of [`QUERY`], by dataset. A dataset that comes back with this
/// many rows may have more.
pub const STORAGE_LIMIT: usize = 100;
pub const OPERATIONS_LIMIT: usize = 1000;
pub const BANDWIDTH_LIMIT: usize = 100;

/// The last millisecond of the year 9999 (UTC): later clocks are refused.
const MAX_CLOCK_MS: u64 = 253_402_300_799_000;

/// The one query. A test holds it equal to the query of
/// `fixtures/cloudflare/r2_request.json`.
pub const QUERY: &str = "query R2($accountTag: string!, $from: Time!, $to: Time!) { viewer { accounts(filter: {accountTag: $accountTag}) { r2StorageAdaptiveGroups(limit: 100, filter: {datetime_geq: $from, datetime_lt: $to}) { dimensions { bucketName } max { objectCount payloadSize metadataSize uploadCount } } r2OperationsAdaptiveGroups(limit: 1000, filter: {datetime_geq: $from, datetime_lt: $to}) { dimensions { bucketName actionType } sum { requests } } r2BandwidthUsageAdaptiveGroups(limit: 100, filter: {datetime_geq: $from, datetime_lt: $to}) { dimensions { bucketName } sum { bytesDownload bytesUpload } } } } }";

/// The intervals the collector works to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Intervals {
    /// From the end of one pass to the start of the next.
    pub pass: Duration,
}

impl Default for Intervals {
    fn default() -> Self {
        Self { pass: INTERVAL }
    }
}

pub(crate) fn ms(t: u64) -> i64 {
    i64::try_from(t).unwrap_or(i64::MAX)
}

/// `YYYY-MM-DDTHH:00:00Z` for the whole hour that contains `t`, or `None`
/// after the year 9999.
pub fn hour_text(t: u64) -> Option<String> {
    if t > MAX_CLOCK_MS {
        return None;
    }
    let days = i64::try_from(t / DAY_MS).ok()?;
    let hour = (t % DAY_MS) / HOUR_MS;
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(format!("{year:04}-{month:02}-{day:02}T{hour:02}:00:00Z"))
}

/// What a failure is called in a log line: never the text of the error.
pub(crate) fn kind(e: &SourceError) -> &'static str {
    match e {
        SourceError::Unavailable(_) => "unavailable",
        SourceError::RateLimited { .. } => "rate limited",
        SourceError::Refused(_) => "refused",
        SourceError::Malformed(_) => "malformed",
    }
}

/// The marker under `key`: digits on a whole hour, else `None`.
pub(crate) fn read_marker(db: &Db, key: &str) -> Option<u64> {
    let text = db.meta(key).ok().flatten()?;
    if text.is_empty() || text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>()
        .ok()
        .filter(|n| n.is_multiple_of(HOUR_MS))
}

/// Which hour a pass reads (shared by the R2 and the zone pass, so their rules
/// cannot drift).
pub(crate) struct HourChoice {
    /// The newest whole UTC hour.
    pub latest: u64,
    /// The marker, clamped to the catch-up window.
    pub next: u64,
    /// The hour this pass reads.
    pub hour: u64,
}

/// Chooses the hour: the newest whole hour `latest`; the first pass after a
/// start (`last_newest` is not `latest`) reads it; then, while the marker is
/// before it, each pass reads the marker's hour, up to [`CATCH_UP_HOURS`] back.
/// `None` when the clock is outside the range that allows `latest` and the 23
/// hours before it.
pub(crate) fn choose_hour(
    now_ms: u64,
    marker: Option<u64>,
    last_newest: Option<u64>,
) -> Option<HourChoice> {
    if !(DAY_MS..=MAX_CLOCK_MS).contains(&now_ms) {
        return None;
    }
    let latest = now_ms - now_ms % HOUR_MS - HOUR_MS;
    let lowest = latest - (CATCH_UP_HOURS - 1) * HOUR_MS;
    let next = marker.unwrap_or(lowest).clamp(lowest, latest + HOUR_MS);
    let hour = if last_newest != Some(latest) || next >= latest {
        latest
    } else {
        next
    };
    Some(HourChoice { latest, next, hour })
}

pub struct CloudflareCollector<C: Cloudflare> {
    client: C,
    db: Db,
    account_id: String,
    /// The newest hour that was read well, in this run.
    last_newest: Option<u64>,
    failing: bool,
    announced: bool,
    catching_up: bool,
    /// Datasets that last came back at their limit.
    at_limit: BTreeSet<&'static str>,
    /// The request collector, when the config lists zones.
    zones: Option<ZonesPass>,
}

// Not derived: the account id is in there.
impl<C: Cloudflare> fmt::Debug for CloudflareCollector<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CloudflareCollector(<Cloudflare>)")
    }
}

impl<C: Cloudflare + Send + Sync + 'static> CloudflareCollector<C> {
    /// Builds the collector. It opens no connection.
    pub fn new(client: C, db: Db, account_id: String) -> Self {
        Self {
            client,
            db,
            account_id,
            last_newest: None,
            failing: false,
            announced: false,
            catching_up: false,
            at_limit: BTreeSet::new(),
            zones: None,
        }
    }

    /// Adds the request collector for `zones` (P4-03). An empty list adds
    /// nothing, so the collector behaves as it did without.
    #[must_use]
    pub fn with_zones(mut self, zones: Vec<Zone>) -> Self {
        self.zones = (!zones.is_empty()).then(|| ZonesPass::new(self.db.clone(), zones));
        self
    }

    /// How many zones the request collector reads: 0 when it does not run.
    pub fn zone_count(&self) -> usize {
        self.zones.as_ref().map_or(0, ZonesPass::zone_count)
    }

    fn fail(&mut self, why: &str, kind: &'static str, now_ms: u64) {
        if let Err(e) = self.db.snapshot_failed(SOURCE, KEY, why, ms(now_ms)) {
            tracing::error!(error = %e, "cannot record the Cloudflare failure");
        }
        if !self.failing {
            tracing::warn!(
                kind,
                "cannot read Cloudflare's R2 analytics; keeping the last values"
            );
            self.failing = true;
        }
    }

    fn request(&self, hour: u64) -> Option<GraphqlRequest> {
        Some(GraphqlRequest {
            query: QUERY.to_string(),
            variables: json!({
                "accountTag": self.account_id,
                "from": hour_text(hour)?,
                "to": hour_text(hour.checked_add(HOUR_MS)?)?,
            }),
        })
    }

    fn note_limits(&mut self, answer: &GraphqlAnswer) {
        for (dataset, limit) in [
            (R2_STORAGE, STORAGE_LIMIT),
            (R2_OPERATIONS, OPERATIONS_LIMIT),
            (R2_BANDWIDTH, BANDWIDTH_LIMIT),
        ] {
            if answer.rows(dataset).len() >= limit {
                if self.at_limit.insert(dataset) {
                    tracing::warn!(
                        dataset,
                        "a Cloudflare dataset came back at its row limit: some rows may be missing"
                    );
                }
            } else {
                self.at_limit.remove(dataset);
            }
        }
    }

    /// One pass: the R2 request for one hour, then the zone request when
    /// zones are set. See the module doc.
    pub async fn pass(&mut self, now_ms: u64) {
        self.r2_pass(now_ms).await;
        if let Some(zones) = self.zones.as_mut() {
            zones.pass(&self.client, now_ms).await;
        }
    }

    async fn r2_pass(&mut self, now_ms: u64) {
        let Some(HourChoice { latest, next, hour }) = choose_hour(
            now_ms,
            read_marker(&self.db, NEXT_HOUR_KEY),
            self.last_newest,
        ) else {
            self.fail(CLOCK_TEXT, "clock", now_ms);
            return;
        };
        if next < latest && !self.catching_up {
            tracing::info!(
                hours = (latest - next) / HOUR_MS,
                "catching up on Cloudflare R2 hours"
            );
            self.catching_up = true;
        }
        let Some(request) = self.request(hour) else {
            self.fail(CLOCK_TEXT, "clock", now_ms);
            return;
        };
        let answer = match self.client.analytics(&request).await {
            Ok(a) => a,
            Err(e) => {
                self.fail(&e.to_string(), kind(&e), now_ms);
                return;
            }
        };
        let Some(period) = Period::new(hour, hour + HOUR_MS) else {
            tracing::error!("the hour read is not a period; nothing is stored");
            self.fail(CLOCK_TEXT, "clock", now_ms);
            return;
        };
        let parsed = r2_records(&answer, period)
            .and_then(|records| r2_storage_buckets(&answer).map(|sized| (records, sized)));
        let (records, sized) = match parsed {
            Ok(p) => p,
            Err(e) => {
                self.fail(&e.to_string(), kind(&e), now_ms);
                return;
            }
        };
        self.note_limits(&answer);
        let new_marker = if hour == next { hour + HOUR_MS } else { next };
        let sized: BTreeSet<String> = sized.into_iter().collect();
        let written = write_hour(
            &self.db,
            Provider::R2,
            hour,
            &records,
            &sized,
            now_ms,
            new_marker,
        );
        let Ok(dropped) = written else {
            tracing::error!("cannot store the Cloudflare rollups");
            self.fail("cannot store the rollups", "storage", now_ms);
            return;
        };
        if dropped > 0 {
            tracing::warn!(
                dropped,
                "action types left out of rollup rows (hour and day rows together; the most requested are kept)"
            );
        }
        if hour == latest {
            self.last_newest = Some(latest);
        }
        let Some(newest) = self.last_newest else {
            return;
        };
        let Ok(rows) = rollup_rows(&self.db, Provider::R2, "hour", newest) else {
            tracing::error!("cannot read back the Cloudflare rollups");
            self.fail("cannot read the rollups", "storage", now_ms);
            return;
        };
        let body = snapshot_body(Provider::R2, newest, &rows);
        if let Err(e) = self.db.put_snapshot(SOURCE, KEY, &body, ms(now_ms)) {
            tracing::error!(error = %e, "cannot store the Cloudflare snapshot");
            self.fail("cannot store the snapshot", "storage", now_ms);
            return;
        }
        if self.catching_up && new_marker >= latest {
            tracing::info!("caught up on Cloudflare R2 hours");
            self.catching_up = false;
        }
        if self.failing || !self.announced {
            tracing::info!(buckets = rows.len(), "read Cloudflare's R2 analytics");
            self.failing = false;
            self.announced = true;
        }
    }
}

/// The recorded error of a clock outside the range the collector reads.
pub(crate) const CLOCK_TEXT: &str = "the clock is outside the range the collector reads";

/// Runs the collector until `stop` turns true or its sender is dropped: one
/// pass at once, then one each `intervals.pass` after the last ended.
pub async fn run_loop<C>(
    mut collector: CloudflareCollector<C>,
    clock: impl Clock,
    intervals: Intervals,
    mut stop: watch::Receiver<bool>,
) where
    C: Cloudflare + Send + Sync + 'static,
{
    loop {
        if *stop.borrow() || stop.has_changed().is_err() {
            return;
        }
        let now = clock.now_ms();
        tokio::select! {
            () = collector.pass(now) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
        tokio::select! {
            () = tokio::time::sleep(intervals.pass) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}
