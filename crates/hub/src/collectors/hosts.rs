//! The hosts collector (P1-06).
//!
//! `ninja-ingest` is read for the host list, and then for each host's latest
//! stats and its newest alert events. The collector stores one snapshot per
//! host, in the source `ingest` under the key `host/{name}`, which the stream
//! sends on the topic `hosts`.
//!
//! - Which hosts: the registry's `ingest_host` values first, then the listed
//!   names in the order ingest gave them, without repeats, cut to the first
//!   [`MAX_HOSTS`]. A listed name that fails the host-name check is skipped:
//!   it is never stored, sent, streamed or logged. One warning gives the
//!   number skipped and the number cut, and only when either changes.
//! - Hosts do not wait for each other and passes do not overlap. Each host has
//!   its own task in a `JoinSet`, under `host_deadline`, and stores its own row
//!   as soon as it ends. A pass ends when every task has ended or timed out,
//!   and the next one starts one interval after that.
//! - `stats` gives a sample, "no samples yet" (a configured host that has never
//!   reported) or "unknown host". All three are answers: they move the row's
//!   `fetched_at_ms`, which is the time of the last good answer (the start of
//!   the hub before any). After an unknown host `alerts` is not called.
//! - A failed or timed-out `stats` keeps the last sample, sets `fresh` to false
//!   and the state to `failed`, keeps `fetched_at_ms` and records the error. A
//!   failed `hosts` re-stores every held row with `fresh` false. A failed
//!   `alerts` keeps the last `firing` and does not mark the host failed.
//! - The body is written from the parsed types, never from the bytes ingest
//!   sent, and holds no time from the hub's clock. A silent host's body does not
//!   change from pass to pass, so it sends no event.
//!
//! The 30 second interval, and so the stream's stale rule of 90 seconds, were
//! agreed by the owner on 2026-12-14 (see "Collection intervals (proposed)" in
//! `docs/ARCHITECTURE.md`). The clock and the intervals are inputs, so tests
//! need no real waiting.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::db::Db;
use crate::registry::{Service, valid_ingest_host};
use crate::sources::SourceError;
use crate::sources::ingest::{
    AlertEvent, AlertKind, Host, HostStats, HostStatus, Ingest, StatsAnswer,
};
use crate::stream::Clock;

/// The `source` column of this collector's rows.
pub const SOURCE: &str = "ingest";

/// How often the hosts are read: agreed by the owner on 2026-12-14, 30
/// seconds. The stream's stale rule is this times three.
pub const INTERVAL: Duration = Duration::from_secs(30);

/// How long one host's calls may take altogether. **Proposed**, not agreed.
pub const HOST_DEADLINE: Duration = Duration::from_secs(20);

/// The most hosts read in one pass.
pub const MAX_HOSTS: usize = 64;

/// The intervals the collector works to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Intervals {
    /// From the end of one pass to the start of the next.
    pub pass: Duration,
    /// The most one host's calls may take.
    pub host_deadline: Duration,
}

impl Default for Intervals {
    fn default() -> Self {
        Self {
            pass: INTERVAL,
            host_deadline: HOST_DEADLINE,
        }
    }
}

/// What ingest says of a host in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Reporting,
    Silent,
    Unknown,
    /// Not in the list: a host the registry names that ingest does not list.
    NotListed,
}

/// What the last `stats` call said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatsState {
    Ok,
    /// A configured host that has never reported.
    NoSamples,
    /// Ingest does not know the host.
    UnknownHost,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskView {
    pub mount: String,
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub avail_bytes: Option<u64>,
    pub used_percent: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceFigures {
    pub name: String,
    pub unit: String,
    pub running: bool,
    pub cpu_percent: Option<f64>,
    pub mem_current_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
}

/// The figures of one host's latest sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SampleView {
    pub timestamp_ms: i64,
    pub cpu_percent: Option<f64>,
    pub cores: Option<u32>,
    pub mem_total: Option<u64>,
    pub mem_used: Option<u64>,
    pub mem_available: Option<u64>,
    pub disks: Vec<DiskView>,
    pub services: Vec<ServiceFigures>,
}

/// One alert that is firing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firing {
    pub rule: String,
    pub scope: String,
    pub metric: String,
}

/// The body of `host/{name}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostView {
    pub name: String,
    pub status: Presence,
    pub last_seen_ms: Option<i64>,
    pub silent_since_ms: Option<i64>,
    pub agent: Option<String>,
    pub stats_state: StatsState,
    /// False when the last `stats` call failed, or the list could not be read.
    pub fresh: bool,
    pub sample: Option<SampleView>,
    pub firing: Vec<Firing>,
    /// The registry's services that report as this host.
    pub services: Vec<String>,
}

fn key(name: &str) -> String {
    format!("host/{name}")
}

fn ms(t: u64) -> i64 {
    i64::try_from(t).unwrap_or(i64::MAX)
}

/// The alerts that are firing among `events`, which are newest first and are
/// the newest [`crate::registry::ALERT_LIMIT`] events: each (rule, scope)
/// whose newest event in that window is `firing` or `repeat`. An alert whose
/// last event is older than the window is not counted. The order is that of
/// the newest event of each alert.
pub fn firing_alerts(events: &[AlertEvent]) -> Vec<Firing> {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    let mut out = Vec::new();
    for e in events {
        let id = (e.rule.as_str(), e.scope.as_str());
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        if matches!(e.kind, AlertKind::Firing | AlertKind::Repeat) {
            out.push(Firing {
                rule: e.rule.clone(),
                scope: e.scope.clone(),
                metric: e.metric.clone(),
            });
        }
    }
    out
}

fn sample_view(s: HostStats) -> SampleView {
    SampleView {
        timestamp_ms: s.timestamp_ms,
        cpu_percent: s.cpu_percent,
        cores: s.cores,
        mem_total: s.memory.total,
        mem_used: s.memory.used,
        mem_available: s.memory.available,
        disks: s
            .disks
            .into_iter()
            .map(|d| DiskView {
                mount: d.mount,
                total_bytes: d.total,
                used_bytes: d.used,
                avail_bytes: d.available,
                used_percent: d.used_percent,
            })
            .collect(),
        services: s
            .services
            .into_iter()
            .map(|v| ServiceFigures {
                name: v.name,
                unit: v.unit,
                running: v.running,
                cpu_percent: v.cpu_percent,
                mem_current_bytes: v.mem_current_bytes,
                disk_bytes: v.disk_bytes,
            })
            .collect(),
    }
}

/// A host's view and the time of its last good answer.
#[derive(Debug, Clone)]
struct Held {
    view: HostView,
    good_ms: Option<u64>,
}

impl Held {
    fn new(name: &str) -> Self {
        Held {
            view: HostView {
                name: name.to_string(),
                status: Presence::NotListed,
                last_seen_ms: None,
                silent_since_ms: None,
                agent: None,
                stats_state: StatsState::Failed,
                fresh: false,
                sample: None,
                firing: Vec::new(),
                services: Vec::new(),
            },
            good_ms: None,
        }
    }

    fn apply_listing(&mut self, listed: Option<&Host>, services: Vec<String>) {
        let v = &mut self.view;
        v.services = services;
        match listed {
            Some(h) => {
                v.status = match h.status {
                    HostStatus::Reporting => Presence::Reporting,
                    HostStatus::Silent => Presence::Silent,
                    HostStatus::Unknown => Presence::Unknown,
                };
                v.last_seen_ms = h.last_seen_ms;
                v.silent_since_ms = h.silent_since_ms;
                v.agent = h.agent.clone();
            }
            None => {
                v.status = Presence::NotListed;
                v.last_seen_ms = None;
                v.silent_since_ms = None;
                v.agent = None;
            }
        }
    }
}

/// Reads one host into `held`. `outcome` is set once `stats` has answered.
async fn read_host<I: Ingest>(
    client: &I,
    name: &str,
    held: &mut Held,
    now_ms: u64,
    outcome: &mut Option<Result<(), SourceError>>,
) {
    let answer = match client.host_stats(name).await {
        Ok(a) => a,
        Err(e) => {
            *outcome = Some(Err(e));
            return;
        }
    };
    held.good_ms = Some(now_ms);
    held.view.fresh = true;
    match answer {
        StatsAnswer::Sample(s) => {
            held.view.sample = Some(sample_view(s));
            held.view.stats_state = StatsState::Ok;
        }
        StatsAnswer::NoSamplesYet => {
            held.view.sample = None;
            held.view.stats_state = StatsState::NoSamples;
        }
        StatsAnswer::UnknownHost => {
            held.view.sample = None;
            held.view.firing.clear();
            held.view.stats_state = StatsState::UnknownHost;
            *outcome = Some(Ok(()));
            return;
        }
    }
    *outcome = Some(Ok(()));
    match client.host_alerts(name).await {
        Ok(events) => held.view.firing = firing_alerts(&events),
        Err(_) => tracing::warn!(host = name, "cannot read alerts; keeping the last ones"),
    }
}

fn store(db: &Db, held: &Held, started_ms: u64) {
    let name = held.view.name.as_str();
    match serde_json::to_string(&held.view) {
        Ok(body) => {
            let at = ms(held.good_ms.unwrap_or(started_ms));
            if let Err(e) = db.put_snapshot(SOURCE, &key(name), &body, at) {
                tracing::error!(host = name, error = %e, "cannot store a host snapshot");
            }
        }
        Err(_) => tracing::error!(host = name, "cannot write a host snapshot"),
    }
}

/// One host's task: read, store, and give the state back.
async fn host_task<I: Ingest + Send + Sync + 'static>(
    client: Arc<I>,
    db: Db,
    mut held: Held,
    now_ms: u64,
    started_ms: u64,
    deadline: Duration,
) -> Held {
    let name = held.view.name.clone();
    let mut outcome = None;
    let _ = timeout(
        deadline,
        read_host(&*client, &name, &mut held, now_ms, &mut outcome),
    )
    .await;
    let failure = match outcome {
        Some(Err(e)) => Some(e),
        None => Some(SourceError::Unavailable("timed out".into())),
        Some(Ok(())) => None,
    };
    if failure.is_some() {
        held.view.fresh = false;
        held.view.stats_state = StatsState::Failed;
    }
    store(&db, &held, started_ms);
    if let Some(e) = failure {
        // `SourceError`'s text never holds a URL, a header or a body.
        if let Err(e2) = db.snapshot_failed(SOURCE, &key(&name), &e.to_string(), ms(now_ms)) {
            tracing::error!(host = %name, error = %e2, "cannot record a failed read");
        }
        tracing::warn!(host = %name, error = %e, "cannot read a host");
    }
    held
}

/// The hosts collector.
pub struct HostsCollector<I: Ingest> {
    client: Arc<I>,
    db: Db,
    /// Registry hosts and the services on each, in config order.
    wanted: Vec<(String, Vec<String>)>,
    started_ms: u64,
    held: HashMap<String, Held>,
    warned: (usize, usize),
    list_failed: bool,
}

impl<I: Ingest + Send + Sync + 'static> HostsCollector<I> {
    /// Brings back the last views from the database. A stored body that does
    /// not parse as the current view is no history. `started_ms` is the
    /// `fetched_at_ms` of a host that has not answered.
    pub fn new(client: I, db: Db, services: &[Service], started_ms: u64) -> Self {
        let mut wanted: Vec<(String, Vec<String>)> = Vec::new();
        for s in services {
            let Some(host) = s.ingest_host.as_deref() else {
                continue;
            };
            match wanted.iter_mut().find(|(h, _)| h == host) {
                Some((_, names)) => names.push(s.name.clone()),
                None => wanted.push((host.to_string(), vec![s.name.clone()])),
            }
        }
        let mut held = HashMap::new();
        for row in db.snapshots(SOURCE).unwrap_or_default() {
            let Some(name) = row.key.strip_prefix("host/") else {
                continue;
            };
            let Some(body) = row.body else { continue };
            let Ok(mut view) = serde_json::from_str::<HostView>(&body) else {
                continue;
            };
            if view.name != name {
                continue;
            }
            view.fresh = false;
            let good_ms = row.fetched_at_ms.and_then(|t| u64::try_from(t).ok());
            held.insert(name.to_string(), Held { view, good_ms });
        }
        Self {
            client: Arc::new(client),
            db,
            wanted,
            started_ms,
            held,
            warned: (0, 0),
            list_failed: false,
        }
    }

    /// The names a pass reads, for `listed` from ingest, with the number
    /// skipped and the number cut.
    fn names(&self, listed: &[Host]) -> (Vec<String>, usize, usize) {
        let mut names: Vec<String> = self.wanted.iter().map(|(h, _)| h.clone()).collect();
        let mut skipped = 0;
        for h in listed {
            if !valid_ingest_host(&h.name) {
                skipped += 1;
            } else if !names.contains(&h.name) {
                names.push(h.name.clone());
            }
        }
        let cut = names.len().saturating_sub(MAX_HOSTS);
        names.truncate(MAX_HOSTS);
        (names, skipped, cut)
    }

    fn services_of(&self, name: &str) -> Vec<String> {
        self.wanted
            .iter()
            .find(|(h, _)| h == name)
            .map_or_else(Vec::new, |(_, s)| s.clone())
    }

    /// One pass at `now_ms`.
    pub async fn pass(&mut self, now_ms: u64, intervals: &Intervals) {
        let listed = match timeout(intervals.host_deadline, self.client.hosts()).await {
            Ok(Ok(list)) => list,
            Ok(Err(e)) => return self.list_failed(&e.to_string()),
            Err(_) => return self.list_failed("unavailable: timed out"),
        };
        self.list_failed = false;
        let (names, skipped, cut) = self.names(&listed);
        if (skipped, cut) != self.warned {
            self.warned = (skipped, cut);
            if skipped + cut > 0 {
                tracing::warn!(skipped, cut, "some hosts are not read");
            }
        }
        let keep: Vec<String> = names.iter().map(|n| key(n)).collect();
        if let Err(e) = self.db.prune_snapshots(SOURCE, &keep) {
            tracing::error!(error = %e, "cannot prune old host snapshots");
        }
        self.held.retain(|n, _| names.contains(n));
        let mut tasks = JoinSet::new();
        for name in &names {
            let mut held = self
                .held
                .get(name)
                .cloned()
                .unwrap_or_else(|| Held::new(name));
            held.apply_listing(
                listed.iter().find(|h| &h.name == name),
                self.services_of(name),
            );
            tasks.spawn(host_task(
                self.client.clone(),
                self.db.clone(),
                held,
                now_ms,
                self.started_ms,
                intervals.host_deadline,
            ));
        }
        while let Some(done) = tasks.join_next().await {
            if let Ok(held) = done {
                self.held.insert(held.view.name.clone(), held);
            }
        }
    }

    /// The list could not be read: every held row is stored again as not fresh.
    fn list_failed(&mut self, why: &str) {
        if !self.list_failed {
            tracing::warn!(error = %why, "cannot read the host list; keeping the last values");
            self.list_failed = true;
        }
        for held in self.held.values_mut() {
            held.view.fresh = false;
            store(&self.db, held, self.started_ms);
        }
    }
}

/// Runs the collector until `stop` turns true or its sender is dropped: one
/// pass at once, then one each `intervals.pass` after the last ended.
pub async fn run_loop<I>(
    mut collector: HostsCollector<I>,
    clock: impl Clock,
    intervals: Intervals,
    mut stop: watch::Receiver<bool>,
) where
    I: Ingest + Send + Sync + 'static,
{
    loop {
        if *stop.borrow() || stop.has_changed().is_err() {
            return;
        }
        let now = clock.now_ms();
        tokio::select! {
            () = collector.pass(now, &intervals) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
        tokio::select! {
            () = tokio::time::sleep(intervals.pass) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}
