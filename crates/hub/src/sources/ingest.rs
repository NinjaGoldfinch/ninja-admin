//! `ninja-ingest`, for P1-06.
//!
//! The shapes follow ninja-monitor's `ingest/src/api.rs` and `src/sample.rs`.
//! ninja-ingest is the owner's own service, so an unknown host status or alert
//! kind is `Malformed`. Times are Unix milliseconds.

use std::future::Future;

use serde::Deserialize;

use super::{SourceError, from_body};

/// What the hub reads from `ninja-ingest`.
pub trait Ingest {
    /// `GET /hosts`.
    fn hosts(&self) -> impl Future<Output = Result<Vec<Host>, SourceError>> + Send;
    /// `GET /hosts/{host}/stats`.
    fn host_stats(&self, host: &str)
    -> impl Future<Output = Result<HostStats, SourceError>> + Send;
    /// `GET /hosts/{host}/alerts`, newest first.
    fn host_alerts(
        &self,
        host: &str,
    ) -> impl Future<Output = Result<Vec<AlertEvent>, SourceError>> + Send;
}

/// Whether a host is sending samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostStatus {
    Reporting,
    Silent,
    Unknown,
}

/// One host in the list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Host {
    pub name: String,
    pub status: HostStatus,
    #[serde(default, rename = "first_seen")]
    pub first_seen_ms: Option<i64>,
    #[serde(default, rename = "last_seen")]
    pub last_seen_ms: Option<i64>,
    #[serde(default, rename = "silent_since")]
    pub silent_since_ms: Option<i64>,
    #[serde(default)]
    pub agent: Option<String>,
}

/// Memory of a host, in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Memory {
    #[serde(rename = "total_bytes")]
    pub total: u64,
    #[serde(rename = "used_bytes")]
    pub used: u64,
    #[serde(rename = "available_bytes")]
    pub available: u64,
}

/// One mounted disk.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Disk {
    pub mount: String,
    #[serde(rename = "total_bytes")]
    pub total: u64,
    #[serde(rename = "used_bytes")]
    pub used: u64,
    pub used_percent: f64,
}

/// One systemd service on a host.
#[derive(Debug, Clone, PartialEq)]
pub struct HostService {
    pub name: String,
    pub unit: String,
    /// True for the `running` state, false for `down`.
    pub running: bool,
    pub cpu_percent: Option<f64>,
    pub mem_current_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
}

/// What the Hosts screen reads from one host's latest sample.
#[derive(Debug, Clone, PartialEq)]
pub struct HostStats {
    pub host: String,
    pub timestamp_ms: i64,
    pub received_at_ms: i64,
    pub cpu_percent: Option<f64>,
    pub cores: Option<u32>,
    pub memory: Option<Memory>,
    pub disks: Vec<Disk>,
    pub services: Vec<HostService>,
}

/// What an alert event says happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertKind {
    Firing,
    Repeat,
    Resolved,
}

/// One alert event.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlertEvent {
    #[serde(rename = "timestamp")]
    pub timestamp_ms: i64,
    pub rule: String,
    pub scope: String,
    pub metric: String,
    pub kind: AlertKind,
    pub value: Option<f64>,
    pub op: Option<String>,
    pub threshold: Option<f64>,
    pub held_secs: u64,
}

#[derive(Deserialize)]
struct WireHosts {
    hosts: Vec<Host>,
}

#[derive(Deserialize)]
struct WireCpu {
    #[serde(default)]
    percent: Option<f64>,
    #[serde(default)]
    cores: Option<u32>,
}

#[derive(Deserialize)]
struct WireStats {
    host: String,
    timestamp: i64,
    received_at: i64,
    #[serde(default)]
    cpu: Option<WireCpu>,
    #[serde(default, rename = "mem")]
    memory: Option<Memory>,
    #[serde(default)]
    disks: Vec<Disk>,
    #[serde(default)]
    services: Vec<WireService>,
}

#[derive(Deserialize)]
struct WireService {
    name: String,
    unit: String,
    state: String,
    #[serde(default)]
    cpu_percent: Option<f64>,
    #[serde(default)]
    mem_current_bytes: Option<u64>,
    #[serde(default)]
    disk_bytes: Option<u64>,
}

#[derive(Deserialize)]
struct WireAlerts {
    events: Vec<AlertEvent>,
}

/// Parses `GET /hosts`.
pub fn parse_hosts(body: &[u8]) -> Result<Vec<Host>, SourceError> {
    Ok(from_body::<WireHosts>("hosts", body)?.hosts)
}

/// Parses `GET /hosts/{host}/stats`.
pub fn parse_host_stats(body: &[u8]) -> Result<HostStats, SourceError> {
    let wire: WireStats = from_body("host stats", body)?;
    let mut services = Vec::with_capacity(wire.services.len());
    for s in wire.services {
        let running = match s.state.as_str() {
            "running" => true,
            "down" => false,
            _ => {
                return Err(SourceError::Malformed(
                    "host stats: unknown service state".into(),
                ));
            }
        };
        services.push(HostService {
            name: s.name,
            unit: s.unit,
            running,
            cpu_percent: s.cpu_percent,
            mem_current_bytes: s.mem_current_bytes,
            disk_bytes: s.disk_bytes,
        });
    }
    Ok(HostStats {
        host: wire.host,
        timestamp_ms: wire.timestamp,
        received_at_ms: wire.received_at,
        cpu_percent: wire.cpu.as_ref().and_then(|c| c.percent),
        cores: wire.cpu.as_ref().and_then(|c| c.cores),
        memory: wire.memory,
        disks: wire.disks,
        services,
    })
}

/// Parses `GET /hosts/{host}/alerts`.
pub fn parse_host_alerts(body: &[u8]) -> Result<Vec<AlertEvent>, SourceError> {
    Ok(from_body::<WireAlerts>("host alerts", body)?.events)
}
