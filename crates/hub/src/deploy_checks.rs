//! Deploy checks (P2-02): a pure answer to "may this version be deployed to
//! this environment now?". It has no route, no GitHub call, no clock, no I/O
//! and no logging; P2-03 calls it before it dispatches a workflow. The caller
//! works out whether the session's step-up is fresh and passes a bool.
//!
//! The first refusal wins, in this order: `no_deploy`, `environment`,
//! `version`, `no_gate` or `break_glass_reason`, `already_live`, `under_way`,
//! then, for production, `not_passed_staging` or `statuses_unknown`, and last
//! `step_up_required`.
//!
//! # Reasons, next to `ngf-deploy`'s messages
//!
//! | name | meaning | `ngf-deploy` |
//! |---|---|---|
//! | `no_deploy` | the service has no `deploy` table | "has no deploy.yml yet" (the hub knows the config, not the file) |
//! | `environment` | not `staging` or `prod`, or not configured | "-e takes prod or staging" |
//! | `version` | empty, or not a release tag | "-v needs a version" and, in part, "has no tag" (the hub cannot know whether a well-formed tag exists) |
//! | `already_live` | the version is live in that environment | "already live on <env>; nothing to do" (no `-f`) |
//! | `under_way` | a run for that environment is in progress, of any version | "a deploy of <v> to <env> is already under way" (that counts the same version only) |
//! | `not_passed_staging` | no `staging/smoke` or `prod/deployed` at success | "has passed neither staging nor prod before" |
//! | `statuses_unknown` | hub only: the hub has not read this tag's statuses | none: `ngf-deploy` reads any tag |
//! | `no_gate` | a break-glass reason where there is no staging gate | "-b is for prod; staging has no gate" |
//! | `break_glass_reason` | the reason is missing, too short or long, or not printable | "-b needs a reason" (empty only) |
//! | `step_up_required` | hub only: a production deploy needs a fresh step-up | none: `ngf-deploy` runs on the owner's own `gh` login |
//!
//! `ngf-deploy` reasons the hub cannot know or does not need: "has no
//! releases" and "has no tag" (the hub does not hold every tag), "unknown
//! service" (the route resolves it first), "gh is not logged in" and "needs gh"
//! (no local CLI), and the option errors (a hub request is one service).
//!
//! A reason given for a production deploy whose version has passed is not
//! used: the result is [`Gate::Passed`] and the reason is dropped, not kept.
//!
//! The break-glass text is never logged. [`BreakGlassReason`] prints as
//! redacted, has no `Display` and no `Serialize`; `as_str` is for P2-03's
//! audit row and the workflow input only.

use std::fmt;

use serde::Serialize;

use crate::board::{DeployRow, PROD, STAGING};
use crate::collectors::github::ReleaseStatuses;
use crate::registry::Service;
use crate::sources::github::{CommitStatus, StatusState};

/// The fewest characters a break-glass reason may have, after trimming. The
/// range is the hub's own value.
pub const BREAK_GLASS_MIN: usize = 10;
/// The most characters a break-glass reason may have, after trimming.
pub const BREAK_GLASS_MAX: usize = 300;
/// The most bytes a version may have.
pub const VERSION_MAX: usize = 64;

/// One deploy request.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub environment: &'a str,
    pub version: &'a str,
    /// Whether the session's step-up check is fresh.
    pub step_up_fresh: bool,
    /// The raw break-glass text, checked by [`check`].
    pub break_glass: Option<&'a str>,
}

impl fmt::Debug for Request<'_> {
    // The reason text is never printed, only whether there is one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("environment", &self.environment)
            .field("version", &self.version)
            .field("step_up_fresh", &self.step_up_fresh)
            .field("break_glass_given", &self.break_glass.is_some())
            .finish()
    }
}

/// A validated break-glass reason: trimmed, 10 to 300 characters, one printable
/// line. It can be made only by [`check`], so one that exists is valid.
#[derive(Clone, PartialEq, Eq)]
pub struct BreakGlassReason(String);

impl BreakGlassReason {
    /// The trimmed text. It is for P2-03's audit row and the workflow input
    /// only, never for a log line.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BreakGlassReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BreakGlassReason(<redacted>)")
    }
}

/// Which gate let a deploy through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// A staging deploy: no gate.
    NoGate,
    /// `staging/smoke` or `prod/deployed` is at success.
    Passed,
    /// The service has no staging environment; the step-up was fresh.
    NoStaging,
    /// The staging rule was skipped with a written reason.
    BreakGlass(BreakGlassReason),
}

/// A deploy the check lets through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowed {
    pub environment: String,
    pub version: String,
    pub gate: Gate,
}

/// Why a deploy is refused. It holds no data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    NoDeploy,
    Environment,
    Version,
    AlreadyLive,
    UnderWay,
    NotPassedStaging,
    StatusesUnknown,
    NoGate,
    BreakGlassReason,
    StepUpRequired,
}

impl Refusal {
    pub const ALL: [Refusal; 10] = [
        Refusal::NoDeploy,
        Refusal::Environment,
        Refusal::Version,
        Refusal::AlreadyLive,
        Refusal::UnderWay,
        Refusal::NotPassedStaging,
        Refusal::StatusesUnknown,
        Refusal::NoGate,
        Refusal::BreakGlassReason,
        Refusal::StepUpRequired,
    ];

    /// The fixed name; the same as its serde text.
    pub fn name(self) -> &'static str {
        match self {
            Refusal::NoDeploy => "no_deploy",
            Refusal::Environment => "environment",
            Refusal::Version => "version",
            Refusal::AlreadyLive => "already_live",
            Refusal::UnderWay => "under_way",
            Refusal::NotPassedStaging => "not_passed_staging",
            Refusal::StatusesUnknown => "statuses_unknown",
            Refusal::NoGate => "no_gate",
            Refusal::BreakGlassReason => "break_glass_reason",
            Refusal::StepUpRequired => "step_up_required",
        }
    }

    /// Fixed text. It never holds the version, the environment or the reason.
    pub fn meaning(self) -> &'static str {
        match self {
            Refusal::NoDeploy => "the service has no deploy workflow configured",
            Refusal::Environment => {
                "the environment must be staging or prod, and one the service deploys to"
            }
            Refusal::Version => "the version must be a release tag such as v1.2.3",
            Refusal::AlreadyLive => "already live on that environment; nothing to do",
            Refusal::UnderWay => {
                "a deploy to that environment is already under way; nothing started"
            }
            Refusal::NotPassedStaging => {
                "the version has passed neither staging (staging/smoke) nor prod before (prod/deployed)"
            }
            Refusal::StatusesUnknown => "the statuses of that version have not been read",
            Refusal::NoGate => {
                "a break-glass reason is only for a production deploy with a staging gate"
            }
            Refusal::BreakGlassReason => {
                "a break-glass reason needs 10 to 300 printable characters on one line"
            }
            Refusal::StepUpRequired => "a production deploy needs a fresh step-up check",
        }
    }
}

/// Whether `v` is a release tag: `v`, three runs of ASCII digits separated by
/// dots, then optionally `-` and one or more of ASCII letters, digits and
/// dots; at most [`VERSION_MAX`] bytes. Nothing is trimmed.
pub fn is_release_tag(v: &str) -> bool {
    let b = v.as_bytes();
    if b.len() > VERSION_MAX || b.first() != Some(&b'v') {
        return false;
    }
    let mut i = 1;
    for part in 0..3 {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
        if part < 2 {
            if b.get(i) != Some(&b'.') {
                return false;
            }
            i += 1;
        }
    }
    if i == b.len() {
        return true;
    }
    if b[i] != b'-' {
        return false;
    }
    let rest = &b[i + 1..];
    !rest.is_empty() && rest.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'.')
}

/// Whether `v` is a main build's label: a release tag whose part after the
/// first `-` is `main.` and one or more hex digits, as in
/// `v0.5.0-main.0123456789ab`. kage-api's `staging-main.yml` names its deploy
/// job "Deploy v<version>-main.<12 hex> to staging (main)". The rollback list
/// and the collector's history count use this to keep such labels out. Only
/// lower-case hex is accepted, as kage-api writes it.
pub fn is_main_build(v: &str) -> bool {
    is_release_tag(v)
        && v.split_once('-')
            .and_then(|(_, r)| r.strip_prefix("main."))
            .is_some_and(|h| {
                !h.is_empty() && h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            })
}

fn invisible(c: char) -> bool {
    matches!(c,
        '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

fn validate_reason(raw: &str) -> Option<BreakGlassReason> {
    let t = raw.trim();
    let n = t.chars().count();
    if !(BREAK_GLASS_MIN..=BREAK_GLASS_MAX).contains(&n) {
        return None;
    }
    if t.chars()
        .any(|c| c.is_control() || (c.is_whitespace() && c != ' ') || invisible(c))
    {
        return None;
    }
    Some(BreakGlassReason(t.to_string()))
}

fn success(s: &Option<CommitStatus>) -> bool {
    matches!(s, Some(c) if c.state == StatusState::Success)
}

/// Checks one deploy request. The first refusal wins.
pub fn check(
    service: &Service,
    row: &DeployRow,
    statuses: &[ReleaseStatuses],
    req: &Request,
) -> Result<Allowed, Refusal> {
    let deploy = service.deploy.as_ref().ok_or(Refusal::NoDeploy)?;
    let env = req.environment;
    if (env != STAGING && env != PROD) || !deploy.environments.iter().any(|e| e == env) {
        return Err(Refusal::Environment);
    }
    if !is_release_tag(req.version) {
        return Err(Refusal::Version);
    }
    let has_staging = deploy.environments.iter().any(|e| e == STAGING);
    let reason = match req.break_glass {
        None => None,
        Some(raw) => {
            if env != PROD || !has_staging {
                return Err(Refusal::NoGate);
            }
            Some(validate_reason(raw).ok_or(Refusal::BreakGlassReason)?)
        }
    };
    let live = if env == STAGING {
        row.staging.as_ref().map(|s| s.version.as_str())
    } else {
        row.production.as_ref().map(|p| p.version.as_str())
    };
    if live == Some(req.version) {
        return Err(Refusal::AlreadyLive);
    }
    if row.in_progress.iter().any(|p| p.environment == env) {
        return Err(Refusal::UnderWay);
    }
    let allow = |gate| {
        Ok(Allowed {
            environment: env.to_string(),
            version: req.version.to_string(),
            gate,
        })
    };
    if env == STAGING {
        return allow(Gate::NoGate);
    }
    let entry = statuses.iter().find(|s| s.tag == req.version);
    let gate = if !has_staging {
        Gate::NoStaging
    } else if entry.is_some_and(|s| success(&s.staging_smoke) || success(&s.prod_deployed)) {
        Gate::Passed
    } else if let Some(r) = reason {
        Gate::BreakGlass(r)
    } else if entry.is_some() {
        return Err(Refusal::NotPassedStaging);
    } else {
        return Err(Refusal::StatusesUnknown);
    };
    if !req.step_up_fresh {
        return Err(Refusal::StepUpRequired);
    }
    allow(gate)
}
