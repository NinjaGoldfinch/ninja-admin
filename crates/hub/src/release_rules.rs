//! Release rules (P3-01): a pure answer to "may this version be released at
//! this commit now?". It has no route, no GitHub call, no clock, no I/O and no
//! logging, and it makes, moves and deletes no tag. P3-03 reads the inputs at
//! the moment of the release and calls it before it signs a tag.
//!
//! A service can be released only when it has a `release` table (`release = {}`
//! turns it on with the defaults).
//!
//! The first refusal wins, in this order: `no_release`, `version`,
//! `tag_exists`, `not_higher`, `commit`, `not_on_default_branch`,
//! `checks_failed`, `checks_pending`, `checks_missing`.
//!
//! # Reasons, next to the factory's kinds
//!
//! | name | meaning | the factory |
//! |---|---|---|
//! | `no_release` | the service has no `release` table | `not_enabled` |
//! | `version` | not the pattern's prefix and `MAJOR.MINOR.PATCH` | `bad_tag` |
//! | `tag_exists` | a tag of that name exists, at any commit | `exists` |
//! | `not_higher` | not above the latest stable tag | `not_higher` |
//! | `commit` | the commit is not a full id, or the statuses are of another | `commit` |
//! | `not_on_default_branch` | the commit is not on the default branch | none: the factory tags only the head (`no_head`, `head_moved`) |
//! | `checks_failed` | a check run or status failed | `checks` |
//! | `checks_pending` | a check run or status has not finished | `checks` |
//! | `checks_missing` | a required check is absent, or there is no check run | `checks` |
//!
//! Factory kinds with no name here: `unknown_project` (the route resolves the
//! service), `no_app`, `token`, `tags`, `fetch` and `not_fetched` (errors of a
//! read, which P3-03 maps), `in_progress`, `lost`, `released`, `tag_moved` and
//! `tag_gone` (the factory's own rows), `not_confirmed`, `way_in`, `notes` and
//! `decided_by` (P3-03's request).
//!
//! # Green
//!
//! A check run is green when it is `completed` with `success`, `neutral` or
//! `skipped`; a commit status is green at `success`. Every run counts,
//! including two of one name. With `required_checks` named, each must match a
//! run's name or a status's context; with none named, there must be at least
//! one check run.

use serde::{Deserialize, Deserializer, Serialize};

use crate::deploy_checks::VERSION_MAX;
use crate::registry::{ReleaseConfig, Service};
use crate::sources::github::{CheckRun, RefStatuses, StatusState, Tag, is_full_commit_id};

/// The most characters a tag pattern's prefix may have.
pub const PREFIX_MAX: usize = 32;

/// The default tag pattern.
pub const DEFAULT_PATTERN: &str = "v<semver>";

const SEMVER: &str = "<semver>";

/// A version, ordered by number: `2.9.0` is below `2.13.0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

fn number(part: &str) -> Option<u64> {
    if part.is_empty()
        || !part.bytes().all(|b| b.is_ascii_digit())
        || (part.len() > 1 && part.starts_with('0'))
    {
        return None;
    }
    part.parse::<u64>().ok()
}

/// `MAJOR.MINOR.PATCH`: three runs of ASCII digits joined by single dots, each
/// `0` or without a leading zero and fitting `u64`, and nothing after them.
fn parse_core(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let major = number(parts.next()?)?;
    let minor = number(parts.next()?)?;
    let patch = number(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(Version {
        major,
        minor,
        patch,
    })
}

/// The version of plain `MAJOR.MINOR.PATCH` text, by the rule the tag
/// pattern uses.
pub fn parse_version(text: &str) -> Option<Version> {
    parse_core(text)
}

impl Version {
    /// `MAJOR.MINOR.PATCH`, written again from the three numbers.
    pub fn text(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Why a tag pattern was refused. The text is fixed and never holds the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatternError;

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "release.tag_pattern must be a prefix of up to 32 letters, digits, - and _ \
             (not starting with - and not ending in a digit) followed by <semver>",
        )
    }
}

impl std::error::Error for PatternError {}

/// A tag pattern: a checked prefix, then `<semver>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagPattern {
    prefix: String,
}

impl Default for TagPattern {
    fn default() -> Self {
        Self { prefix: "v".into() }
    }
}

impl TagPattern {
    /// Checks the grammar: the text ends in exactly one `<semver>`, and the
    /// prefix before it is 0 to 32 ASCII letters, digits, `-` and `_`, does not
    /// begin with `-` and does not end in a digit, so every tag it makes is a
    /// valid git ref name.
    pub fn parse(text: &str) -> Result<Self, PatternError> {
        let prefix = text.strip_suffix(SEMVER).ok_or(PatternError)?;
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if prefix.len() > PREFIX_MAX
            || !prefix.chars().all(plain)
            || prefix.starts_with('-')
            || prefix
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_digit())
        {
            return Err(PatternError);
        }
        Ok(Self {
            prefix: prefix.into(),
        })
    }

    /// The text before `<semver>`.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The pattern as written, such as `v<semver>`.
    pub fn text(&self) -> String {
        format!("{}{SEMVER}", self.prefix)
    }

    /// The version of a tag name that is exactly this pattern's prefix and
    /// `MAJOR.MINOR.PATCH`. `None` for anything else: a pre-release, build
    /// text, leading zeros, a number too big for `u64`, another prefix, a name
    /// over [`VERSION_MAX`] bytes.
    pub fn stable_version(&self, tag: &str) -> Option<Version> {
        if tag.len() > VERSION_MAX {
            return None;
        }
        parse_core(tag.strip_prefix(self.prefix.as_str())?)
    }

    /// The tag name of a version.
    pub fn tag_for(&self, v: &Version) -> String {
        format!("{}{}.{}.{}", self.prefix, v.major, v.minor, v.patch)
    }
}

impl<'de> Deserialize<'de> for TagPattern {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        TagPattern::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// A stable tag: its name matches the pattern with nothing after the version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StableTag {
    pub name: String,
    pub version: Version,
    pub sha: String,
}

/// The stable tags of a repository, highest first. A pre-release tag, a tag of
/// another shape and a tag with leading zeros never enter it, so none counts as
/// the latest or toward any limit. There is no cap.
pub fn stable_tags(pattern: &TagPattern, tags: &[Tag]) -> Vec<StableTag> {
    let mut out: Vec<StableTag> = tags
        .iter()
        .filter_map(|t| {
            Some(StableTag {
                name: t.name.clone(),
                version: pattern.stable_version(&t.name)?,
                sha: t.sha.clone(),
            })
        })
        .collect();
    out.sort_by_key(|t| std::cmp::Reverse(t.version));
    out
}

/// The commit a release is for, and what is known about it.
#[derive(Clone, Copy)]
pub struct Candidate<'a> {
    /// The full commit id.
    pub commit: &'a str,
    /// Whether the commit is on the default branch (`head_in_base` of a
    /// compare of the default branch with it).
    pub on_default_branch: bool,
    /// Every check run of the commit.
    pub check_runs: &'a [CheckRun],
    /// The commit statuses of the commit.
    pub statuses: &'a RefStatuses,
}

/// A release the rules let through. It can be made only by [`check`], has no
/// public constructor, no `Default`, no `Deserialize` and no `From`, so P3-03's
/// signing code can take an `&Allowed` as proof that the rules passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowed {
    tag: String,
    version: Version,
    commit: String,
    previous: Option<String>,
}

impl Allowed {
    /// The tag name to create, as it was requested.
    pub fn tag(&self) -> &str {
        &self.tag
    }

    pub fn version(&self) -> Version {
        self.version
    }

    /// The commit to tag.
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// The name of the latest stable tag, if there is one.
    pub fn previous(&self) -> Option<&str> {
        self.previous.as_deref()
    }
}

/// Why a release is refused. It holds no data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    NoRelease,
    Version,
    TagExists,
    NotHigher,
    Commit,
    NotOnDefaultBranch,
    ChecksFailed,
    ChecksPending,
    ChecksMissing,
}

impl Refusal {
    pub const ALL: [Refusal; 9] = [
        Refusal::NoRelease,
        Refusal::Version,
        Refusal::TagExists,
        Refusal::NotHigher,
        Refusal::Commit,
        Refusal::NotOnDefaultBranch,
        Refusal::ChecksFailed,
        Refusal::ChecksPending,
        Refusal::ChecksMissing,
    ];

    /// The fixed name, equal to the text `Serialize` gives.
    pub fn name(self) -> &'static str {
        match self {
            Refusal::NoRelease => "no_release",
            Refusal::Version => "version",
            Refusal::TagExists => "tag_exists",
            Refusal::NotHigher => "not_higher",
            Refusal::Commit => "commit",
            Refusal::NotOnDefaultBranch => "not_on_default_branch",
            Refusal::ChecksFailed => "checks_failed",
            Refusal::ChecksPending => "checks_pending",
            Refusal::ChecksMissing => "checks_missing",
        }
    }

    /// Fixed text. It holds no version, tag, commit or check name.
    pub fn meaning(self) -> &'static str {
        match self {
            Refusal::NoRelease => "this service has not been switched on for releases",
            Refusal::Version => {
                "the version must be the tag prefix and three plain numbers, such as the pattern shows"
            }
            Refusal::TagExists => "a tag of that name already exists",
            Refusal::NotHigher => "the version must be higher than the latest stable tag",
            Refusal::Commit => "the commit must be a full commit id, with its own statuses",
            Refusal::NotOnDefaultBranch => "the commit is not on the default branch",
            Refusal::ChecksFailed => "a check on the commit has failed",
            Refusal::ChecksPending => "a check on the commit has not finished",
            Refusal::ChecksMissing => "a required check has not reported, or no check has run",
        }
    }
}

fn run_green(run: &CheckRun) -> bool {
    matches!(
        run.conclusion.as_deref(),
        Some("success" | "neutral" | "skipped")
    )
}

/// The checks rule of a release: no failed check, none pending, and the
/// required checks (or any one check run) present. The first refusal wins.
pub fn checks(release: &ReleaseConfig, candidate: &Candidate<'_>) -> Result<(), Refusal> {
    let runs = candidate.check_runs;
    let statuses = &candidate.statuses.statuses;
    let run_failed = |r: &CheckRun| r.status == "completed" && !run_green(r);
    if runs.iter().any(run_failed)
        || statuses.iter().any(|s| {
            matches!(
                s.state,
                StatusState::Failure | StatusState::Error | StatusState::Other
            )
        })
    {
        return Err(Refusal::ChecksFailed);
    }
    if runs.iter().any(|r| r.status != "completed")
        || statuses.iter().any(|s| s.state == StatusState::Pending)
    {
        return Err(Refusal::ChecksPending);
    }
    let missing = if release.required_checks.is_empty() {
        runs.is_empty()
    } else {
        release.required_checks.iter().any(|name| {
            !runs.iter().any(|r| &r.name == name) && !statuses.iter().any(|s| &s.context == name)
        })
    };
    if missing {
        return Err(Refusal::ChecksMissing);
    }
    Ok(())
}

/// Decides whether `requested`, the whole tag name as typed, may be released at
/// `candidate`. `tags` is every tag of the repository, read whole. The first
/// refusal wins. Nothing here creates, moves or deletes a tag.
pub fn check(
    service: &Service,
    candidate: &Candidate<'_>,
    tags: &[Tag],
    requested: &str,
) -> Result<Allowed, Refusal> {
    let release = service.release.as_ref().ok_or(Refusal::NoRelease)?;
    let pattern = &release.tag_pattern;

    let version = pattern
        .stable_version(requested)
        .filter(|v| pattern.tag_for(v) == requested)
        .ok_or(Refusal::Version)?;

    if tags.iter().any(|t| t.name == requested) {
        return Err(Refusal::TagExists);
    }

    let stable = stable_tags(pattern, tags);
    if let Some(latest) = stable.first()
        && version <= latest.version
    {
        return Err(Refusal::NotHigher);
    }

    if !is_full_commit_id(candidate.commit) || candidate.statuses.sha != candidate.commit {
        return Err(Refusal::Commit);
    }
    if !candidate.on_default_branch {
        return Err(Refusal::NotOnDefaultBranch);
    }

    checks(release, candidate)?;

    Ok(Allowed {
        tag: requested.to_string(),
        version,
        commit: candidate.commit.to_string(),
        previous: stable.first().map(|t| t.name.clone()),
    })
}

/// A pre-release tag of one declared version, such as `v0.1.0-alpha.23`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreTag {
    pub name: String,
    pub label: String,
    pub number: u64,
    pub sha: String,
}

/// The pre-release tags of `core`: exactly the pattern's prefix, the core,
/// `-`, a label of 1 to 20 ASCII letters, `.` and a number with no leading
/// zero that fits `u64`; at most 64 bytes. Newest first by the label as text,
/// then by the number as a number (semver's order).
pub fn prereleases_of(pattern: &TagPattern, core: &Version, tags: &[Tag]) -> Vec<PreTag> {
    let head = format!("{}{}-", pattern.prefix(), core.text());
    let mut out: Vec<PreTag> = tags
        .iter()
        .filter(|t| t.name.len() <= 64)
        .filter_map(|t| {
            let rest = t.name.strip_prefix(head.as_str())?;
            let (label, n) = rest.split_once('.')?;
            if !(1..=20).contains(&label.len()) || !label.bytes().all(|b| b.is_ascii_alphabetic()) {
                return None;
            }
            Some(PreTag {
                name: t.name.clone(),
                label: label.to_string(),
                number: number(n)?,
                sha: t.sha.clone(),
            })
        })
        .collect();
    out.sort_by(|a, b| (&b.label, b.number, &b.name).cmp(&(&a.label, a.number, &a.name)));
    out
}
