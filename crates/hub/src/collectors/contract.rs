//! The contract poller (P1-04).
//!
//! Each service with an `admin_url` is polled over the contract. The poller
//! stores one snapshot per service, in the source `contract` under the key
//! `service/{name}`, which the stream sends on the topic `services`.
//!
//! - Each pass calls `status` first. `manifest` is called only after a good
//!   `status`, and only when no manifest has been fetched since this start of
//!   the hub or when `status.version` differs from the one the last manifest
//!   was fetched for. A failed manifest keeps the old one, does not change
//!   the state and is tried again next pass.
//! - The state is `fresh`, `stale` or `down`, from the time of the last good
//!   status, and `unknown` before the first answer. A service with no
//!   `admin_url` is `no_contract`. A failure keeps the last known status and
//!   manifest in the body.
//! - The row's `fetched_at_ms` is the time of the last good status, on success
//!   and on failure (the start of the hub while there has been none). The
//!   body holds no time that changes on every poll, so an unchanged service
//!   sends no event, and the stream's own `stale` flag agrees with the state.
//! - The body is written from the parsed contract types, never from the bytes
//!   a service sent.
//! - Services do not wait for each other: [`run_loop`] runs one task for each.
//!
//! The service intervals were agreed by the owner on 2026-12-14 (see
//! "Collection intervals (proposed)" in `docs/ARCHITECTURE.md`). The clock and the intervals are inputs, so tests
//! need no real waiting. A log line names a service by its configured name
//! only, and no error text holds a URL or a token.

use std::sync::Arc;
use std::time::Duration;

use contract::{Manifest, Status};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::db::Db;
use crate::registry::Service;
use crate::sources::SourceError;
use crate::sources::service::{ContractService, ContractTarget};
use crate::stream::{Clock, is_stale};

/// The `source` column of this poller's rows.
pub const SOURCE: &str = "contract";

/// How often a service's status is read: agreed by the owner on
/// 2026-12-14, 10 seconds. The stream's stale rule is this times three.
pub const INTERVAL: Duration = Duration::from_secs(10);

/// After this long with no good status a service is `down`: agreed by the
/// owner on 2026-12-14, 60 seconds.
pub const DOWN_AFTER: Duration = Duration::from_secs(60);

/// The intervals the poller works to. Both were agreed by the owner on 2026-12-14.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Intervals {
    pub status: Duration,
    pub down_after: Duration,
}

impl Default for Intervals {
    fn default() -> Self {
        Self {
            status: INTERVAL,
            down_after: DOWN_AFTER,
        }
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The state of a service, as stored in the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Liveness {
    /// The service has no `admin_url`.
    NoContract,
    /// Not answered yet since the poller started, and not for long enough to
    /// be down.
    Unknown,
    Fresh,
    Stale,
    Down,
}

/// The state from the time of the last good status. `since_ms` is when the
/// poller started, for a service that has not answered. Time arithmetic
/// saturates, and a last-seen time in the future counts as fresh. This never
/// returns `NoContract`.
pub fn liveness(
    last_seen_ms: Option<u64>,
    since_ms: u64,
    now_ms: u64,
    intervals: &Intervals,
) -> Liveness {
    let down_after = millis(intervals.down_after);
    match last_seen_ms {
        None => {
            if now_ms.saturating_sub(since_ms) > down_after {
                Liveness::Down
            } else {
                Liveness::Unknown
            }
        }
        Some(seen) => {
            if now_ms.saturating_sub(seen) > down_after {
                Liveness::Down
            } else if is_stale(
                i64::try_from(seen).unwrap_or(i64::MAX),
                now_ms,
                millis(intervals.status),
            ) {
                Liveness::Stale
            } else {
                Liveness::Fresh
            }
        }
    }
}

/// The body of `service/{name}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceView {
    pub name: String,
    pub repo: String,
    pub ingest_host: Option<String>,
    pub environments: Vec<String>,
    /// Whether the service has an `admin_url`.
    pub contract: bool,
    pub state: Liveness,
    /// From the last status, or else from the manifest.
    pub version: Option<String>,
    /// The manifest's commit as given: no length or character check.
    pub commit: Option<String>,
    pub status: Option<Status>,
    pub manifest: Option<Manifest>,
}

/// One service to poll: its registry entry, and its target when it has an
/// `admin_url`.
#[derive(Debug, Clone)]
pub struct Entry {
    pub service: Service,
    pub target: Option<ContractTarget>,
}

fn key(name: &str) -> String {
    format!("service/{name}")
}

fn ms(t: u64) -> i64 {
    i64::try_from(t).unwrap_or(i64::MAX)
}

/// The poller of one service.
pub struct ServicePoller<C: ContractService> {
    client: Arc<C>,
    db: Db,
    entry: Entry,
    started_ms: u64,
    status: Option<Status>,
    manifest: Option<Manifest>,
    last_seen_ms: Option<u64>,
    /// The `status.version` the held manifest was fetched for in this run.
    manifest_for: Option<String>,
    logged: Option<Liveness>,
}

impl<C: ContractService> ServicePoller<C> {
    fn new(client: Arc<C>, db: Db, entry: Entry, started_ms: u64) -> Self {
        let mut me = Self {
            client,
            db,
            entry,
            started_ms,
            status: None,
            manifest: None,
            last_seen_ms: None,
            manifest_for: None,
            logged: None,
        };
        me.restore();
        me
    }

    /// Takes the last status, manifest and last-seen time from the stored
    /// row. A last-seen time comes only from a body that holds a status. A
    /// body that does not parse is no history.
    fn restore(&mut self) {
        if self.entry.target.is_none() {
            return;
        }
        let row = match self.db.snapshot(SOURCE, &key(&self.entry.service.name)) {
            Ok(Some(row)) => row,
            _ => return,
        };
        let (Some(body), Some(at)) = (row.body, row.fetched_at_ms) else {
            return;
        };
        let Ok(view) = serde_json::from_str::<ServiceView>(&body) else {
            return;
        };
        if let Some(status) = view.status {
            self.status = Some(status);
            self.last_seen_ms = u64::try_from(at).ok();
            self.manifest = view.manifest;
        }
    }

    /// The configured name.
    pub fn name(&self) -> &str {
        &self.entry.service.name
    }

    fn view(&self, state: Liveness) -> ServiceView {
        let s = &self.entry.service;
        ServiceView {
            name: s.name.clone(),
            repo: s.repo.clone(),
            ingest_host: s.ingest_host.clone(),
            environments: s
                .deploy
                .as_ref()
                .map_or_else(Vec::new, |d| d.environments.clone()),
            contract: self.entry.target.is_some(),
            state,
            version: self
                .status
                .as_ref()
                .map(|st| st.version.clone())
                .or_else(|| self.manifest.as_ref().map(|m| m.version.clone())),
            commit: self.manifest.as_ref().map(|m| m.commit.clone()),
            status: self.status.clone(),
            manifest: self.manifest.clone(),
        }
    }

    fn store(&self, state: Liveness, fetched_at_ms: u64) {
        let name = self.name();
        match serde_json::to_string(&self.view(state)) {
            Ok(body) => {
                if let Err(e) = self
                    .db
                    .put_snapshot(SOURCE, &key(name), &body, ms(fetched_at_ms))
                {
                    tracing::error!(service = name, error = %e, "cannot store a service snapshot");
                }
            }
            Err(_) => tracing::error!(service = name, "cannot write a service snapshot"),
        }
    }

    fn log_change(&mut self, state: Liveness) {
        if self.logged != Some(state) {
            // The first state after a start is not a change worth a warning
            // unless it is a bad one.
            match state {
                Liveness::Stale | Liveness::Down => {
                    tracing::warn!(service = self.name(), state = ?state, "service state changed");
                }
                _ => {
                    tracing::info!(service = self.name(), state = ?state, "service state changed");
                }
            }
            self.logged = Some(state);
        }
    }

    /// One pass over this service at `now_ms`.
    pub async fn poll(&mut self, now_ms: u64, intervals: &Intervals) {
        let Some(target) = self.entry.target.clone() else {
            self.store(Liveness::NoContract, now_ms);
            self.log_change(Liveness::NoContract);
            return;
        };
        match self.client.status(&target).await {
            Ok(status) => {
                self.last_seen_ms = Some(now_ms);
                let wanted = status.version.clone();
                self.status = Some(status);
                if self.manifest_for.as_deref() != Some(wanted.as_str()) {
                    match self.client.manifest(&target).await {
                        Ok(manifest) => {
                            self.manifest = Some(manifest);
                            self.manifest_for = Some(wanted);
                        }
                        Err(e) => {
                            tracing::warn!(
                                service = self.name(),
                                error = %e,
                                "manifest fetch failed; keeping the old one"
                            );
                        }
                    }
                }
                self.store(Liveness::Fresh, now_ms);
                self.log_change(Liveness::Fresh);
            }
            Err(error) => self.failed(&error, now_ms, intervals),
        }
    }

    fn failed(&mut self, error: &SourceError, now_ms: u64, intervals: &Intervals) {
        let state = liveness(self.last_seen_ms, self.started_ms, now_ms, intervals);
        let fetched = self.last_seen_ms.unwrap_or(self.started_ms);
        self.store(state, fetched);
        // `SourceError`'s text never holds a token, a URL or a body.
        let text = error.to_string();
        if let Err(e) = self
            .db
            .snapshot_failed(SOURCE, &key(self.name()), &text, ms(now_ms))
        {
            tracing::error!(service = self.name(), error = %e, "cannot record a failed poll");
        }
        self.log_change(state);
    }
}

/// All the services' pollers.
pub struct ContractPoller<C: ContractService> {
    pollers: Vec<ServicePoller<C>>,
}

impl<C: ContractService> ContractPoller<C> {
    /// Builds a poller for each entry, brings back each one's last status,
    /// manifest and last-seen time from its stored row, and removes the rows
    /// of services that are no longer in the config. `started_ms` is the time
    /// a service that has not answered is counted from.
    pub fn new(client: C, db: Db, entries: Vec<Entry>, started_ms: u64) -> Self {
        let keep: Vec<String> = entries.iter().map(|e| key(&e.service.name)).collect();
        if let Err(e) = db.prune_snapshots(SOURCE, &keep) {
            tracing::error!(error = %e, "cannot prune old service snapshots");
        }
        let client = Arc::new(client);
        let pollers = entries
            .into_iter()
            .map(|e| ServicePoller::new(client.clone(), db.clone(), e, started_ms))
            .collect();
        Self { pollers }
    }

    pub fn len(&self) -> usize {
        self.pollers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pollers.is_empty()
    }

    /// One pass over every service, one after another. [`run_loop`] polls them
    /// side by side instead.
    pub async fn poll(&mut self, now_ms: u64, intervals: &Intervals) {
        for p in &mut self.pollers {
            p.poll(now_ms, intervals).await;
        }
    }
}

/// Runs the poller until `stop` turns true or its sender is dropped: one poll
/// of each service at once, then one every `intervals.status`. Each service
/// has its own task, so a slow or hung one does not delay another.
pub async fn run_loop<C>(
    poller: ContractPoller<C>,
    clock: impl Clock,
    intervals: Intervals,
    stop: watch::Receiver<bool>,
) where
    C: ContractService + Send + Sync + 'static,
{
    let clock = Arc::new(clock);
    let mut tasks = JoinSet::new();
    for one in poller.pollers {
        tasks.spawn(service_loop(one, clock.clone(), intervals, stop.clone()));
    }
    while tasks.join_next().await.is_some() {}
}

async fn service_loop<C>(
    mut one: ServicePoller<C>,
    clock: Arc<impl Clock>,
    intervals: Intervals,
    mut stop: watch::Receiver<bool>,
) where
    C: ContractService + Send + Sync + 'static,
{
    loop {
        if *stop.borrow() || stop.has_changed().is_err() {
            return;
        }
        let now = clock.now_ms();
        tokio::select! {
            () = one.poll(now, &intervals) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
        tokio::select! {
            () = tokio::time::sleep(intervals.status) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}
