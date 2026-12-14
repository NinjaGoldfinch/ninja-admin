//! GitHub, for P1-01.
//!
//! The parse functions each take the body of one page of GitHub's REST answer.
//! Unknown values (a visibility, a check run status or conclusion, a commit
//! status state) are not errors: they map to an unknown case or are kept as
//! text, and the rest of the answer still parses. [`ci_state`] folds the runs
//! of every page into one state.

use std::future::Future;
use std::time::Duration;

use serde::Deserialize;

use super::{SourceError, from_body};

/// What the hub reads from GitHub.
pub trait GitHub {
    /// The repositories the App can see (`GET /installation/repositories`).
    fn repos(&self) -> impl Future<Output = Result<Vec<Repo>, SourceError>> + Send;
    /// CI state of a ref (`GET /repos/{o}/{r}/commits/{ref}/check-runs`).
    fn ci_state(
        &self,
        repo: &str,
        git_ref: &str,
    ) -> impl Future<Output = Result<CiState, SourceError>> + Send;
    /// Open pull requests (`GET /repos/{o}/{r}/pulls?state=open`).
    fn open_pulls(
        &self,
        repo: &str,
    ) -> impl Future<Output = Result<Vec<PullRequest>, SourceError>> + Send;
    /// The latest release, or `None` (`GET /repos/{o}/{r}/releases/latest`).
    fn latest_release(
        &self,
        repo: &str,
    ) -> impl Future<Output = Result<Option<Release>, SourceError>> + Send;
    /// Deployments to one environment (`GET /repos/{o}/{r}/deployments`).
    fn deployments(
        &self,
        repo: &str,
        environment: &str,
    ) -> impl Future<Output = Result<Vec<Deployment>, SourceError>> + Send;
    /// The latest status of each context of a ref
    /// (`GET /repos/{o}/{r}/commits/{ref}/status`).
    fn ref_statuses(
        &self,
        repo: &str,
        git_ref: &str,
    ) -> impl Future<Output = Result<RefStatuses, SourceError>> + Send;
}

/// Who can see a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Private,
    Internal,
    /// A value the hub does not know.
    Other,
}

/// One repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub full_name: String,
    pub name: String,
    pub visibility: Visibility,
    pub archived: bool,
    pub default_branch: String,
    /// RFC 3339, if the repository has been pushed to.
    pub pushed_at: Option<String>,
}

/// One check run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRun {
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
}

/// CI state of a ref.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiState {
    Passing,
    Failing,
    Pending,
    /// No check runs.
    None,
}

/// One open pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub draft: bool,
    pub author: String,
    pub updated_at: String,
}

/// One release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub name: Option<String>,
    pub published_at: Option<String>,
    pub prerelease: bool,
}

/// One deployment. `sha` is a commit id of 40 or 64 hex characters; it is not
/// checked, because the hub reads repositories of both git object formats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    pub id: u64,
    pub sha: String,
    pub git_ref: String,
    pub environment: String,
    pub created_at: String,
}

/// The state of a commit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    Success,
    Failure,
    Error,
    Pending,
    /// A value the hub does not know.
    Other,
}

/// One commit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStatus {
    pub context: String,
    pub state: StatusState,
    pub updated_at: String,
}

/// The latest status of each context of one ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefStatuses {
    pub sha: String,
    pub statuses: Vec<CommitStatus>,
}

impl RefStatuses {
    /// The status of one context, such as `staging/smoke` or `prod/deployed`.
    pub fn get(&self, context: &str) -> Option<&CommitStatus> {
        self.statuses.iter().find(|s| s.context == context)
    }
}

// The wire shapes below mirror GitHub's JSON. Unknown fields are ignored.

#[derive(Deserialize)]
struct WireRepos {
    repositories: Vec<WireRepo>,
}

#[derive(Deserialize)]
struct WireRepo {
    full_name: String,
    name: String,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    private: bool,
    #[serde(default)]
    archived: bool,
    default_branch: String,
    #[serde(default)]
    pushed_at: Option<String>,
}

#[derive(Deserialize)]
struct WireRuns {
    check_runs: Vec<WireRun>,
}

#[derive(Deserialize)]
struct WireRun {
    name: String,
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct WirePull {
    number: u64,
    title: String,
    #[serde(default)]
    draft: bool,
    user: WireUser,
    updated_at: String,
}

#[derive(Deserialize)]
struct WireUser {
    login: String,
}

#[derive(Deserialize)]
struct WireRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    prerelease: bool,
}

#[derive(Deserialize)]
struct WireDeployment {
    id: u64,
    sha: String,
    #[serde(rename = "ref")]
    git_ref: String,
    environment: String,
    created_at: String,
}

#[derive(Deserialize)]
struct WireCombined {
    sha: String,
    statuses: Vec<WireStatus>,
}

#[derive(Deserialize)]
struct WireStatus {
    context: String,
    state: String,
    #[serde(default)]
    updated_at: String,
}

/// Parses one page of `GET /installation/repositories`.
pub fn parse_repositories(body: &[u8]) -> Result<Vec<Repo>, SourceError> {
    let wire: WireRepos = from_body("repositories", body)?;
    Ok(wire
        .repositories
        .into_iter()
        .map(|r| {
            let visibility = match r.visibility.as_deref() {
                Some("public") => Visibility::Public,
                Some("private") => Visibility::Private,
                Some("internal") => Visibility::Internal,
                Some(_) => Visibility::Other,
                None if r.private => Visibility::Private,
                None => Visibility::Public,
            };
            Repo {
                full_name: r.full_name,
                name: r.name,
                visibility,
                archived: r.archived,
                default_branch: r.default_branch,
                pushed_at: r.pushed_at,
            }
        })
        .collect())
}

/// Parses one page of `GET /repos/{o}/{r}/commits/{ref}/check-runs`.
pub fn parse_check_runs(body: &[u8]) -> Result<Vec<CheckRun>, SourceError> {
    let wire: WireRuns = from_body("check runs", body)?;
    Ok(wire
        .check_runs
        .into_iter()
        .map(|r| CheckRun {
            name: r.name,
            status: r.status,
            conclusion: r.conclusion,
        })
        .collect())
}

/// Folds check runs (from every page) into one state.
///
/// A run whose status is not `completed` makes it Pending. Otherwise
/// `success`, `neutral` and `skipped` pass, and any other conclusion, known or
/// not, makes it Failing, so an unknown value is never shown as green.
pub fn ci_state(runs: &[CheckRun]) -> CiState {
    if runs.is_empty() {
        return CiState::None;
    }
    if runs.iter().any(|r| r.status != "completed") {
        return CiState::Pending;
    }
    let passed = |r: &CheckRun| {
        matches!(
            r.conclusion.as_deref(),
            Some("success" | "neutral" | "skipped")
        )
    };
    if runs.iter().all(passed) {
        CiState::Passing
    } else {
        CiState::Failing
    }
}

/// Parses one page of `GET /repos/{o}/{r}/pulls?state=open`.
pub fn parse_pulls(body: &[u8]) -> Result<Vec<PullRequest>, SourceError> {
    let wire: Vec<WirePull> = from_body("pull requests", body)?;
    Ok(wire
        .into_iter()
        .map(|p| PullRequest {
            number: p.number,
            title: p.title,
            draft: p.draft,
            author: p.user.login,
            updated_at: p.updated_at,
        })
        .collect())
}

/// Parses `GET /repos/{o}/{r}/releases/latest`.
pub fn parse_release(body: &[u8]) -> Result<Release, SourceError> {
    let wire: WireRelease = from_body("release", body)?;
    Ok(Release {
        tag: wire.tag_name,
        name: wire.name,
        published_at: wire.published_at,
        prerelease: wire.prerelease,
    })
}

/// Parses one page of `GET /repos/{o}/{r}/deployments`.
pub fn parse_deployments(body: &[u8]) -> Result<Vec<Deployment>, SourceError> {
    let wire: Vec<WireDeployment> = from_body("deployments", body)?;
    Ok(wire
        .into_iter()
        .map(|d| Deployment {
            id: d.id,
            sha: d.sha,
            git_ref: d.git_ref,
            environment: d.environment,
            created_at: d.created_at,
        })
        .collect())
}

/// Parses `GET /repos/{o}/{r}/commits/{ref}/status`.
pub fn parse_ref_statuses(body: &[u8]) -> Result<RefStatuses, SourceError> {
    let wire: WireCombined = from_body("commit statuses", body)?;
    Ok(RefStatuses {
        sha: wire.sha,
        statuses: wire
            .statuses
            .into_iter()
            .map(|s| CommitStatus {
                context: s.context,
                state: match s.state.as_str() {
                    "success" => StatusState::Success,
                    "failure" => StatusState::Failure,
                    "error" => StatusState::Error,
                    "pending" => StatusState::Pending,
                    _ => StatusState::Other,
                },
                updated_at: s.updated_at,
            })
            .collect(),
    })
}

/// Decides whether an answer is a rate limit, from its status and headers.
///
/// A 429 is always one. A 403 is one only with `retry-after` or with
/// `x-ratelimit-remaining: 0`; otherwise it is a refusal and this gives
/// `None`. `retry-after` wins over the reset time. A reset time in the past
/// gives zero. A header that does not parse is treated as absent.
pub fn rate_limit(
    status: u16,
    retry_after: Option<&str>,
    remaining: Option<&str>,
    reset: Option<&str>,
    now_epoch_secs: u64,
) -> Option<SourceError> {
    if status != 403 && status != 429 {
        return None;
    }
    let number = |h: Option<&str>| h.and_then(|v| v.trim().parse::<u64>().ok());
    let wait = if let Some(secs) = number(retry_after) {
        Some(secs)
    } else if number(remaining) == Some(0) {
        number(reset).map(|at| at.saturating_sub(now_epoch_secs))
    } else if status == 429 {
        None
    } else {
        return None;
    };
    Some(SourceError::RateLimited {
        retry_after: wait.map(Duration::from_secs),
    })
}
