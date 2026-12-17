//! The service registry: the `[[service]]` tables of the hub's config file.
//!
//! Every struct refuses unknown keys, so a `token` key under a service is an
//! error. A check's error names the service by its configured name, or by its
//! position when the name is not valid, and never echoes a value.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use axum::http::Uri;
use serde::{Deserialize, Deserializer};

use crate::collectors::github::ServiceRepo;
use crate::release_rules::TagPattern;
use crate::sources::SourceError;
use crate::sources::github_rest::{check_env, check_repo};

/// The base path of every admin route, as in `contract::ADMIN_PREFIX`.
const PREFIX: &str = contract::ADMIN_PREFIX;

/// One service the hub knows.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    /// `owner/name` on GitHub.
    pub repo: String,
    /// The host name this service's host reports to the ingest service as.
    pub ingest_host: Option<String>,
    /// The service's admin base URL, ending in `/admin/v1`. Absent until the
    /// service implements the contract.
    pub admin_url: Option<AdminUrl>,
    pub deploy: Option<Deploy>,
    /// Present when the service may be released from the panel. `release = {}`
    /// turns it on with the defaults.
    pub release: Option<ReleaseConfig>,
}

/// How the service is released (P3-01).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseConfig {
    /// The tag pattern: a prefix and `<semver>`. Default `v<semver>`.
    #[serde(default)]
    pub tag_pattern: TagPattern,
    /// Names of checks (a check run's name or a status's context) that must be
    /// on the commit. With none named, one check run of any kind is enough.
    #[serde(default)]
    pub required_checks: Vec<String>,
    /// The one file that holds the version, and how it is read (P3-02).
    /// Default `Cargo.toml`, `cargo`. There is no "none".
    #[serde(default)]
    pub version_file: crate::version_file::VersionFile,
    /// The workflow that makes a pre-release when run with one boolean input
    /// set. Absent: the hub offers no alpha for the service.
    #[serde(default)]
    pub prerelease: Option<PrereleaseConfig>,
    /// The other files a version bump changes with the version file (P3-05):
    /// a lock file or an OpenAPI document. Absent or empty: only the version
    /// file changes. An older hub refuses the key.
    #[serde(default)]
    pub bump_files: Vec<crate::bump_edit::BumpFile>,
    /// The workflow a push of a stable tag runs (P3-04): a bare `*.yml` or
    /// `*.yaml` file name. The page follows its run. Default `release.yml`.
    #[serde(default = "default_release_workflow")]
    pub workflow: String,
}

fn default_release_workflow() -> String {
    "release.yml".to_string()
}

/// The workflow the hub starts to ask for an alpha, and the boolean input
/// that makes it publish.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrereleaseConfig {
    /// A bare workflow file name, `*.yml` or `*.yaml`.
    pub workflow: String,
    /// The input's plain name.
    pub input: String,
}

/// How the service is deployed.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deploy {
    /// A bare workflow file name, `*.yml` or `*.yaml`.
    pub workflow: String,
    pub environments: Vec<String>,
}

/// The routes the hub reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Manifest,
    Status,
    Metrics,
}

impl Route {
    fn segment(self) -> &'static str {
        match self {
            Route::Manifest => "manifest",
            Route::Status => "status",
            Route::Metrics => "metrics",
        }
    }
}

/// Why an admin URL was refused. The text is fixed and never holds the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminUrlError {
    Scheme,
    Host,
    Port,
    Path,
    Characters,
    PlainHttp,
}

impl fmt::Display for AdminUrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scheme => "must begin with http:// or https:// in lower case",
            Self::Host => "must name a lower-case DNS name, an IPv4 address or a bracketed IPv6 address",
            Self::Port => "has a port that is not 1 to 65535 in digits",
            Self::Path => "must end in exactly /admin/v1",
            Self::Characters => "holds a character that is not allowed (no userinfo, query, fragment, escape or space)",
            Self::PlainHttp => {
                "uses plain http for a host outside the tailnet and this machine: use https or a tailnet name"
            }
        })
    }
}

impl std::error::Error for AdminUrlError {}

/// The base URL of a service's admin routes, kept as its parts: scheme, host
/// and port. The text as typed is not kept, and every request URL is built
/// from the parts and the constant `/admin/v1`.
#[derive(Clone, PartialEq, Eq)]
pub struct AdminUrl {
    https: bool,
    host: String,
    port: Option<u16>,
}

impl AdminUrl {
    /// Checks `text` as described in the module doc of `docs/ARCHITECTURE.md`.
    pub fn parse(text: &str) -> Result<AdminUrl, AdminUrlError> {
        if !text.chars().all(|c| c.is_ascii_graphic()) {
            return Err(AdminUrlError::Characters);
        }
        let (https, rest) = if let Some(r) = text.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = text.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(AdminUrlError::Scheme);
        };
        if rest
            .chars()
            .any(|c| matches!(c, '@' | '?' | '#' | '%' | '\\'))
        {
            return Err(AdminUrlError::Characters);
        }
        let (authority, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => return Err(AdminUrlError::Path),
        };
        let (host_text, bracketed, port_text) = split_authority(authority)?;
        let host = parse_host(host_text, bracketed)?;
        let port = match port_text {
            None => None,
            Some(p) => Some(parse_port(p)?),
        };
        let path = path.strip_suffix('/').unwrap_or(path);
        if path != PREFIX {
            return Err(AdminUrlError::Path);
        }
        if !https && !plain_http_allowed(&host) {
            return Err(AdminUrlError::PlainHttp);
        }
        Ok(AdminUrl { https, host, port })
    }

    pub fn is_https(&self) -> bool {
        self.https
    }

    fn scheme(&self) -> &'static str {
        if self.https { "https" } else { "http" }
    }

    /// `host` or `host:port`, with an IPv6 host in brackets.
    pub fn authority(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.host),
            None => self.host.clone(),
        }
    }

    /// The URL of one route: the parts, `/admin/v1` and the route, checked to
    /// keep the scheme and the authority.
    pub fn join(&self, route: Route) -> Result<Uri, SourceError> {
        let refused = || SourceError::Refused("bad request URL".into());
        let uri: Uri = format!(
            "{}://{}{PREFIX}/{}",
            self.scheme(),
            self.authority(),
            route.segment()
        )
        .parse()
        .map_err(|_| refused())?;
        let same = uri.scheme_str() == Some(self.scheme())
            && uri
                .authority()
                .is_some_and(|a| a.as_str() == self.authority());
        if same { Ok(uri) } else { Err(refused()) }
    }
}

// Not derived, and no path: only the scheme and the authority are printed.
impl fmt::Debug for AdminUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AdminUrl({self})")
    }
}

impl fmt::Display for AdminUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme(), self.authority())
    }
}

impl<'de> Deserialize<'de> for AdminUrl {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        AdminUrl::parse(&text).map_err(|e| serde::de::Error::custom(format!("admin_url {e}")))
    }
}

/// Why an ingest URL was refused. The text is fixed and never holds the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestUrlError {
    Scheme,
    Host,
    Port,
    Path,
    Characters,
    PlainHttp,
}

impl fmt::Display for IngestUrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Path => "must have no path",
            Self::Scheme => "must begin with http:// or https:// in lower case",
            Self::Host => "must name a lower-case DNS name, an IPv4 address or a bracketed IPv6 address",
            Self::Port => "has a port that is not 1 to 65535 in digits",
            Self::Characters => "holds a character that is not allowed (no userinfo, query, fragment, escape or space)",
            Self::PlainHttp => {
                "uses plain http for a host outside the tailnet and this machine: use https or a tailnet name"
            }
        })
    }
}

impl std::error::Error for IngestUrlError {}

impl From<AdminUrlError> for IngestUrlError {
    fn from(e: AdminUrlError) -> Self {
        match e {
            AdminUrlError::Scheme => Self::Scheme,
            AdminUrlError::Host => Self::Host,
            AdminUrlError::Port => Self::Port,
            AdminUrlError::Path => Self::Path,
            AdminUrlError::Characters => Self::Characters,
            AdminUrlError::PlainHttp => Self::PlainHttp,
        }
    }
}

/// The three requests the hub makes of `ninja-ingest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestPath<'a> {
    Hosts,
    Stats(&'a str),
    Alerts(&'a str),
}

/// How many alert events one `alerts` request asks for. A hundred events fit
/// the body cap of the service wire.
pub const ALERT_LIMIT: u32 = 100;

/// The base URL of `ninja-ingest`, kept as its parts: scheme, host and port.
/// It has no path, and every request URL is built from the parts and one of
/// three fixed shapes. The one value from an answer that reaches a path is a
/// host name from the list, and only after [`valid_ingest_host`] passed it:
/// letters, digits, `.` and `-`, so it cannot hold `/`, `%`, `?` or `#`.
#[derive(Clone, PartialEq, Eq)]
pub struct IngestUrl {
    https: bool,
    host: String,
    port: Option<u16>,
}

impl IngestUrl {
    /// Checks `text`: the rules of [`AdminUrl`], with an empty path (or one
    /// `/`) in place of `/admin/v1`.
    pub fn parse(text: &str) -> Result<IngestUrl, IngestUrlError> {
        if !text.chars().all(|c| c.is_ascii_graphic()) {
            return Err(IngestUrlError::Characters);
        }
        let (https, rest) = if let Some(r) = text.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = text.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(IngestUrlError::Scheme);
        };
        if rest
            .chars()
            .any(|c| matches!(c, '@' | '?' | '#' | '%' | '\\'))
        {
            return Err(IngestUrlError::Characters);
        }
        let (authority, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => (rest, ""),
        };
        let (host_text, bracketed, port_text) = split_authority(authority)?;
        let host = parse_host(host_text, bracketed)?;
        let port = match port_text {
            None => None,
            Some(p) => Some(parse_port(p)?),
        };
        if !path.is_empty() && path != "/" {
            return Err(IngestUrlError::Path);
        }
        if !https && !plain_http_allowed(&host) {
            return Err(IngestUrlError::PlainHttp);
        }
        Ok(IngestUrl { https, host, port })
    }

    pub fn is_https(&self) -> bool {
        self.https
    }

    fn scheme(&self) -> &'static str {
        if self.https { "https" } else { "http" }
    }

    /// `host` or `host:port`, with an IPv6 host in brackets.
    pub fn authority(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.host),
            None => self.host.clone(),
        }
    }

    /// The URL of one request, checked to keep the scheme and the authority.
    /// A host name that fails [`valid_ingest_host`] is refused.
    pub fn join(&self, path: IngestPath<'_>) -> Result<Uri, SourceError> {
        let refused = || SourceError::Refused("bad request URL".into());
        let tail = match path {
            IngestPath::Hosts => "/hosts".to_string(),
            IngestPath::Stats(h) | IngestPath::Alerts(h) if !valid_ingest_host(h) => {
                return Err(SourceError::Refused("bad host name".into()));
            }
            IngestPath::Stats(h) => format!("/hosts/{h}/stats"),
            IngestPath::Alerts(h) => format!("/hosts/{h}/alerts?limit={ALERT_LIMIT}"),
        };
        let uri: Uri = format!("{}://{}{tail}", self.scheme(), self.authority())
            .parse()
            .map_err(|_| refused())?;
        let same = uri.scheme_str() == Some(self.scheme())
            && uri
                .authority()
                .is_some_and(|a| a.as_str() == self.authority());
        if same { Ok(uri) } else { Err(refused()) }
    }
}

// Not derived: only the scheme and the authority are printed.
impl fmt::Debug for IngestUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IngestUrl({self})")
    }
}

impl fmt::Display for IngestUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme(), self.authority())
    }
}

impl<'de> Deserialize<'de> for IngestUrl {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        IngestUrl::parse(&text).map_err(|e| serde::de::Error::custom(format!("ingest.url {e}")))
    }
}

/// The host, whether it was in brackets, and the port text if there is one.
fn split_authority(authority: &str) -> Result<(&str, bool, Option<&str>), AdminUrlError> {
    if let Some(inner) = authority.strip_prefix('[') {
        let end = inner.find(']').ok_or(AdminUrlError::Host)?;
        let after = &inner[end + 1..];
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or(AdminUrlError::Host)?),
        };
        return Ok((&inner[..end], true, port));
    }
    Ok(match authority.split_once(':') {
        Some((h, p)) => (h, false, Some(p)),
        None => (authority, false, None),
    })
}

/// The host as it is written in a URL: IPv6 in brackets.
fn parse_host(text: &str, bracketed: bool) -> Result<String, AdminUrlError> {
    if bracketed {
        let addr: Ipv6Addr = text.parse().map_err(|_| AdminUrlError::Host)?;
        return Ok(format!("[{addr}]"));
    }
    if text.parse::<Ipv4Addr>().is_ok() || is_dns_name(text) {
        Ok(text.to_string())
    } else {
        Err(AdminUrlError::Host)
    }
}

fn is_dns_name(text: &str) -> bool {
    if text.is_empty() || text.len() > 253 {
        return false;
    }
    // Digits and dots that are not an IPv4 address are not a name.
    if text.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    // The system resolver (glibc getaddrinfo) reads names such as
    // `0x08080808` or `0x7f000001` as IPv4 addresses. So a name with no dot
    // must begin with a letter, and no label may be `0x` and hex digits.
    if !text.contains('.') && !text.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
        return false;
    }
    text.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label
                .strip_prefix("0x")
                .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_hexdigit()))
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

fn parse_port(text: &str) -> Result<u16, AdminUrlError> {
    if text.is_empty() || text.len() > 5 || !text.chars().all(|c| c.is_ascii_digit()) {
        return Err(AdminUrlError::Port);
    }
    match text.parse::<u16>() {
        Ok(p) if p >= 1 => Ok(p),
        _ => Err(AdminUrlError::Port),
    }
}

/// Plain `http` only to the tailnet or this machine (D4). This is a check of
/// the text in the file, not of where the name resolves.
fn plain_http_allowed(host: &str) -> bool {
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return inner.parse::<Ipv6Addr>().is_ok_and(|a| {
            let s = a.segments();
            a == Ipv6Addr::LOCALHOST || (s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0)
        });
    }
    if let Ok(a) = host.parse::<Ipv4Addr>() {
        let [o0, o1, ..] = a.octets();
        return o0 == 127 || (o0 == 100 && (64..=127).contains(&o1));
    }
    host.ends_with(".ts.net") || !host.contains('.')
}

/// The name of a service's token variable's suffix: upper case, `-` as `_`.
pub fn service_token_var(name: &str) -> String {
    format!(
        "NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_{}",
        name.to_ascii_uppercase().replace('-', "_")
    )
}

/// The most `release.required_checks` entries.
const REQUIRED_CHECKS_MAX: usize = 32;
/// The most characters of one `release.required_checks` entry.
const REQUIRED_CHECK_LEN: usize = 100;

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 63
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub(crate) fn valid_ingest_host(host: &str) -> bool {
    (1..=253).contains(&host.len())
        && host != "."
        && host != ".."
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

fn valid_workflow(file: &str) -> bool {
    let stem = file
        .strip_suffix(".yml")
        .or_else(|| file.strip_suffix(".yaml"));
    file.len() <= 100
        && stem.is_some_and(|s| !s.is_empty())
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !file.starts_with('.')
}

/// A workflow input name: 1 to 100 ASCII letters, digits, `_` and `-`,
/// starting with a letter or `_`.
pub fn valid_input(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
}

/// Checks the services. Errors name a key and never echo a value.
pub fn validate(services: &[Service]) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::new();
    for (i, s) in services.iter().enumerate() {
        let label = if valid_name(&s.name) {
            format!("service {}", s.name)
        } else {
            format!("service {}", i + 1)
        };
        if !valid_name(&s.name) {
            return Err(format!(
                "{label}: name must be 1 to 63 characters: a lower-case letter, then lower-case letters, digits and -"
            ));
        }
        if seen.contains(&s.name.as_str()) {
            return Err(format!("{label}: name is used by an earlier service"));
        }
        seen.push(&s.name);
        if check_repo(&s.repo).is_err() {
            return Err(format!("{label}: repo must be owner/name"));
        }
        if s.ingest_host
            .as_deref()
            .is_some_and(|h| !valid_ingest_host(h))
        {
            return Err(format!(
                "{label}: ingest_host must be 1 to 253 characters of letters, digits, . and -"
            ));
        }
        if let Some(r) = &s.release {
            let checks = &r.required_checks;
            if checks.len() > REQUIRED_CHECKS_MAX {
                return Err(format!(
                    "{label}: release.required_checks has more than {REQUIRED_CHECKS_MAX} entries"
                ));
            }
            for (j, c) in checks.iter().enumerate() {
                let n = j + 1;
                if c.is_empty() || c.chars().count() > REQUIRED_CHECK_LEN {
                    return Err(format!(
                        "{label}: release.required_checks entry {n} must be 1 to {REQUIRED_CHECK_LEN} characters"
                    ));
                }
                if c.chars().any(char::is_control) {
                    return Err(format!(
                        "{label}: release.required_checks entry {n} has a control character"
                    ));
                }
                if c.trim() != c {
                    return Err(format!(
                        "{label}: release.required_checks entry {n} has white space at an end"
                    ));
                }
                if checks[..j].contains(c) {
                    return Err(format!(
                        "{label}: release.required_checks entry {n} repeats an earlier one"
                    ));
                }
            }
        }
        if let Some(r) = s.release.as_ref()
            && !valid_workflow(&r.workflow)
        {
            return Err(format!(
                "{label}: release.workflow must be a bare .yml or .yaml file name"
            ));
        }
        if let Some(p) = s.release.as_ref().and_then(|r| r.prerelease.as_ref()) {
            if !valid_workflow(&p.workflow) {
                return Err(format!(
                    "{label}: release.prerelease.workflow must be a bare .yml or .yaml file name"
                ));
            }
            if !valid_input(&p.input) {
                return Err(format!(
                    "{label}: release.prerelease.input must be a plain input name"
                ));
            }
            if s.deploy.as_ref().is_some_and(|d| d.workflow == p.workflow) {
                return Err(format!(
                    "{label}: release.prerelease.workflow must not be the deploy.workflow"
                ));
            }
        }
        if let Some(r) = s.release.as_ref().filter(|r| !r.bump_files.is_empty()) {
            use crate::bump_edit::{BUMP_FILES_MAX, BumpKind};
            use crate::version_file::VersionKind;
            let files = &r.bump_files;
            if files.len() > BUMP_FILES_MAX {
                return Err(format!(
                    "{label}: release.bump_files has more than {BUMP_FILES_MAX} entries"
                ));
            }
            for (j, f) in files.iter().enumerate() {
                let n = j + 1;
                if files[..j].iter().any(|g| g.path == f.path) {
                    return Err(format!(
                        "{label}: release.bump_files entry {n} repeats an earlier path"
                    ));
                }
                if f.path.as_str() == r.version_file.path.as_str() {
                    return Err(format!(
                        "{label}: release.bump_files entry {n} must not be the version_file.path"
                    ));
                }
                let needs = match f.kind {
                    BumpKind::CargoLock => Some(VersionKind::Cargo),
                    BumpKind::UvLock => Some(VersionKind::Pyproject),
                    BumpKind::Openapi => None,
                };
                if needs.is_some_and(|k| k != r.version_file.kind) {
                    return Err(format!(
                        "{label}: release.bump_files entry {n} has a kind that does not go with the version_file kind"
                    ));
                }
                if files[..j]
                    .iter()
                    .any(|g| g.kind == f.kind && f.kind != BumpKind::Openapi)
                {
                    return Err(format!(
                        "{label}: release.bump_files entry {n} repeats an earlier kind"
                    ));
                }
            }
        }
        if let Some(d) = &s.deploy {
            if !valid_workflow(&d.workflow) {
                return Err(format!(
                    "{label}: deploy.workflow must be a bare .yml or .yaml file name"
                ));
            }
            if d.environments.is_empty() {
                return Err(format!("{label}: deploy.environments is empty"));
            }
            for (j, e) in d.environments.iter().enumerate() {
                if check_env(e).is_err() {
                    return Err(format!(
                        "{label}: deploy.environments entry {} is not a valid name",
                        j + 1
                    ));
                }
                if d.environments[..j].contains(e) {
                    return Err(format!(
                        "{label}: deploy.environments entry {} repeats an earlier one",
                        j + 1
                    ));
                }
            }
        }
    }
    Ok(())
}

/// What the GitHub collector needs: one entry for each distinct `repo`, with
/// the environments of every service of that repository, first seen first. A
/// service with no `deploy` adds its repository with no environment.
pub fn service_repos(services: &[Service]) -> Vec<ServiceRepo> {
    let mut out: Vec<ServiceRepo> = Vec::new();
    for s in services {
        let envs: &[String] = s.deploy.as_ref().map_or(&[], |d| &d.environments);
        match out.iter_mut().find(|r| r.repo == s.repo) {
            Some(r) => {
                for e in envs {
                    if !r.environments.contains(e) {
                        r.environments.push(e.clone());
                    }
                }
            }
            None => out.push(ServiceRepo {
                name: s.name.clone(),
                repo: s.repo.clone(),
                environments: envs.to_vec(),
            }),
        }
    }
    out
}
