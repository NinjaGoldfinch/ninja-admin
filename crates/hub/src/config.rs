//! The config file. Every struct refuses unknown keys. No field holds a
//! secret (a service's token, the Discord webhook URL and the Cloudflare token
//! come from the environment only), and an error never prints the file's text.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::{Deserializer, Error as _, MapAccess, Visitor};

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
    /// Passkey sign-in. Absent: the hub starts, and every `/api` request is
    /// refused with 401.
    #[serde(default)]
    pub auth: Option<AuthConfig>,
    /// Cloudflare R2 summaries (P4-02). Absent: the collector does not run. It
    /// also needs the token variable.
    #[serde(default)]
    pub cloudflare: Option<CloudflareConfig>,
    /// Who a release tag says made it (P3-03). Absent: no release is made.
    #[serde(default)]
    pub release_signing: Option<ReleaseSigningConfig>,
}

/// The `[release_signing]` table: the tagger written into each tag. The key
/// itself is in the environment only. The key names and the rules are
/// **Proposed**. An error names the key, never the value.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSigningConfig {
    pub tagger_name: String,
    pub tagger_email: String,
}

// By hand: the name and the email are not printed.
impl std::fmt::Debug for ReleaseSigningConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReleaseSigningConfig(<set>)")
    }
}

impl ReleaseSigningConfig {
    fn validate(&self) -> Result<(), String> {
        if !crate::signing::valid_tagger_name(&self.tagger_name) {
            return Err("release_signing.tagger_name is not valid".into());
        }
        if !crate::signing::valid_tagger_email(&self.tagger_email) {
            return Err("release_signing.tagger_email is not valid".into());
        }
        Ok(())
    }

    pub fn tagger(&self) -> crate::signing::Tagger {
        crate::signing::Tagger {
            name: self.tagger_name.clone(),
            email: self.tagger_email.clone(),
        }
    }
}

/// The `[cloudflare]` table. The account id and the zone ids are not secrets,
/// but they are never logged, and `Debug` prints them as `<set>`. The token is
/// not here: it comes from the environment only, so a `token` key is an
/// unknown key. The key names are **Proposed**.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudflareConfig {
    /// The account id: 32 lower-case hex characters.
    pub account_id: String,
    /// Zones whose requests are summarised (P4-03): up to 10 [`Zone`]s, no
    /// repeated id or name. Empty or absent: the request collector does not
    /// run. The token needs Zone > Analytics > Read.
    #[serde(default)]
    pub zones: Vec<Zone>,
}

/// One entry of `[cloudflare] zones`: the id as text, or a table
/// `{ id = "...", name = "..." }`. The id is 32 lower-case hex characters. The
/// name is what the Traffic screen shows: a lower-case DNS name. It is treated
/// like the id: never logged, and `Debug` prints it as `<set>`.
#[derive(Clone, PartialEq, Eq)]
pub struct Zone {
    pub id: String,
    pub name: Option<String>,
}

// By hand: neither the id nor the name is to be printed.
impl std::fmt::Debug for Zone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = if self.name.is_some() {
            "<set>"
        } else {
            "<unset>"
        };
        f.debug_struct("Zone")
            .field("id", &format_args!("<set>"))
            .field("name", &format_args!("{name}"))
            .finish()
    }
}

// By hand, not an untagged enum: its error would be vague, and every message
// here must be fixed text.
impl<'de> Deserialize<'de> for Zone {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ZoneVisitor)
    }
}

struct ZoneVisitor;

impl<'de> Visitor<'de> for ZoneVisitor {
    type Value = Zone;

    // [`redact`] keeps this text after "expected": it holds no value.
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a cloudflare.zones entry: a zone id as text, or a table with id and name")
    }

    fn visit_str<E: serde::de::Error>(self, id: &str) -> Result<Zone, E> {
        Ok(Zone {
            id: id.to_string(),
            name: None,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Zone, A::Error> {
        let (mut id, mut name) = (None, None);
        while let Some(key) = map.next_key::<String>()? {
            let slot = match key.as_str() {
                "id" => &mut id,
                "name" => &mut name,
                // The key is not repeated: a mistyped one could be a domain.
                _ => {
                    return Err(A::Error::custom(
                        "cloudflare.zones has a table with a key that is not id or name",
                    ));
                }
            };
            *slot = Some(map.next_value::<String>().map_err(|_| {
                A::Error::custom("cloudflare.zones has an id or a name that is not text")
            })?);
        }
        let id =
            id.ok_or_else(|| A::Error::custom("cloudflare.zones has a table without an id"))?;
        Ok(Zone { id, name })
    }
}

// By hand: the ids are not to be printed.
impl std::fmt::Debug for CloudflareConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudflareConfig")
            .field("account_id", &format_args!("<set>"))
            .field("zones", &self.zones)
            .finish()
    }
}

fn is_hex32(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl CloudflareConfig {
    fn validate(&self) -> Result<(), String> {
        if !is_hex32(&self.account_id) {
            return Err("cloudflare.account_id is not 32 lower-case hex characters".into());
        }
        if self.zones.len() > crate::sources::cloudflare::MAX_ZONES {
            return Err(format!(
                "cloudflare.zones has more than {} entries",
                crate::sources::cloudflare::MAX_ZONES
            ));
        }
        if self.zones.iter().any(|z| !is_hex32(&z.id)) {
            return Err(
                "cloudflare.zones has an entry that is not 32 lower-case hex characters".into(),
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        if !self.zones.iter().all(|z| seen.insert(z.id.as_str())) {
            return Err("cloudflare.zones has a duplicate entry".into());
        }
        let names = || self.zones.iter().filter_map(|z| z.name.as_deref());
        if !names().all(valid_dns_name) {
            return Err("cloudflare.zones has a name that is not a lower-case DNS name".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        if !names().all(|n| seen.insert(n)) {
            return Err("cloudflare.zones has a duplicate name".into());
        }
        Ok(())
    }
}

/// The `[auth]` table. No field holds a secret.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// The WebAuthn relying party id: a lower-case DNS name that is not an IP
    /// address, or `localhost`.
    pub rp_id: String,
    /// What the browser's address bar shows: `https://` and the `rp_id` with an
    /// optional port that is not 443, or `http://localhost` with an optional
    /// port that is not 80 when `rp_id` is `localhost`.
    pub origin: String,
    /// The `Host` values the hub answers on. Default: the origin's host and
    /// port.
    #[serde(default)]
    pub hosts: Option<Vec<String>>,
}

fn valid_dns_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 253 || name.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    let labels: Vec<&str> = name.split('.').collect();
    let label_ok = |l: &&str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    // A last label of digits only would read as an address.
    labels.iter().all(label_ok)
        && !labels
            .last()
            .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
}

/// `host` or `host:port`, with a port in 1..=65535 and no leading zero.
fn split_port(text: &str) -> Option<(&str, Option<u16>)> {
    match text.split_once(':') {
        None => Some((text, None)),
        Some((host, port)) => {
            let ok = !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && !port.starts_with('0');
            let n: u16 = port.parse().ok().filter(|_| ok)?;
            Some((host, Some(n)))
        }
    }
}

impl AuthConfig {
    fn validate(&self) -> Result<(), String> {
        if self.rp_id != "localhost" && !valid_dns_name(&self.rp_id) {
            return Err("auth.rp_id is not a lower-case DNS name or localhost".into());
        }
        let bad_origin = || {
            "auth.origin must be https:// and the rp_id with an optional port that is not 443, \
             or http://localhost with an optional port that is not 80 when rp_id is localhost"
                .to_string()
        };
        let (secure, rest) = match (
            self.origin.strip_prefix("https://"),
            self.origin.strip_prefix("http://"),
        ) {
            (Some(rest), _) => (true, rest),
            (_, Some(rest)) => (false, rest),
            _ => return Err(bad_origin()),
        };
        let (host, port) = split_port(rest).ok_or_else(bad_origin)?;
        let default_port = if secure { 443 } else { 80 };
        if host != self.rp_id || port == Some(default_port) {
            return Err(bad_origin());
        }
        if !secure && self.rp_id != "localhost" {
            return Err(bad_origin());
        }
        for h in self.hosts.iter().flatten() {
            let ok = split_port(h).is_some_and(|(name, _)| {
                name == "localhost"
                    || valid_dns_name(name)
                    || name
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_ipv4())
            });
            if !ok {
                return Err("auth.hosts holds a value that is not a lower-case host[:port]".into());
            }
        }
        if self.hosts.as_ref().is_some_and(Vec::is_empty) {
            return Err("auth.hosts is empty".into());
        }
        Ok(())
    }

    /// The `Host` values to accept: `hosts`, or the origin's host and port.
    pub fn accepted_hosts(&self) -> Vec<String> {
        match &self.hosts {
            Some(h) => h.clone(),
            None => vec![
                self.origin
                    .split_once("://")
                    .map_or(self.origin.as_str(), |(_, r)| r)
                    .to_string(),
            ],
        }
    }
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
        if let Some(auth) = &self.auth {
            auth.validate()?;
        }
        if let Some(cloudflare) = &self.cloudflare {
            cloudflare.validate()?;
        }
        if let Some(release_signing) = &self.release_signing {
            release_signing.validate()?;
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
