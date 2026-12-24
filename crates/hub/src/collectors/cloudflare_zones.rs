//! The Cloudflare request collector (P4-03), a part of the R2 collector's
//! pass ([`super::cloudflare::CloudflareCollector::with_zones`]).
//!
//! After the R2 request, a pass sends one more GraphQL request, of cost 2 for
//! each zone (2 for one zone, 20 for ten), for each configured zone's
//! `httpRequests1hGroups` over one whole UTC hour. The same client, token,
//! budget and pause serve both. The answer is stored as hourly and daily
//! rollups of each zone's [`TrafficRecord`](crate::traffic::TrafficRecord) (see
//! [`crate::traffic::write_hour`]), and the newest hour is kept as the snapshot
//! `cloudflare`/`zones`, which the stream sends on the topic `traffic`.
//!
//! - **Only analytics.** The query is one constant ([`QUERY`]), equal to
//!   `fixtures/cloudflare/zones_request.json`; only `zoneTags`, `from` and `to`
//!   change. It selects no client address, path, country or other dimension.
//! - **Which hour, a failed pass, the snapshot.** As the R2 pass, through the
//!   same [`choose_hour`](super::cloudflare::choose_hour), with its own marker
//!   (`meta` `cloudflare.zones.next_hour_ms`). A failure here never touches the
//!   R2 marker or snapshot, and the reverse.
//! - **A zone missing from an answer** gets no row for that hour (it is not
//!   stored as zeros) and is counted in one warning.
//! - **Logs** hold fixed text and numbers only: never the token, an id, the
//!   query or text from an answer.
//!
//! The key `zones`, the topic `traffic` and the marker are **Proposed**.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::json;

use crate::collectors::cloudflare::{
    CLOCK_TEXT, HourChoice, SOURCE, choose_hour, hour_text, kind, ms, read_marker,
};
use crate::config::Zone;
use crate::db::Db;
use crate::sources::cloudflare::{Cloudflare, GraphqlRequest, ZONE_REQUESTS, zone_records};
use crate::storage::{HOUR_MS, Period};
use crate::traffic::{NEXT_HOUR_KEY, rollup_rows, snapshot_body, write_hour};

/// The snapshot's key.
pub const KEY: &str = "zones";

/// The row limit of [`QUERY`], for each zone. A zone that comes back with this
/// many rows may have more.
pub const ROW_LIMIT: usize = 100;

/// The one query. A test holds it equal to the query of
/// `fixtures/cloudflare/zones_request.json`.
pub const QUERY: &str = "query Zones($zoneTags: [string!], $from: Time!, $to: Time!) { viewer { zones(filter: {zoneTag_in: $zoneTags}) { zoneTag httpRequests1hGroups(limit: 100, filter: {datetime_geq: $from, datetime_lt: $to}) { sum { requests bytes responseStatusMap { edgeResponseStatus requests } } } } } }";

/// The zone half of the Cloudflare collector's state.
pub struct ZonesPass {
    db: Db,
    /// The zone ids: all that the request sends.
    zones: Vec<String>,
    /// The configured names by id, for the snapshot body only.
    names: BTreeMap<String, String>,
    last_newest: Option<u64>,
    failing: bool,
    announced: bool,
    catching_up: bool,
    at_limit: bool,
    missing_warned: bool,
}

// Not derived: the zone ids are in there.
impl fmt::Debug for ZonesPass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZonesPass(<zones>)")
    }
}

impl ZonesPass {
    pub fn new(db: Db, zones: Vec<Zone>) -> Self {
        let names = zones
            .iter()
            .filter_map(|z| Some((z.id.clone(), z.name.clone()?)))
            .collect();
        Self {
            db,
            zones: zones.into_iter().map(|z| z.id).collect(),
            names,
            last_newest: None,
            failing: false,
            announced: false,
            catching_up: false,
            at_limit: false,
            missing_warned: false,
        }
    }

    pub fn zone_count(&self) -> usize {
        self.zones.len()
    }

    fn fail(&mut self, why: &str, kind: &'static str, now_ms: u64) {
        if let Err(e) = self.db.snapshot_failed(SOURCE, KEY, why, ms(now_ms)) {
            tracing::error!(error = %e, "cannot record the Cloudflare zone failure");
        }
        if !self.failing {
            tracing::warn!(
                kind,
                "cannot read Cloudflare's zone analytics; keeping the last values"
            );
            self.failing = true;
        }
    }

    fn request(&self, hour: u64) -> Option<GraphqlRequest> {
        Some(GraphqlRequest {
            query: QUERY.to_string(),
            variables: json!({
                "zoneTags": self.zones,
                "from": hour_text(hour)?,
                "to": hour_text(hour.checked_add(HOUR_MS)?)?,
            }),
        })
    }

    /// One pass: one request for one hour. See the module doc.
    pub async fn pass<C: Cloudflare>(&mut self, client: &C, now_ms: u64) {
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
                "catching up on Cloudflare zone hours"
            );
            self.catching_up = true;
        }
        let Some(request) = self.request(hour) else {
            self.fail(CLOCK_TEXT, "clock", now_ms);
            return;
        };
        let answer = match client.analytics(&request).await {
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
        let (records, missing) = match zone_records(&answer, &self.zones, period) {
            Ok(p) => p,
            Err(e) => {
                self.fail(&e.to_string(), kind(&e), now_ms);
                return;
            }
        };
        let at_limit = answer.data["viewer"]["zones"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|z| {
                z[ZONE_REQUESTS]
                    .as_array()
                    .is_some_and(|r| r.len() >= ROW_LIMIT)
            });
        if at_limit && !self.at_limit {
            tracing::warn!(
                dataset = ZONE_REQUESTS,
                "a Cloudflare dataset came back at its row limit: some rows may be missing"
            );
        }
        self.at_limit = at_limit;
        if missing > 0 {
            if !self.missing_warned {
                tracing::warn!(
                    missing,
                    "zones that were asked for are not in Cloudflare's answer"
                );
            }
            self.missing_warned = true;
        } else {
            self.missing_warned = false;
        }
        let new_marker = if hour == next { hour + HOUR_MS } else { next };
        if write_hour(&self.db, hour, &records, now_ms, new_marker).is_err() {
            tracing::error!("cannot store the Cloudflare zone rollups");
            self.fail("cannot store the rollups", "storage", now_ms);
            return;
        }
        if hour == latest {
            self.last_newest = Some(latest);
        }
        let Some(newest) = self.last_newest else {
            return;
        };
        let Ok(mut rows) = rollup_rows(&self.db, "hour", newest) else {
            tracing::error!("cannot read back the Cloudflare zone rollups");
            self.fail("cannot read the rollups", "storage", now_ms);
            return;
        };
        // Only the zones now configured.
        rows.retain(|r| self.zones.contains(&r.zone));
        let body = snapshot_body(newest, &rows, &self.names);
        if self
            .db
            .put_snapshot(SOURCE, KEY, &body, ms(now_ms))
            .is_err()
        {
            tracing::error!("cannot store the Cloudflare zone snapshot");
            self.fail("cannot store the snapshot", "storage", now_ms);
            return;
        }
        if self.catching_up && new_marker >= latest {
            tracing::info!("caught up on Cloudflare zone hours");
            self.catching_up = false;
        }
        if self.failing || !self.announced {
            tracing::info!(zones = self.zones.len(), "read Cloudflare's zone analytics");
            self.failing = false;
            self.announced = true;
        }
    }
}
