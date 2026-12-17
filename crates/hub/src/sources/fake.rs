//! Fakes for the traits in [`super`], answering from files under `fixtures/`.
//!
//! Each fake reads the file whose path mirrors the REST route and passes its
//! bytes to the same parse function a real client will use. A missing file
//! answers like a 404 (`Refused`), except for the latest release (no release),
//! a deployment's statuses (no status), a host's alerts (no events) and a file
//! read at a commit (`Missing`). That file's layout is
//! `repos/{repo}/contents/{commit}/{path}.json`: the commit is a directory
//! because the real route carries it in `?ref=`. Any fake can be told to fail with
//! `set_failure`; the failure stays until it is cleared. Only this file names a
//! fake or the fixtures directory.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use contract::{Manifest, Metrics, Status};

use super::SourceError;
use super::cloudflare::{Cloudflare, GraphqlAnswer, GraphqlRequest, parse_graphql_answer};
use super::github::{
    BranchHead, BranchRef, CommitTree, CommitsSince, GhRelease, PullState, TagRef, WorkflowRun,
    parse_branch_commit, parse_branch_ref, parse_commit_tree, parse_commits_since,
    parse_default_branch, parse_file_contents_max, parse_gh_release, parse_pull, parse_tag_ref,
    parse_workflow_runs,
};
use super::github::{
    CheckRun, CiState, Comparison, Deployment, DeploymentStatus, FileAt, GitHub, Job, PullRequest,
    RefStatuses, Release, ReleaseReads, Repo, Tag, ci_state, is_full_commit_id, is_repo_path,
    parse_check_runs, parse_compare, parse_deployment_statuses, parse_deployments,
    parse_file_contents, parse_job, parse_pulls, parse_ref_statuses, parse_release,
    parse_repositories, parse_tags,
};
use super::github_rest::{check_ref, check_repo};
use super::ingest::{
    AlertEvent, Host, Ingest, StatsAnswer, parse_host_alerts, parse_host_stats, parse_hosts,
};
use super::service::{
    ContractService, ContractTarget, parse_manifest, parse_metrics, parse_status,
};

/// How a fake fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    RateLimited(Option<Duration>),
    /// The answer is a broken body, so the parse function's error path runs.
    Malformed,
}

/// The `fixtures/` directory of the repository.
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// What every fake shares: a directory and a failure that can be set.
struct Source {
    dir: PathBuf,
    failure: Mutex<Option<Failure>>,
}

impl Source {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            failure: Mutex::new(None),
        }
    }

    fn set_failure(&self, failure: Option<Failure>) {
        *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = failure;
    }

    /// The body of a fixture, `None` when the file is missing.
    fn body(&self, rel: &str) -> Result<Option<Vec<u8>>, SourceError> {
        let failure = *self.failure.lock().unwrap_or_else(|e| e.into_inner());
        match failure {
            Some(Failure::Unavailable) => {
                return Err(SourceError::Unavailable("fake told to fail".into()));
            }
            Some(Failure::RateLimited(retry_after)) => {
                return Err(SourceError::RateLimited { retry_after });
            }
            Some(Failure::Malformed) => return Ok(Some(b"{ \"broken\": ".to_vec())),
            None => {}
        }
        let relative = Path::new(rel);
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(SourceError::Refused(format!("bad path: {rel}")));
        }
        match fs::read(self.dir.join(relative)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(SourceError::Unavailable(format!("{rel}: {:?}", e.kind()))),
        }
    }

    /// Whether a directory exists under the fixture directory.
    fn dir_exists(&self, rel: &str) -> Result<bool, SourceError> {
        let relative = Path::new(rel);
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(SourceError::Refused(format!("bad path: {rel}")));
        }
        Ok(self.dir.join(relative).is_dir())
    }

    /// Like [`body`](Self::body), but a missing file is a 404.
    fn required(&self, rel: &str) -> Result<Vec<u8>, SourceError> {
        self.body(rel)?
            .ok_or_else(|| SourceError::Refused(format!("not found: {rel}")))
    }
}

/// A fake of [`GitHub`], reading `fixtures/github`.
pub struct FakeGitHub {
    source: Source,
}

impl FakeGitHub {
    /// A fake that reads the repository's `fixtures/github` directory.
    pub fn from_fixtures() -> Self {
        Self::with_dir(fixtures_dir().join("github"))
    }

    /// A fake that reads another directory.
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            source: Source::new(dir.into()),
        }
    }

    /// Makes every call fail like this, or stops that with `None`.
    pub fn set_failure(&self, failure: Option<Failure>) {
        self.source.set_failure(failure);
    }
}

impl GitHub for FakeGitHub {
    async fn repos(&self) -> Result<Vec<Repo>, SourceError> {
        parse_repositories(&self.source.required("installation/repositories.json")?)
    }

    async fn ci_state(&self, repo: &str, git_ref: &str) -> Result<CiState, SourceError> {
        let rel = format!("repos/{repo}/commits/{git_ref}/check-runs.json");
        Ok(ci_state(&parse_check_runs(&self.source.required(&rel)?)?))
    }

    async fn open_pulls(&self, repo: &str) -> Result<Vec<PullRequest>, SourceError> {
        parse_pulls(&self.source.required(&format!("repos/{repo}/pulls.json"))?)
    }

    async fn latest_release(&self, repo: &str) -> Result<Option<Release>, SourceError> {
        match self
            .source
            .body(&format!("repos/{repo}/releases/latest.json"))?
        {
            Some(body) => parse_release(&body).map(Some),
            None => Ok(None),
        }
    }

    async fn deployments(
        &self,
        repo: &str,
        environment: &str,
    ) -> Result<Vec<Deployment>, SourceError> {
        let rel = format!("repos/{repo}/deployments/{environment}.json");
        parse_deployments(&self.source.required(&rel)?)
    }

    async fn ref_statuses(&self, repo: &str, git_ref: &str) -> Result<RefStatuses, SourceError> {
        let rel = format!("repos/{repo}/commits/{git_ref}/status.json");
        parse_ref_statuses(&self.source.required(&rel)?)
    }

    async fn deployment_status(
        &self,
        repo: &str,
        deployment_id: u64,
    ) -> Result<Option<DeploymentStatus>, SourceError> {
        let rel = format!("repos/{repo}/deployments/{deployment_id}/statuses.json");
        match self.source.body(&rel)? {
            Some(body) => Ok(parse_deployment_statuses(&body)?.into_iter().next()),
            None => Ok(None),
        }
    }

    async fn job(&self, repo: &str, job_id: u64) -> Result<Job, SourceError> {
        let rel = format!("repos/{repo}/actions/jobs/{job_id}.json");
        parse_job(&self.source.required(&rel)?)
    }
}

impl ReleaseReads for FakeGitHub {
    async fn tags(&self, repo: &str) -> Result<Vec<Tag>, SourceError> {
        parse_tags(&self.source.required(&format!("repos/{repo}/tags.json"))?)
    }

    async fn compare(
        &self,
        repo: &str,
        base: &str,
        commit: &str,
    ) -> Result<Comparison, SourceError> {
        check_repo(repo)?;
        check_ref(base)?;
        if base.contains("..") || !is_full_commit_id(commit) {
            return Err(SourceError::Refused("bad name".into()));
        }
        let rel = format!("repos/{repo}/compare/{base}...{commit}.json");
        parse_compare(&self.source.required(&rel)?)
    }

    async fn check_runs(&self, repo: &str, commit: &str) -> Result<Vec<CheckRun>, SourceError> {
        if !is_full_commit_id(commit) {
            return Err(SourceError::Refused("bad name".into()));
        }
        let rel = format!("repos/{repo}/commits/{commit}/check-runs.json");
        parse_check_runs(&self.source.required(&rel)?)
    }

    async fn file_at(&self, repo: &str, path: &str, commit: &str) -> Result<FileAt, SourceError> {
        check_repo(repo)?;
        if !is_repo_path(path) || !is_full_commit_id(commit) {
            return Err(SourceError::Refused("bad name".into()));
        }
        let rel = format!("repos/{repo}/contents/{commit}/{path}.json");
        match self.source.body(&rel)? {
            Some(body) => parse_file_contents(&body),
            None => Ok(FileAt::Missing),
        }
    }

    async fn default_head(&self, repo: &str) -> Result<BranchHead, SourceError> {
        check_repo(repo)?;
        let branch =
            parse_default_branch(&self.source.required(&format!("repos/{repo}/repo.json"))?)?;
        check_ref(&branch)?;
        let rel = format!("repos/{repo}/branches/{branch}.json");
        let commit = parse_branch_commit(&self.source.required(&rel)?)?;
        Ok(BranchHead { branch, commit })
    }

    async fn commits_since(
        &self,
        repo: &str,
        base_tag: &str,
        commit: &str,
    ) -> Result<CommitsSince, SourceError> {
        check_repo(repo)?;
        check_ref(base_tag)?;
        if base_tag.contains("..") || !is_full_commit_id(commit) {
            return Err(SourceError::Refused("bad name".into()));
        }
        let rel = format!("repos/{repo}/commits-since/{base_tag}...{commit}.json");
        parse_commits_since(&self.source.required(&rel)?)
    }

    async fn release_by_tag(
        &self,
        repo: &str,
        tag: &str,
    ) -> Result<Option<GhRelease>, SourceError> {
        check_repo(repo)?;
        check_ref(tag)?;
        match self
            .source
            .body(&format!("repos/{repo}/releases/tags/{tag}.json"))?
        {
            Some(body) => parse_gh_release(&body).map(Some),
            None => Ok(None),
        }
    }

    async fn workflow_runs(
        &self,
        repo: &str,
        workflow: &str,
        commit: &str,
    ) -> Result<Vec<WorkflowRun>, SourceError> {
        super::github_rest::workflow_runs_path(repo, workflow, commit)?;
        let rel = format!("repos/{repo}/actions/workflows/{workflow}/runs/{commit}.json");
        match self.source.body(&rel)? {
            Some(body) => parse_workflow_runs(&body),
            None => Ok(Vec::new()),
        }
    }

    async fn tag_ref(&self, repo: &str, tag: &str) -> Result<Option<TagRef>, SourceError> {
        check_repo(repo)?;
        check_ref(tag)?;
        match self
            .source
            .body(&format!("repos/{repo}/git/ref/tags/{tag}.json"))?
        {
            Some(body) => parse_tag_ref(&body).map(Some),
            None => Ok(None),
        }
    }

    async fn bump_file_at(
        &self,
        repo: &str,
        path: &str,
        commit: &str,
    ) -> Result<FileAt, SourceError> {
        check_repo(repo)?;
        if !is_repo_path(path) || !is_full_commit_id(commit) {
            return Err(SourceError::Refused("bad name".into()));
        }
        let rel = format!("repos/{repo}/contents/{commit}/{path}.json");
        match self.source.body(&rel)? {
            Some(body) => parse_file_contents_max(&body, crate::bump_edit::BUMP_FILE_MAX),
            None => Ok(FileAt::Missing),
        }
    }

    async fn commit_tree(&self, repo: &str, commit: &str) -> Result<CommitTree, SourceError> {
        check_repo(repo)?;
        if !is_full_commit_id(commit) {
            return Err(SourceError::Refused("bad name".into()));
        }
        let rel = format!("repos/{repo}/git/commits/{commit}.json");
        parse_commit_tree(&self.source.required(&rel)?, commit)
    }

    async fn branch_ref(&self, repo: &str, branch: &str) -> Result<Option<BranchRef>, SourceError> {
        check_repo(repo)?;
        check_ref(branch)?;
        match self
            .source
            .body(&format!("repos/{repo}/git/ref/heads/{branch}.json"))?
        {
            Some(body) => parse_branch_ref(&body, branch).map(Some),
            None => Ok(None),
        }
    }

    async fn pull(&self, repo: &str, number: u64) -> Result<PullState, SourceError> {
        check_repo(repo)?;
        parse_pull(
            &self
                .source
                .required(&format!("repos/{repo}/pulls/{number}.json"))?,
        )
    }
}

/// A fake of [`ContractService`]. Any target gets the files in
/// `fixtures/contract`, and the target is ignored. It counts the calls of each
/// route.
pub struct FakeContractService {
    source: Source,
    manifests: AtomicUsize,
    statuses: AtomicUsize,
    metrics: AtomicUsize,
}

impl FakeContractService {
    /// A fake that reads the repository's `fixtures/contract` directory.
    pub fn from_fixtures() -> Self {
        Self::with_dir(fixtures_dir().join("contract"))
    }

    /// A fake that reads another directory.
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            source: Source::new(dir.into()),
            manifests: AtomicUsize::new(0),
            statuses: AtomicUsize::new(0),
            metrics: AtomicUsize::new(0),
        }
    }

    /// Makes every call fail like this, or stops that with `None`.
    pub fn set_failure(&self, failure: Option<Failure>) {
        self.source.set_failure(failure);
    }

    /// The calls made so far: manifest, status and metrics.
    pub fn calls(&self) -> (usize, usize, usize) {
        (
            self.manifests.load(Ordering::SeqCst),
            self.statuses.load(Ordering::SeqCst),
            self.metrics.load(Ordering::SeqCst),
        )
    }
}

impl ContractService for FakeContractService {
    async fn manifest(&self, _target: &ContractTarget) -> Result<Manifest, SourceError> {
        self.manifests.fetch_add(1, Ordering::SeqCst);
        parse_manifest(&self.source.required("manifest.json")?)
    }

    async fn status(&self, _target: &ContractTarget) -> Result<Status, SourceError> {
        self.statuses.fetch_add(1, Ordering::SeqCst);
        parse_status(&self.source.required("status.json")?)
    }

    async fn metrics(&self, _target: &ContractTarget) -> Result<Metrics, SourceError> {
        self.metrics.fetch_add(1, Ordering::SeqCst);
        parse_metrics(&self.source.required("metrics.json")?)
    }
}

/// A fake of [`Ingest`], reading `fixtures/ingest`.
pub struct FakeIngest {
    source: Source,
}

impl FakeIngest {
    /// A fake that reads the repository's `fixtures/ingest` directory.
    pub fn from_fixtures() -> Self {
        Self::with_dir(fixtures_dir().join("ingest"))
    }

    /// A fake that reads another directory.
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            source: Source::new(dir.into()),
        }
    }

    /// Makes every call fail like this, or stops that with `None`.
    pub fn set_failure(&self, failure: Option<Failure>) {
        self.source.set_failure(failure);
    }
}

impl Ingest for FakeIngest {
    async fn hosts(&self) -> Result<Vec<Host>, SourceError> {
        parse_hosts(&self.source.required("hosts.json")?)
    }

    /// No `hosts/{host}/` directory is an unknown host. A directory with no
    /// `stats.json` is a configured host with no sample yet.
    async fn host_stats(&self, host: &str) -> Result<StatsAnswer, SourceError> {
        match self.source.body(&format!("hosts/{host}/stats.json"))? {
            Some(body) => Ok(StatsAnswer::Sample(parse_host_stats(&body)?)),
            None if self.source.dir_exists(&format!("hosts/{host}"))? => {
                Ok(StatsAnswer::NoSamplesYet)
            }
            None => Ok(StatsAnswer::UnknownHost),
        }
    }

    async fn host_alerts(&self, host: &str) -> Result<Vec<AlertEvent>, SourceError> {
        match self.source.body(&format!("hosts/{host}/alerts.json"))? {
            Some(body) => parse_host_alerts(&body),
            None => Ok(Vec::new()),
        }
    }
}

/// A fake of [`Cloudflare`], reading `fixtures/cloudflare/analytics.json` and
/// recording each request.
pub struct FakeCloudflare {
    source: Source,
    requests: Mutex<Vec<GraphqlRequest>>,
}

impl FakeCloudflare {
    /// A fake that reads the repository's `fixtures/cloudflare` directory.
    pub fn from_fixtures() -> Self {
        Self::with_dir(fixtures_dir().join("cloudflare"))
    }

    /// A fake that reads another directory.
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            source: Source::new(dir.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Makes every call fail like this, or stops that with `None`.
    pub fn set_failure(&self, failure: Option<Failure>) {
        self.source.set_failure(failure);
    }

    /// The requests received so far, oldest first.
    pub fn requests(&self) -> Vec<GraphqlRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Cloudflare for FakeCloudflare {
    async fn analytics(&self, request: &GraphqlRequest) -> Result<GraphqlAnswer, SourceError> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(request.clone());
        parse_graphql_answer(&self.source.required("analytics.json")?)
    }
}
