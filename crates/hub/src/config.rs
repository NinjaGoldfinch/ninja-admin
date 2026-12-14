//! The config file. Every struct refuses unknown keys. No field holds a
//! secret (a service's token comes from the environment), and an error never prints the file's text.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::registry::{self, IngestUrl, Service};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub storage: Storage,
    /// The service registry: `[[service]]` tables, in the order written.
    #[serde(default, rename = "service")]
    pub services: Vec<Service>,
    /// `ninja-ingest`, read for the Hosts screen. Absent: the hosts collector
    /// does not run.
    #[serde(default)]
    pub ingest: Option<IngestConfig>,
}

/// The `[ingest]` table. ninja-ingest's read routes take no token, so there is
/// no secret here, and any other key is an error.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestConfig {
    /// Scheme, host and optional port, with no path.
    pub url: IngestUrl,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// The main listener: `/healthz` and `/readyz`.
    pub listen: SocketAddr,
    /// The admin listener, on the tailnet interface (D4).
    pub admin_listen: SocketAddr,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    pub database: PathBuf,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("config {}: cannot read: {}", path.display(), e.kind()))?;
        Config::parse(&text, &path.display().to_string())
    }

    /// Parses and validates. `name` is only used in error text.
    pub fn parse(text: &str, name: &str) -> Result<Config, String> {
        let config: Config = toml::from_str(text).map_err(|err| {
            // `Display` of the toml error prints the offending line, which
            // could be a secret: use the message and the line number only.
            let message = redact(err.message());
            let line = err
                .span()
                .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
            match line {
                Some(n) => format!("config {name}: line {n}: {message}"),
                None => format!("config {name}: {message}"),
            }
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        let s = &self.server;
        if s.listen.ip().is_unspecified() {
            return Err(format!(
                "server.listen {} is an unspecified address; bind a specific one",
                s.listen
            ));
        }
        if s.admin_listen.ip().is_unspecified() {
            return Err(format!(
                "server.admin_listen {} is an unspecified address; bind the tailnet interface",
                s.admin_listen
            ));
        }
        if s.listen == s.admin_listen {
            return Err(format!(
                "server.listen and server.admin_listen are both {}",
                s.listen
            ));
        }
        if self.storage.database.as_os_str().is_empty() {
            return Err("storage.database is empty".into());
        }
        registry::validate(&self.services)?;
        Ok(())
    }
}

/// serde quotes the unexpected value in `invalid type` and `invalid value`
/// messages. Keep only what was expected.
fn redact(message: &str) -> String {
    for kind in ["invalid type", "invalid value"] {
        if message.starts_with(kind) {
            return match message.rfind(", expected ") {
                Some(i) => format!("{kind}{}", &message[i..]),
                None => kind.to_string(),
            };
        }
    }
    message.to_string()
}
