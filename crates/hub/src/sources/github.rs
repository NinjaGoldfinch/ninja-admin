//! GitHub, for P1-01.
//!
//! The parse functions each take the body of one page of GitHub's REST answer.
//! Unknown values (a visibility, a check run status or conclusion, a commit
//! status state) are not errors: they map to an unknown case or are kept as
//! text, and the rest of the answer still parses. [`ci_state`] folds the runs
//! of every page into one state.

use std::future::Future;
use std::time::Duration;

use serde::{Deserialize, Serialize};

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
    /// The newest status of one deployment, or `None` if it has none
    /// (`GET /repos/{o}/{r}/deployments/{id}/statuses?per_page=1`).
    fn deployment_status(
        &self,
        repo: &str,
        deployment_id: u64,
    ) -> impl Future<Output = Result<Option<DeploymentStatus>, SourceError>> + Send;
    /// One Actions job (`GET /repos/{o}/{r}/actions/jobs/{id}`).
    fn job(&self, repo: &str, job_id: u64)
    -> impl Future<Output = Result<Job, SourceError>> + Send;
}

/// The reads a release needs (P3-01). Each is a GET.
///
/// No collector and no route calls these until P3-03. Commits are named by a
/// full id only (see [`is_full_commit_id`]): GitHub also answers for a branch
/// name or a short id, which would be a moving target.
pub trait ReleaseReads {
    /// Every tag with the commit it ends at (`GET /repos/{o}/{r}/tags`). A
    /// list that is too long to read whole is an error, never a short list: a
    /// short list could hide an existing tag or the latest stable one.
    fn tags(&self, repo: &str) -> impl Future<Output = Result<Vec<Tag>, SourceError>> + Send;
    /// How `commit` stands to `base`
    /// (`GET /repos/{o}/{r}/compare/{base}...{commit}`).
    fn compare(
        &self,
        repo: &str,
        base: &str,
        commit: &str,
    ) -> impl Future<Output = Result<Comparison, SourceError>> + Send;
    /// Every check run of one commit, with names
    /// (`GET /repos/{o}/{r}/commits/{commit}/check-runs`).
    fn check_runs(
        &self,
        repo: &str,
        commit: &str,
    ) -> impl Future<Output = Result<Vec<CheckRun>, SourceError>> + Send;
    /// One file at one commit
    /// (`GET /repos/{o}/{r}/contents/{path}?ref={commit}`). `commit` is a full
    /// commit id only and `ref` is always sent. `path` must pass
    /// [`is_repo_path`].
    ///
    /// GitHub answers 404 for a missing file, for a commit it does not know
    /// and for a repository the App cannot see, so all three are
    /// [`FileAt::Missing`]; P3-03 reads the compare for the same commit first.
    /// Any other status keeps the usual mapping (a 403 is an error, never
    /// `Missing`). No collector and no route calls this until P3-03.
    fn file_at(
        &self,
        repo: &str,
        path: &str,
        commit: &str,
    ) -> impl Future<Output = Result<FileAt, SourceError>> + Send;

    /// The default branch and the commit at its head
    /// (`GET /repos/{o}/{r}` and `GET /repos/{o}/{r}/branches/{branch}`).
    fn default_head(
        &self,
        repo: &str,
    ) -> impl Future<Output = Result<BranchHead, SourceError>> + Send;
    /// The commits between a tag and a commit, one page of the compare
    /// (`GET /repos/{o}/{r}/compare/{tag}...{commit}?per_page=100`), oldest
    /// first, with the total.
    fn commits_since(
        &self,
        repo: &str,
        base_tag: &str,
        commit: &str,
    ) -> impl Future<Output = Result<CommitsSince, SourceError>> + Send;
    /// The GitHub release of a tag (`GET /repos/{o}/{r}/releases/tags/{tag}`);
    /// a 404 is `None`.
    fn release_by_tag(
        &self,
        repo: &str,
        tag: &str,
    ) -> impl Future<Output = Result<Option<GhRelease>, SourceError>> + Send;
    /// The runs of one workflow file made by a push of one commit
    /// (`GET /repos/{o}/{r}/actions/workflows/{workflow}/runs?event=push&head_sha={commit}&per_page=20`).
    /// `commit` is a full commit id. The caller picks the run it wants.
    fn workflow_runs(
        &self,
        repo: &str,
        workflow: &str,
        commit: &str,
    ) -> impl Future<Output = Result<Vec<WorkflowRun>, SourceError>> + Send;
    /// The ref of a tag (`GET /repos/{o}/{r}/git/ref/tags/{tag}`); a 404 is
    /// `None`.
    fn tag_ref(
        &self,
        repo: &str,
        tag: &str,
    ) -> impl Future<Output = Result<Option<TagRef>, SourceError>> + Send;
    /// A bump file at one commit: [`ReleaseReads::file_at`] with a cap of
    /// [`crate::bump_edit::BUMP_FILE_MAX`] instead of [`FILE_MAX`].
    fn bump_file_at(
        &self,
        repo: &str,
        path: &str,
        commit: &str,
    ) -> impl Future<Output = Result<FileAt, SourceError>> + Send;
    /// The tree of a commit (`GET /repos/{o}/{r}/git/commits/{commit}`).
    fn commit_tree(
        &self,
        repo: &str,
        commit: &str,
    ) -> impl Future<Output = Result<CommitTree, SourceError>> + Send;
    /// A branch (`GET /repos/{o}/{r}/git/ref/heads/{branch}`); a 404 is
    /// `None`.
    fn branch_ref(
        &self,
        repo: &str,
        branch: &str,
    ) -> impl Future<Output = Result<Option<BranchRef>, SourceError>> + Send;
    /// A pull request (`GET /repos/{o}/{r}/pulls/{number}`).
    fn pull(
        &self,
        repo: &str,
        number: u64,
    ) -> impl Future<Output = Result<PullState, SourceError>> + Send;
}

/// The most bytes of a file the hub reads: 64 KiB, decoded.
pub const FILE_MAX: usize = 64 * 1024;

/// Whether `text` is a relative path in a repository that is safe to put in a
/// URL: 1 to 200 bytes, parts joined by `/`, each part made only of ASCII
/// letters, digits, `.`, `_` and `-`, no empty part, no part equal to `.` or
/// `..`, and no `..` anywhere.
pub fn is_repo_path(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && !text.contains("..")
        && text.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// What reading one file at one commit gave.
#[derive(Clone, PartialEq, Eq)]
pub enum FileAt {
    /// The decoded bytes, at most [`FILE_MAX`].
    Found(Vec<u8>),
    /// No such file (a 404, a directory, or something that is not a file).
    Missing,
    /// The file is over the cap it was read with ([`FILE_MAX`], or
    /// [`crate::bump_edit::BUMP_FILE_MAX`] for a bump file), or GitHub did not
    /// send its content.
    TooLarge,
}

// Not derived: it prints the case and the length only, never the bytes.
impl std::fmt::Debug for FileAt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Found(bytes) => write!(f, "Found({} bytes)", bytes.len()),
            Self::Missing => f.write_str("Missing"),
            Self::TooLarge => f.write_str("TooLarge"),
        }
    }
}

/// Parses `GET /repos/{o}/{r}/contents/{path}?ref={commit}`.
///
/// The body is read as a JSON value and decided by its kind: an array is a
/// directory (`Missing`), an object whose `type` is not `file` is `Missing`.
/// A `size` over [`FILE_MAX`] or an `encoding` of `none` is `TooLarge`, before
/// the content is looked at. Line feeds and carriage returns are removed from
/// `content` and nothing else, then it is decoded as base64 and its length must
/// equal `size`. Every error is fixed text and holds nothing from the body.
pub fn parse_file_contents(body: &[u8]) -> Result<FileAt, SourceError> {
    parse_file_contents_max(body, FILE_MAX)
}

/// [`parse_file_contents`] with a cap of `max` bytes.
pub fn parse_file_contents_max(body: &[u8], max: usize) -> Result<FileAt, SourceError> {
    let bad = || SourceError::Malformed("file contents".into());
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let object = match value {
        serde_json::Value::Array(_) => return Ok(FileAt::Missing),
        serde_json::Value::Object(object) => object,
        _ => return Err(bad()),
    };
    let kind = object
        .get("type")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(bad)?;
    if kind != "file" {
        return Ok(FileAt::Missing);
    }
    let size = object
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(bad)?;
    if size > max as u64 {
        return Ok(FileAt::TooLarge);
    }
    match object.get("encoding").and_then(serde_json::Value::as_str) {
        Some("base64") => {}
        Some("none") => return Ok(FileAt::TooLarge),
        _ => return Err(bad()),
    }
    let content = object
        .get("content")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(bad)?;
    let joined: String = content
        .chars()
        .filter(|c| !matches!(c, '\n' | '\r'))
        .collect();
    let bytes = crate::base64::decode_std(&joined).map_err(|_| bad())?;
    if bytes.len() as u64 != size {
        return Err(bad());
    }
    Ok(FileAt::Found(bytes))
}

/// Whether `text` is a full commit id: exactly 40 or 64 characters of `0-9a-f`.
/// A branch name, a short id and upper case are not.
pub fn is_full_commit_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// One tag and the commit it ends at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub sha: String,
}

/// How a commit stands to a base, as GitHub's compare says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareStatus {
    Ahead,
    Behind,
    Identical,
    Diverged,
    /// A value the hub does not know.
    Other,
}

/// The answer of a compare of `base...commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comparison {
    pub status: CompareStatus,
    pub ahead_by: u64,
    pub behind_by: u64,
}

impl Comparison {
    /// Whether the commit is on the base branch: `behind` or `identical`, and
    /// nothing ahead. Every other case, an unknown status included, is false.
    pub fn head_in_base(&self) -> bool {
        matches!(
            self.status,
            CompareStatus::Behind | CompareStatus::Identical
        ) && self.ahead_by == 0
    }
}

/// Who can see a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
    Internal,
    /// A value the hub does not know.
    Other,
}

/// One repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CiState {
    Passing,
    Failing,
    Pending,
    /// No check runs.
    None,
}

/// One open pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub draft: bool,
    pub author: String,
    pub updated_at: String,
}

/// One release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    pub name: Option<String>,
    pub published_at: Option<String>,
    pub prerelease: bool,
}

/// One deployment. `sha` is a commit id of 40 or 64 hex characters; it is not
/// checked, because the hub reads repositories of both git object formats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    pub id: u64,
    pub sha: String,
    pub git_ref: String,
    pub environment: String,
    pub created_at: String,
}

/// The state of a commit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusState {
    Success,
    Failure,
    Error,
    Pending,
    /// A value the hub does not know.
    Other,
}

/// One commit status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitStatus {
    pub context: String,
    pub state: StatusState,
    pub updated_at: String,
}

/// The latest status of each context of one ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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

/// The state of one deployment status. A value the hub does not know is
/// [`Other`](Self::Other), never an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentState {
    Success,
    Inactive,
    Failure,
    Error,
    Queued,
    Pending,
    InProgress,
    Waiting,
    Other,
}

/// The newest status of one deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentStatus {
    pub state: DeploymentState,
    /// `log_url`, or `target_url` when there is none. It usually holds the
    /// Actions run and job (`.../actions/runs/<run>/job/<job>`).
    pub log_url: Option<String>,
    pub created_at: String,
}

/// One Actions job, as far as a deploy needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    pub name: String,
    /// The version in a job named `Deploy v… to …`, found anywhere in the name.
    pub version: Option<String>,
    /// A step named for `ninja-actions/deploy` finished with `success`.
    pub deploy_step_ok: bool,
    /// The job has finished, so it will not change again.
    pub completed: bool,
}

/// One deployment with what `ngf-deploy` reads to decide what is live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentView {
    pub deployment: Deployment,
    pub status: Option<DeploymentStatus>,
    pub job: Option<Job>,
}

/// The version in a job name: `Deploy (v[^ ]+) to`, found anywhere in it.
pub fn job_version(name: &str) -> Option<String> {
    for (at, _) in name.match_indices("Deploy v") {
        let rest = &name[at + "Deploy ".len()..];
        let token = rest.split(' ').next().unwrap_or("");
        if token.len() > 1 && rest[token.len()..].starts_with(" to") {
            return Some(token.to_string());
        }
    }
    None
}

/// The job number in a URL that holds `/job/<digits>`. Digits only.
pub fn job_id(url: &str) -> Option<u64> {
    let at = url.rfind("/job/")? + "/job/".len();
    let rest = &url[at..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || !matches!(rest[digits..].chars().next(), None | Some('?' | '#' | '/')) {
        return None;
    }
    rest[..digits].parse().ok()
}

/// Whether one entry reached live, as `ngf-deploy` decides.
///
/// An entry that has a version in its job name and a newest status of
/// `success` or `inactive` reached live. `failure` and `error` count only when
/// the job's `ninja-actions/deploy` step succeeded. An entry with no version,
/// no status or any other state did not.
pub fn reached_live(v: &DeploymentView) -> bool {
    let (Some(status), Some(job)) = (&v.status, &v.job) else {
        return false;
    };
    if job.version.is_none() {
        return false;
    }
    match status.state {
        DeploymentState::Success | DeploymentState::Inactive => true,
        DeploymentState::Failure | DeploymentState::Error => job.deploy_step_ok,
        _ => false,
    }
}

/// Which entry of `views` (newest first) is live, as `ngf-deploy` decides: the
/// newest one for which [`reached_live`] holds. Any other entry is skipped.
pub fn live_entry(views: &[DeploymentView]) -> Option<usize> {
    views.iter().position(reached_live)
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
struct WireTag {
    name: String,
    commit: WireTagCommit,
}

#[derive(Deserialize)]
struct WireTagCommit {
    sha: String,
}

#[derive(Deserialize)]
struct WireCompare {
    status: String,
    ahead_by: u64,
    behind_by: u64,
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

#[derive(Deserialize)]
struct WireDeploymentStatus {
    state: String,
    #[serde(default)]
    log_url: Option<String>,
    #[serde(default)]
    target_url: Option<String>,
    #[serde(default)]
    created_at: String,
}

#[derive(Deserialize)]
struct WireJob {
    id: u64,
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    steps: Vec<WireStep>,
}

#[derive(Deserialize)]
struct WireStep {
    name: String,
    #[serde(default)]
    conclusion: Option<String>,
}

/// Parses one page of `GET /repos/{o}/{r}/deployments/{id}/statuses`.
pub fn parse_deployment_statuses(body: &[u8]) -> Result<Vec<DeploymentStatus>, SourceError> {
    let wire: Vec<WireDeploymentStatus> = from_body("deployment statuses", body)?;
    Ok(wire
        .into_iter()
        .map(|s| DeploymentStatus {
            state: match s.state.as_str() {
                "success" => DeploymentState::Success,
                "inactive" => DeploymentState::Inactive,
                "failure" => DeploymentState::Failure,
                "error" => DeploymentState::Error,
                "queued" => DeploymentState::Queued,
                "pending" => DeploymentState::Pending,
                "in_progress" => DeploymentState::InProgress,
                "waiting" => DeploymentState::Waiting,
                _ => DeploymentState::Other,
            },
            log_url: s.log_url.filter(|u| !u.is_empty()).or(s.target_url),
            created_at: s.created_at,
        })
        .collect())
}

/// Parses `GET /repos/{o}/{r}/actions/jobs/{id}`.
pub fn parse_job(body: &[u8]) -> Result<Job, SourceError> {
    let wire: WireJob = from_body("job", body)?;
    let deploy_step_ok = wire.steps.iter().any(|s| {
        s.name.contains("ninja-actions/deploy") && s.conclusion.as_deref() == Some("success")
    });
    Ok(Job {
        id: wire.id,
        version: job_version(&wire.name),
        name: wire.name,
        deploy_step_ok,
        completed: wire.status == "completed",
    })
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

/// Parses one page of `GET /repos/{o}/{r}/tags`.
pub fn parse_tags(body: &[u8]) -> Result<Vec<Tag>, SourceError> {
    let wire: Vec<WireTag> = from_body("tags", body)?;
    Ok(wire
        .into_iter()
        .map(|t| Tag {
            name: t.name,
            sha: t.commit.sha,
        })
        .collect())
}

/// Parses `GET /repos/{o}/{r}/compare/{base}...{head}`. `status`, `ahead_by`
/// and `behind_by` must be there.
pub fn parse_compare(body: &[u8]) -> Result<Comparison, SourceError> {
    let wire: WireCompare = from_body("comparison", body)?;
    let status = match wire.status.as_str() {
        "ahead" => CompareStatus::Ahead,
        "behind" => CompareStatus::Behind,
        "identical" => CompareStatus::Identical,
        "diverged" => CompareStatus::Diverged,
        _ => CompareStatus::Other,
    };
    Ok(Comparison {
        status,
        ahead_by: wire.ahead_by,
        behind_by: wire.behind_by,
    })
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

// ---- reads for the release page (P3-03) ----

/// The default branch and the commit at its head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchHead {
    pub branch: String,
    pub commit: String,
}

/// One commit of a compare: the id and the first line of its message, cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitLine {
    pub sha: String,
    pub title: String,
}

/// The first page of a compare's commits and the total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitsSince {
    pub total: u64,
    pub commits: Vec<CommitLine>,
}

/// The longest commit title kept, in characters.
pub const TITLE_MAX: usize = 200;
/// The most commits kept from one compare page.
pub const COMMITS_MAX: usize = 100;

/// A GitHub release, as far as the notes follower reads it.
#[derive(Clone, PartialEq, Eq)]
pub struct GhRelease {
    pub id: u64,
    pub tag_name: String,
    pub draft: bool,
    pub body: String,
    /// The names of the assets, at most [`ASSETS_MAX`], each cut with
    /// [`clean_text`].
    pub assets: Vec<String>,
    /// Whether there were more assets than [`ASSETS_MAX`].
    pub assets_cut: bool,
}

/// The most asset names kept from one release.
pub const ASSETS_MAX: usize = 20;
/// The most characters kept of one asset name.
pub const ASSET_NAME_MAX: usize = 100;
/// The most characters kept of one text field of a workflow run (the commit id
/// and the branch name). A commit id of 64 characters and a usual branch name
/// fit.
pub const RUN_TEXT_MAX: usize = 100;

/// One run of a workflow, as far as the release follower reads it. The link is
/// made from the id, never taken from GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRun {
    pub id: u64,
    pub status: String,
    pub conclusion: Option<String>,
    pub event: String,
    pub head_sha: String,
    pub head_branch: Option<String>,
}

/// Parses `GET /repos/{o}/{r}/actions/workflows/{workflow}/runs`. An entry
/// without an id is dropped.
pub fn parse_workflow_runs(body: &[u8]) -> Result<Vec<WorkflowRun>, SourceError> {
    let v: serde_json::Value = from_body("workflow runs", body)?;
    let list = v
        .get("workflow_runs")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| SourceError::Malformed("workflow runs: no list".into()))?;
    let text = |r: &serde_json::Value, k: &str| {
        r.get(k)
            .and_then(serde_json::Value::as_str)
            .map(|t| clean_text(t, RUN_TEXT_MAX).0)
    };
    Ok(list
        .iter()
        .filter_map(|r| {
            Some(WorkflowRun {
                id: r.get("id").and_then(serde_json::Value::as_u64)?,
                status: text(r, "status").unwrap_or_default(),
                conclusion: text(r, "conclusion"),
                event: text(r, "event").unwrap_or_default(),
                head_sha: text(r, "head_sha").unwrap_or_default(),
                head_branch: text(r, "head_branch"),
            })
        })
        .collect())
}

// Not derived: the body is text of the owner's and of GitHub's.
impl std::fmt::Debug for GhRelease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GhRelease({}, draft {})", self.id, self.draft)
    }
}

/// What a tag's ref points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRef {
    pub sha: String,
    /// `tag` for an annotated tag, `commit` for a light one.
    pub kind: String,
}

/// Cuts `text` to `max` characters on a character boundary and replaces each
/// control character with a space. The flag says whether it was cut.
pub fn clean_text(text: &str, max: usize) -> (String, bool) {
    let cut = text.chars().count() > max;
    let out = text
        .chars()
        .take(max)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    (out, cut)
}

fn text_field(v: &serde_json::Value, key: &str, what: &str) -> Result<String, SourceError> {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| SourceError::Malformed(format!("{what}: no {key}")))
}

/// Parses `GET /repos/{o}/{r}` for `default_branch`.
pub fn parse_default_branch(body: &[u8]) -> Result<String, SourceError> {
    let v: serde_json::Value = from_body("repository", body)?;
    text_field(&v, "default_branch", "repository")
}

/// Parses `GET /repos/{o}/{r}/branches/{branch}` for `commit.sha`, which must
/// be a full commit id.
pub fn parse_branch_commit(body: &[u8]) -> Result<String, SourceError> {
    let v: serde_json::Value = from_body("branch", body)?;
    let sha = v
        .get("commit")
        .map(|c| text_field(c, "sha", "branch"))
        .transpose()?
        .ok_or_else(|| SourceError::Malformed("branch: no commit".into()))?;
    if is_full_commit_id(&sha) {
        Ok(sha)
    } else {
        Err(SourceError::Malformed(
            "branch: not a full commit id".into(),
        ))
    }
}

/// Parses one page of a compare for its commits and `total_commits`.
pub fn parse_commits_since(body: &[u8]) -> Result<CommitsSince, SourceError> {
    let v: serde_json::Value = from_body("comparison", body)?;
    let total = v
        .get("total_commits")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| SourceError::Malformed("comparison: no total_commits".into()))?;
    let list = v
        .get("commits")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| SourceError::Malformed("comparison: no commits".into()))?;
    let mut commits = Vec::new();
    for c in list.iter().take(COMMITS_MAX) {
        let sha = text_field(c, "sha", "comparison")?;
        if !is_full_commit_id(&sha) {
            return Err(SourceError::Malformed("comparison: bad commit id".into()));
        }
        let message = c
            .get("commit")
            .map(|m| text_field(m, "message", "comparison"))
            .transpose()?
            .unwrap_or_default();
        let first = message.lines().next().unwrap_or("");
        commits.push(CommitLine {
            sha,
            title: clean_text(first, TITLE_MAX).0,
        });
    }
    Ok(CommitsSince { total, commits })
}

/// Parses `GET /repos/{o}/{r}/releases/tags/{tag}`.
pub fn parse_gh_release(body: &[u8]) -> Result<GhRelease, SourceError> {
    let v: serde_json::Value = from_body("release", body)?;
    let names: Vec<&str> = v
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("name").and_then(serde_json::Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    Ok(GhRelease {
        assets: names
            .iter()
            .take(ASSETS_MAX)
            .map(|n| clean_text(n, ASSET_NAME_MAX).0)
            .collect(),
        assets_cut: names.len() > ASSETS_MAX,
        id: v
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| SourceError::Malformed("release: no id".into()))?,
        tag_name: text_field(&v, "tag_name", "release")?,
        draft: v
            .get("draft")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| SourceError::Malformed("release: no draft".into()))?,
        body: match v.get("body") {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(b) => b
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| SourceError::Malformed("release: bad body".into()))?,
        },
    })
}

/// Parses `GET /repos/{o}/{r}/git/ref/tags/{tag}`.
pub fn parse_tag_ref(body: &[u8]) -> Result<TagRef, SourceError> {
    let v: serde_json::Value = from_body("ref", body)?;
    let object = v
        .get("object")
        .ok_or_else(|| SourceError::Malformed("ref: no object".into()))?;
    Ok(TagRef {
        sha: text_field(object, "sha", "ref")?,
        kind: text_field(object, "type", "ref")?,
    })
}

// ---- the reads of a bump (P3-05) ----

/// The tree of a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitTree {
    pub tree: String,
}

/// A branch and the commit it points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRef {
    pub sha: String,
}

/// A pull request as the follower and the checks need it. No text of it is
/// kept but ids and names that were compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullState {
    pub open: bool,
    pub merged: bool,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
}

/// Parses `GET /repos/{o}/{r}/git/commits/{commit}`: `sha` must be `commit`
/// and `tree.sha` a full id of the same length.
pub fn parse_commit_tree(body: &[u8], commit: &str) -> Result<CommitTree, SourceError> {
    let bad = || SourceError::Malformed("commit".into());
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let sha = v.get("sha").and_then(serde_json::Value::as_str);
    let tree = v
        .get("tree")
        .and_then(|t| t.get("sha"))
        .and_then(serde_json::Value::as_str);
    match (sha, tree) {
        (Some(s), Some(t)) if s == commit && is_full_commit_id(t) && t.len() == commit.len() => {
            Ok(CommitTree {
                tree: t.to_string(),
            })
        }
        _ => Err(bad()),
    }
}

/// Parses `GET /repos/{o}/{r}/git/ref/heads/{branch}`: `ref` must be exactly
/// `refs/heads/{branch}`, `object.type` `commit` and `object.sha` a full id.
pub fn parse_branch_ref(body: &[u8], branch: &str) -> Result<BranchRef, SourceError> {
    let bad = || SourceError::Malformed("branch ref".into());
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let named = v.get("ref").and_then(serde_json::Value::as_str);
    let object = v.get("object");
    let kind = object
        .and_then(|o| o.get("type"))
        .and_then(serde_json::Value::as_str);
    let sha = object
        .and_then(|o| o.get("sha"))
        .and_then(serde_json::Value::as_str);
    match (named, kind, sha) {
        (Some(n), Some("commit"), Some(s))
            if n.strip_prefix("refs/heads/") == Some(branch) && is_full_commit_id(s) =>
        {
            Ok(BranchRef { sha: s.to_string() })
        }
        _ => Err(bad()),
    }
}

/// Parses `GET /repos/{o}/{r}/pulls/{number}`: `state` is `open` or `closed`,
/// `merged` a boolean and `head.sha` a full id.
pub fn parse_pull(body: &[u8]) -> Result<PullState, SourceError> {
    let bad = || SourceError::Malformed("pull request".into());
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let text =
        |x: Option<&serde_json::Value>| x.and_then(serde_json::Value::as_str).map(str::to_string);
    let open = match v.get("state").and_then(serde_json::Value::as_str) {
        Some("open") => true,
        Some("closed") => false,
        _ => return Err(bad()),
    };
    let merged = v
        .get("merged")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(bad)?;
    let head = v.get("head");
    let head_sha = text(head.and_then(|h| h.get("sha"))).ok_or_else(bad)?;
    let head_ref = text(head.and_then(|h| h.get("ref"))).ok_or_else(bad)?;
    let base_ref = text(v.get("base").and_then(|b| b.get("ref"))).ok_or_else(bad)?;
    if !is_full_commit_id(&head_sha) {
        return Err(bad());
    }
    Ok(PullState {
        open,
        merged,
        head_sha,
        head_ref,
        base_ref,
    })
}
