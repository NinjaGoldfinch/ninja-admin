//! `ninja-ingest`, for P1-06.
//!
//! The shapes follow ninja-monitor's `ingest/src/api.rs` and `src/sample.rs`.
//! ninja-ingest is the owner's own service, so an unknown host status or alert
//! kind is `Malformed`. Times are Unix milliseconds.
//!
//! `GET /hosts/{host}/stats` is ninja-monitor's `Sample` (`src/sample.rs`)
//! serialised as is, plus `received_at`. Every field is present and may be
//! null. The hub reads only some of them; the rest are ignored.

use std::future::Future;

use serde::Deserialize;

use super::{SourceError, from_body};

/// What the hub reads from `ninja-ingest`.
pub trait Ingest {
    /// `GET /hosts`.
    fn hosts(&self) -> impl Future<Output = Result<Vec<Host>, SourceError>> + Send;
    /// `GET /hosts/{host}/stats`.
    ///
    /// Ingest answers 404 for a host it does not know and 503 for a configured
    /// host that has sent no sample. Both are answers, not errors.
    fn host_stats(
        &self,
        host: &str,
    ) -> impl Future<Output = Result<StatsAnswer, SourceError>> + Send;
    /// `GET /hosts/{host}/alerts`, newest first.
    fn host_alerts(
        &self,
        host: &str,
    ) -> impl Future<Output = Result<Vec<AlertEvent>, SourceError>> + Send;
}

/// What `GET /hosts/{host}/stats` can say.
#[derive(Debug, Clone, PartialEq)]
pub enum StatsAnswer {
    Sample(HostStats),
    /// A configured host that has never reported (503).
    NoSamplesYet,
    /// A host ingest does not know (404).
    UnknownHost,
}

/// The `error` text ingest gives with a 503 for a host with no sample.
pub const NO_SAMPLES_TEXT: &str = "no samples received yet";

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Memory {
    pub total: Option<u64>,
    pub used: Option<u64>,
    pub available: Option<u64>,
}

/// One mounted disk.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Disk {
    pub mount: String,
    #[serde(default, rename = "total_bytes")]
    pub total: Option<u64>,
    #[serde(default, rename = "used_bytes")]
    pub used: Option<u64>,
    #[serde(default, rename = "avail_bytes")]
    pub available: Option<u64>,
    #[serde(default)]
    pub used_percent: Option<f64>,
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
    pub memory: Memory,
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
struct WireHost {
    name: String,
    #[serde(default)]
    cpu_percent: Option<f64>,
    #[serde(default)]
    cores: Option<u32>,
    #[serde(default)]
    mem_total_bytes: Option<u64>,
    #[serde(default)]
    mem_used_bytes: Option<u64>,
    #[serde(default)]
    mem_available_bytes: Option<u64>,
    #[serde(default)]
    disks: Vec<Disk>,
}

#[derive(Deserialize)]
struct WireStats {
    timestamp: i64,
    host: WireHost,
    received_at: i64,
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
    let host = wire.host;
    Ok(HostStats {
        host: host.name,
        timestamp_ms: wire.timestamp,
        received_at_ms: wire.received_at,
        cpu_percent: host.cpu_percent,
        cores: host.cores,
        memory: Memory {
            total: host.mem_total_bytes,
            used: host.mem_used_bytes,
            available: host.mem_available_bytes,
        },
        disks: host.disks,
        services,
    })
}

/// Parses `GET /hosts/{host}/alerts`.
pub fn parse_host_alerts(body: &[u8]) -> Result<Vec<AlertEvent>, SourceError> {
    Ok(from_body::<WireAlerts>("host alerts", body)?.events)
}

#[derive(Deserialize)]
struct WireError {
    error: String,
}

/// Reads the `error` text of an ingest error body, `None` when the body is
/// not `{"error": "..."}`. The text is only compared and never kept in an
/// error.
pub fn parse_ingest_error(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<WireError>(body)
        .ok()
        .map(|e| e.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(state: &str) -> String {
        format!(
            r#"{{
  "timestamp": 1765700000000,
  "host": {{
    "name": "h1", "cpu_percent": 2.5, "cores": 2,
    "load1": 0.1, "load5": 0.2, "load15": 0.3,
    "mem_total_bytes": 100, "mem_available_bytes": 60, "mem_used_bytes": 40,
    "mem_cache_bytes": 10, "swap_total_bytes": 0, "swap_used_bytes": 0,
    "uptime_secs": 5, "extra": true,
    "disks": [{{"mount": "/", "total_bytes": 1000, "used_bytes": 400,
      "avail_bytes": 600, "used_percent": 40.0}}]
  }},
  "services": [{{
    "name": "s", "unit": "s.service", "state": "{state}",
    "cpu_percent": 1.5, "mem_current_bytes": 7, "mem_anon_bytes": 3,
    "mem_file_bytes": 4, "mem_peak_bytes": 8, "oom_kills": 0, "pids": null,
    "restarts_seen": 2, "disk_bytes": 9, "disk_measured_at": null
  }}],
  "received_at": 1765700000120
}}"#
        )
    }

    #[test]
    fn real_shape_parses_and_ignores_unread_fields() {
        let s = parse_host_stats(body("running").as_bytes()).unwrap();
        assert_eq!(s.host, "h1");
        assert_eq!(s.timestamp_ms, 1_765_700_000_000);
        assert_eq!(s.received_at_ms, 1_765_700_000_120);
        assert_eq!((s.cpu_percent, s.cores), (Some(2.5), Some(2)));
        assert_eq!(s.memory.total, Some(100));
        assert_eq!(s.memory.used, Some(40));
        assert_eq!(s.memory.available, Some(60));
        assert_eq!(s.disks[0].available, Some(600));
        assert_eq!(s.disks[0].used_percent, Some(40.0));
        assert!(s.services[0].running);
        assert_eq!(s.services[0].mem_current_bytes, Some(7));
        assert_eq!(s.services[0].disk_bytes, Some(9));
    }

    #[test]
    fn error_body_is_read_only_when_it_has_the_shape() {
        assert_eq!(
            parse_ingest_error(br#"{"error":"no samples received yet"}"#).as_deref(),
            Some(NO_SAMPLES_TEXT)
        );
        assert_eq!(parse_ingest_error(b"<html>"), None);
        assert_eq!(parse_ingest_error(br#"{"other":1}"#), None);
    }

    #[test]
    fn unknown_service_state_is_malformed() {
        assert!(matches!(
            parse_host_stats(body("starting").as_bytes()),
            Err(SourceError::Malformed(_))
        ));
    }
}
