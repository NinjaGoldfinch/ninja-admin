//! The logic of the real GitHub client, over a [`Transport`].
//!
//! `RestGitHub` builds paths, pages through results, maps HTTP answers to
//! [`SourceError`] and reuses the parse functions of [`super::github`]. It holds
//! no token and no base URL: the transport knows the host, adds the
//! `Authorization`, `Accept: application/vnd.github+json`,
//! `X-GitHub-Api-Version` and `User-Agent` headers and follows no redirect. A
//! transport takes a path and query that begin with `/`, never a full URL.
//!
//! The concrete HTTPS transport and the GitHub App sign-in are in
//! [`super::https`] and [`super::github_app`]. A transport that cannot reach
//! GitHub answers `Unavailable` with fixed text.
//!
//! No error from this module holds a token, a header value, a link, a path or
//! text from an answer body. The text is the parse label and the status code.

use std::fmt;
use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use super::SourceError;
use super::github::{
    BranchHead, CommitsSince, GhRelease, TagRef, parse_branch_commit, parse_commits_since,
    parse_default_branch, parse_gh_release, parse_tag_ref,
};
use super::github::{
    CheckRun, CiState, Comparison, Deployment, DeploymentStatus, FileAt, GitHub, Job, PullRequest,
    RefStatuses, Release, ReleaseReads, Repo, Tag, ci_state, is_full_commit_id, is_repo_path,
    parse_check_runs, parse_compare, parse_deployment_statuses, parse_deployments,
    parse_file_contents, parse_job, parse_pulls, parse_ref_statuses, parse_release,
    parse_repositories, parse_tags, rate_limit,
};
use crate::signing::SignedTag;

/// The most pages one list may take. Reaching it is an error, not a short list.
pub const MAX_PAGES: usize = 20;

/// The only prefix of a `next` link that is followed.
const API_PREFIX: &str = "https://api.github.com/";

/// How many deployments of one environment are read, as `ngf-deploy` does.
const DEPLOYMENT_HISTORY: u32 = 15;

/// One answer from the transport. The headers are the ones the client reads.
pub struct HttpAnswer {
    pub status: u16,
    /// The `Link` header.
    pub link: Option<String>,
    /// `Retry-After`.
    pub retry_after: Option<String>,
    /// `X-RateLimit-Remaining`.
    pub ratelimit_remaining: Option<String>,
    /// `X-RateLimit-Reset`, epoch seconds.
    pub ratelimit_reset: Option<String>,
    pub body: Vec<u8>,
}

// Not derived: it prints the status and the length only, never a header or the
// body.
impl fmt::Debug for HttpAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HttpAnswer({}, {} bytes)", self.status, self.body.len())
    }
}

/// One GET of a path and query that begin with `/`.
///
/// A failure to connect, to verify TLS or to read the answer is `Unavailable`
/// with fixed text.
pub trait Transport {
    fn get(&self, path: &str) -> impl Future<Output = Result<HttpAnswer, SourceError>> + Send;
}

/// A shared transport: the same token cache and ETag store behind several
/// clients.
impl<T: Transport + Send + Sync> Transport for std::sync::Arc<T> {
    fn get(&self, path: &str) -> impl Future<Output = Result<HttpAnswer, SourceError>> + Send {
        (**self).get(path)
    }
}

/// The GitHub REST client.
pub struct RestGitHub<T: Transport> {
    transport: T,
    clock: fn() -> u64,
}

fn system_clock() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn bad_name() -> SourceError {
    SourceError::Refused("bad name".into())
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

fn plain_segment(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && s.chars().all(name_char)
}

/// `owner/name`, with exactly one `/`.
pub(crate) fn check_repo(repo: &str) -> Result<(), SourceError> {
    let mut parts = repo.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(n), None) if plain_segment(o) && plain_segment(n) => Ok(()),
        _ => Err(bad_name()),
    }
}

/// Segments of letters, digits, `.`, `_` and `-` joined by `/`; no empty, `.`
/// or `..` segment.
pub(crate) fn check_ref(git_ref: &str) -> Result<(), SourceError> {
    if git_ref.split('/').all(plain_segment) {
        Ok(())
    } else {
        Err(bad_name())
    }
}

/// Letters, digits, `.`, `_` and `-`.
pub(crate) fn check_env(env: &str) -> Result<(), SourceError> {
    if !env.is_empty() && env.chars().all(name_char) {
        Ok(())
    } else {
        Err(bad_name())
    }
}

/// The path and query of a `rel="next"` link, `None` when there is none.
fn next_path(link: &str) -> Result<Option<String>, SourceError> {
    let malformed = || SourceError::Malformed("bad next link".into());
    for part in link.split(',') {
        let part = part.trim();
        if !part.contains("rel=\"next\"") {
            continue;
        }
        let (url, _) = part.split_once('>').ok_or_else(malformed)?;
        let url = url.strip_prefix('<').ok_or_else(malformed)?;
        let path = url.strip_prefix(API_PREFIX).ok_or_else(malformed)?;
        // `https://api.github.com//other.example/x` is not a path on this host.
        if path.starts_with('/') || path.chars().any(|c| !c.is_ascii_graphic()) {
            return Err(malformed());
        }
        return Ok(Some(format!("/{path}")));
    }
    Ok(None)
}

impl<T: Transport> RestGitHub<T> {
    /// A client over `transport`, using the system clock for rate-limit resets.
    pub fn new(transport: T) -> Self {
        Self::with_clock(transport, system_clock)
    }

    /// A client with its own clock, in seconds since the epoch.
    pub fn with_clock(transport: T, clock: fn() -> u64) -> Self {
        Self { transport, clock }
    }

    /// One GET. `None` is a 404 when `missing_ok`. Any other status that is not
    /// 2xx is an error that names the status and `what`, nothing else.
    async fn fetch(
        &self,
        path: &str,
        what: &str,
        missing_ok: bool,
    ) -> Result<Option<HttpAnswer>, SourceError> {
        let answer = self.transport.get(path).await?;
        let code = answer.status;
        if (200..300).contains(&code) {
            return Ok(Some(answer));
        }
        if code == 404 && missing_ok {
            return Ok(None);
        }
        if let Some(limited) = rate_limit(
            code,
            answer.retry_after.as_deref(),
            answer.ratelimit_remaining.as_deref(),
            answer.ratelimit_reset.as_deref(),
            (self.clock)(),
        ) {
            return Err(limited);
        }
        let why = format!("HTTP {code} for {what}");
        if (500..600).contains(&code) || !(100..500).contains(&code) {
            Err(SourceError::Unavailable(why))
        } else {
            Err(SourceError::Refused(why))
        }
    }

    async fn get(&self, path: &str, what: &str) -> Result<HttpAnswer, SourceError> {
        // `missing_ok` is false, so `None` cannot happen.
        self.fetch(path, what, false)
            .await?
            .ok_or_else(|| SourceError::Unavailable(format!("HTTP 404 for {what}")))
    }

    /// Every page of a list, parsed one by one. Reaching [`MAX_PAGES`] with a
    /// `next` link still open, or a link back to a page already read, is
    /// `Malformed`.
    async fn pages<R>(
        &self,
        first: String,
        what: &str,
        parse: impl Fn(&[u8]) -> Result<Vec<R>, SourceError>,
    ) -> Result<Vec<R>, SourceError> {
        let mut out = Vec::new();
        let mut seen = vec![first.clone()];
        let mut path = first;
        for _ in 0..MAX_PAGES {
            let answer = self.get(&path, what).await?;
            out.extend(parse(&answer.body)?);
            let Some(next) = answer.link.as_deref().map(next_path).transpose()?.flatten() else {
                return Ok(out);
            };
            if seen.contains(&next) {
                return Err(SourceError::Malformed("next link loops".into()));
            }
            seen.push(next.clone());
            path = next;
        }
        Err(SourceError::Malformed("too many pages".into()))
    }
}

impl<T: Transport + Sync> GitHub for RestGitHub<T> {
    async fn repos(&self) -> Result<Vec<Repo>, SourceError> {
        self.pages(
            "/installation/repositories?per_page=100".into(),
            "repositories",
            parse_repositories,
        )
        .await
    }

    async fn ci_state(&self, repo: &str, git_ref: &str) -> Result<CiState, SourceError> {
        check_repo(repo)?;
        check_ref(git_ref)?;
        let path = format!("/repos/{repo}/commits/{git_ref}/check-runs?per_page=100");
        let runs: Vec<CheckRun> = self.pages(path, "check runs", parse_check_runs).await?;
        Ok(ci_state(&runs))
    }

    async fn open_pulls(&self, repo: &str) -> Result<Vec<PullRequest>, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/pulls?state=open&per_page=100");
        self.pages(path, "pull requests", parse_pulls).await
    }

    async fn latest_release(&self, repo: &str) -> Result<Option<Release>, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/releases/latest");
        match self.fetch(&path, "release", true).await? {
            Some(answer) => parse_release(&answer.body).map(Some),
            None => Ok(None),
        }
    }

    async fn deployments(
        &self,
        repo: &str,
        environment: &str,
    ) -> Result<Vec<Deployment>, SourceError> {
        check_repo(repo)?;
        check_env(environment)?;
        let path = format!(
            "/repos/{repo}/deployments?environment={environment}&per_page={DEPLOYMENT_HISTORY}"
        );
        parse_deployments(&self.get(&path, "deployments").await?.body)
    }

    async fn ref_statuses(&self, repo: &str, git_ref: &str) -> Result<RefStatuses, SourceError> {
        check_repo(repo)?;
        check_ref(git_ref)?;
        let mut path = format!("/repos/{repo}/commits/{git_ref}/status?per_page=100");
        let mut seen = vec![path.clone()];
        let mut joined: Option<RefStatuses> = None;
        for _ in 0..MAX_PAGES {
            let answer = self.get(&path, "commit statuses").await?;
            let page = parse_ref_statuses(&answer.body)?;
            match &mut joined {
                // The sha comes from the first page.
                Some(all) => all.statuses.extend(page.statuses),
                None => joined = Some(page),
            }
            let Some(next) = answer.link.as_deref().map(next_path).transpose()?.flatten() else {
                return joined.ok_or_else(|| SourceError::Malformed("no page".into()));
            };
            if seen.contains(&next) {
                return Err(SourceError::Malformed("next link loops".into()));
            }
            seen.push(next.clone());
            path = next;
        }
        Err(SourceError::Malformed("too many pages".into()))
    }

    async fn deployment_status(
        &self,
        repo: &str,
        deployment_id: u64,
    ) -> Result<Option<DeploymentStatus>, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/deployments/{deployment_id}/statuses?per_page=1");
        let answer = self.get(&path, "deployment statuses").await?;
        Ok(parse_deployment_statuses(&answer.body)?.into_iter().next())
    }

    async fn job(&self, repo: &str, job_id: u64) -> Result<Job, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/actions/jobs/{job_id}");
        parse_job(&self.get(&path, "job").await?.body)
    }
}

impl<T: Transport + Sync> ReleaseReads for RestGitHub<T> {
    async fn tags(&self, repo: &str) -> Result<Vec<Tag>, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/tags?per_page=100");
        self.pages(path, "tags", parse_tags).await
    }

    async fn compare(
        &self,
        repo: &str,
        base: &str,
        commit: &str,
    ) -> Result<Comparison, SourceError> {
        check_repo(repo)?;
        check_ref(base)?;
        // `..` inside a name would change what the range means.
        if base.contains("..") || !is_full_commit_id(commit) {
            return Err(bad_name());
        }
        let path = format!("/repos/{repo}/compare/{base}...{commit}?per_page=1");
        parse_compare(&self.get(&path, "comparison").await?.body)
    }

    async fn check_runs(&self, repo: &str, commit: &str) -> Result<Vec<CheckRun>, SourceError> {
        check_repo(repo)?;
        if !is_full_commit_id(commit) {
            return Err(bad_name());
        }
        let path = format!("/repos/{repo}/commits/{commit}/check-runs?per_page=100");
        self.pages(path, "check runs", parse_check_runs).await
    }

    async fn file_at(&self, repo: &str, path: &str, commit: &str) -> Result<FileAt, SourceError> {
        check_repo(repo)?;
        if !is_repo_path(path) || !is_full_commit_id(commit) {
            return Err(bad_name());
        }
        let url = format!("/repos/{repo}/contents/{path}?ref={commit}");
        match self.fetch(&url, "file", true).await? {
            Some(answer) => parse_file_contents(&answer.body),
            None => Ok(FileAt::Missing),
        }
    }
    async fn default_head(&self, repo: &str) -> Result<BranchHead, SourceError> {
        self.default_head_impl(repo).await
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
            return Err(bad_name());
        }
        let path = format!("/repos/{repo}/compare/{base_tag}...{commit}?per_page=100");
        parse_commits_since(&self.get(&path, "comparison").await?.body)
    }

    async fn release_by_tag(
        &self,
        repo: &str,
        tag: &str,
    ) -> Result<Option<GhRelease>, SourceError> {
        check_repo(repo)?;
        check_ref(tag)?;
        let path = format!("/repos/{repo}/releases/tags/{tag}");
        match self.fetch(&path, "release", true).await? {
            Some(a) => parse_gh_release(&a.body).map(Some),
            None => Ok(None),
        }
    }

    async fn tag_ref(&self, repo: &str, tag: &str) -> Result<Option<TagRef>, SourceError> {
        check_repo(repo)?;
        check_ref(tag)?;
        let path = format!("/repos/{repo}/git/ref/tags/{tag}");
        match self.fetch(&path, "ref", true).await? {
            Some(a) => parse_tag_ref(&a.body).map(Some),
            None => Ok(None),
        }
    }
}
impl<T: Transport + Sync> RestGitHub<T> {
    async fn default_head_impl(&self, repo: &str) -> Result<BranchHead, SourceError> {
        check_repo(repo)?;
        let branch = parse_default_branch(
            &self
                .get(&format!("/repos/{repo}"), "repository")
                .await?
                .body,
        )?;
        check_ref(&branch)?;
        let path = format!("/repos/{repo}/branches/{branch}");
        let commit = parse_branch_commit(&self.get(&path, "branch").await?.body)?;
        Ok(BranchHead { branch, commit })
    }
}

// ---- dispatch and follow (P2-03) ----

/// What one dispatch asks for. It has no `Debug`: `break_glass` is the owner's
/// free text.
pub struct DispatchRequest<'a> {
    pub repo: &'a str,
    /// A bare workflow file name.
    pub workflow: &'a str,
    /// The branch to run on.
    pub git_ref: &'a str,
    pub inputs: DispatchInputs<'a>,
}

/// The inputs a dispatch sends.
pub enum DispatchInputs<'a> {
    /// A deploy: `env` and `version`, and `break_glass` only when it is `Some`.
    Deploy {
        env: &'a str,
        version: &'a str,
        break_glass: Option<&'a str>,
    },
    /// One boolean input set to true. It is sent as the string "true", as
    /// `workflow_dispatch` takes every input.
    Flag { name: &'a str },
}

/// The run GitHub says it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchedRun {
    pub run_id: u64,
}

/// Why a dispatch did not give a run. Each variant says whether a run may have
/// been started. None holds a token, a header, a body or a URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchError {
    /// The token request was answered 403, 404 or 422: the App has no Actions
    /// write yet. Nothing was dispatched.
    AppCannotDispatch(u16),
    /// The token answer granted more (or other) than was asked for.
    TokenTooWide,
    /// No usable token answer (401, 429, 5xx, a timeout, no connection).
    /// Nothing was dispatched.
    TokenUnavailable(Option<u16>),
    /// GitHub refused the dispatch with a 4xx. Nothing was started.
    Refused(u16),
    /// A run may have been started: a 2xx with no usable run id, a 3xx or 5xx,
    /// a timeout or a lost connection.
    Unknown(Option<u16>),
    /// A name that cannot be put in a path. Nothing was sent.
    BadName,
}

/// The path of a workflow's dispatch route.
pub fn dispatch_path(repo: &str, workflow: &str) -> Result<String, SourceError> {
    check_repo(repo)?;
    let bare = workflow
        .strip_suffix(".yml")
        .or_else(|| workflow.strip_suffix(".yaml"));
    if !bare.is_some_and(plain_segment) {
        return Err(bad_name());
    }
    Ok(format!(
        "/repos/{repo}/actions/workflows/{workflow}/dispatches"
    ))
}

/// The dispatch body: `ref`, `inputs` and `return_run_details`, and nothing else.
pub fn dispatch_body(req: &DispatchRequest<'_>) -> Result<String, SourceError> {
    check_ref(req.git_ref)?;
    let mut inputs = serde_json::Map::new();
    match &req.inputs {
        DispatchInputs::Deploy {
            env,
            version,
            break_glass,
        } => {
            check_env(env)?;
            inputs.insert("env".into(), (*env).into());
            inputs.insert("version".into(), (*version).into());
            if let Some(reason) = break_glass {
                inputs.insert("break_glass".into(), (*reason).into());
            }
        }
        DispatchInputs::Flag { name } => {
            if !crate::registry::valid_input(name) {
                return Err(bad_name());
            }
            inputs.insert((*name).into(), "true".into());
        }
    }
    Ok(serde_json::json!({
        "ref": req.git_ref,
        "inputs": inputs,
        "return_run_details": true,
    })
    .to_string())
}

/// Sorts GitHub's answer to a dispatch. Only a 200 with a whole `workflow_run_id`
/// above 0 is a run; any other 2xx may still have started one.
pub fn parse_dispatch_answer(status: u16, body: &[u8]) -> Result<DispatchedRun, DispatchError> {
    if status == 200 {
        let id = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("workflow_run_id").and_then(serde_json::Value::as_u64))
            .filter(|id| *id > 0);
        return id
            .map(|run_id| DispatchedRun { run_id })
            .ok_or(DispatchError::Unknown(Some(status)));
    }
    if (400..500).contains(&status) {
        Err(DispatchError::Refused(status))
    } else {
        Err(DispatchError::Unknown(Some(status)))
    }
}

/// A run, as far as the follower reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInfo {
    pub status: String,
    pub conclusion: Option<String>,
    /// The commit the run built, when GitHub gave a full commit id.
    pub head_sha: Option<String>,
}

/// One job of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunJob {
    pub conclusion: Option<String>,
    /// The check run id the job's `check_run_url` ends in, when that URL is on
    /// this repository.
    pub check_run_id: Option<u64>,
}

/// The two fields of an annotation the hub reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotation {
    pub title: Option<String>,
    pub level: Option<String>,
}

fn json_of(body: &[u8], what: &str) -> Result<serde_json::Value, SourceError> {
    serde_json::from_slice(body).map_err(|_| SourceError::Malformed(what.into()))
}

fn text_of(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(str::to_string)
}

pub fn parse_run(body: &[u8]) -> Result<RunInfo, SourceError> {
    let v = json_of(body, "run")?;
    Ok(RunInfo {
        status: text_of(&v, "status").ok_or_else(|| SourceError::Malformed("run".into()))?,
        conclusion: text_of(&v, "conclusion"),
        head_sha: text_of(&v, "head_sha").filter(|s| super::github::is_full_commit_id(s)),
    })
}

/// The number of pending deployments of a run.
pub fn parse_pending_deployments(body: &[u8]) -> Result<usize, SourceError> {
    json_of(body, "pending deployments")?
        .as_array()
        .map(Vec::len)
        .ok_or_else(|| SourceError::Malformed("pending deployments".into()))
}

pub fn parse_run_jobs(body: &[u8], repo: &str) -> Result<Vec<RunJob>, SourceError> {
    let v = json_of(body, "run jobs")?;
    let jobs = v
        .get("jobs")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| SourceError::Malformed("run jobs".into()))?;
    let prefix = format!("{API_PREFIX}repos/{repo}/check-runs/");
    Ok(jobs
        .iter()
        .map(|j| {
            let check_run_id = text_of(j, "check_run_url")
                .and_then(|u| u.strip_prefix(&prefix).map(str::to_string))
                .filter(|d| !d.is_empty() && d.len() <= 19 && d.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|d| d.parse::<u64>().ok());
            RunJob {
                conclusion: text_of(j, "conclusion"),
                check_run_id,
            }
        })
        .collect())
}

pub fn parse_annotations(body: &[u8]) -> Result<Vec<Annotation>, SourceError> {
    let v = json_of(body, "annotations")?;
    let list = v
        .as_array()
        .ok_or_else(|| SourceError::Malformed("annotations".into()))?;
    Ok(list
        .iter()
        .map(|a| Annotation {
            title: text_of(a, "title"),
            level: text_of(a, "annotation_level"),
        })
        .collect())
}

/// The reads the follower makes on a run, all GETs on the read token.
pub trait Runs {
    fn run(
        &self,
        repo: &str,
        run_id: u64,
    ) -> impl Future<Output = Result<RunInfo, SourceError>> + Send;
    fn pending_deployments(
        &self,
        repo: &str,
        run_id: u64,
    ) -> impl Future<Output = Result<usize, SourceError>> + Send;
    fn run_jobs(
        &self,
        repo: &str,
        run_id: u64,
    ) -> impl Future<Output = Result<Vec<RunJob>, SourceError>> + Send;
    /// The first page of a check run's annotations. Only the rollback reader
    /// uses it.
    fn annotations(
        &self,
        repo: &str,
        check_run_id: u64,
    ) -> impl Future<Output = Result<Vec<Annotation>, SourceError>> + Send;
}

impl<T: Transport + Sync> Runs for RestGitHub<T> {
    async fn run(&self, repo: &str, run_id: u64) -> Result<RunInfo, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/actions/runs/{run_id}");
        parse_run(&self.get(&path, "run").await?.body)
    }

    async fn pending_deployments(&self, repo: &str, run_id: u64) -> Result<usize, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/actions/runs/{run_id}/pending_deployments");
        parse_pending_deployments(&self.get(&path, "pending deployments").await?.body)
    }

    async fn run_jobs(&self, repo: &str, run_id: u64) -> Result<Vec<RunJob>, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/actions/runs/{run_id}/jobs?per_page=100");
        parse_run_jobs(&self.get(&path, "run jobs").await?.body, repo)
    }

    async fn annotations(
        &self,
        repo: &str,
        check_run_id: u64,
    ) -> Result<Vec<Annotation>, SourceError> {
        check_repo(repo)?;
        let path = format!("/repos/{repo}/check-runs/{check_run_id}/annotations?per_page=100");
        parse_annotations(&self.get(&path, "annotations").await?.body)
    }
}

// ---- release writes (P3-03) ----

/// Why a release write did not complete. Each variant says whether anything may
/// be visible on GitHub. None holds a token, a header, a body or a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The token request was answered 403, 404 or 422: the App has no
    /// Contents write yet. Nothing was made.
    AppCannotTag(u16),
    /// The token answer granted more (or other) than was asked for.
    TokenTooWide,
    /// No usable token answer. Nothing was made.
    TokenUnavailable(Option<u16>),
    /// GitHub refused a write with a 4xx, or did not answer it with a 2xx.
    /// Nothing visible was made.
    Refused(u16),
    /// No answer, or a 3xx or 5xx, for a step that makes nothing visible.
    Unavailable(Option<u16>),
    /// The tag object was made but GitHub did not verify it, or did not answer
    /// as asked. No ref was asked for. The text is one fixed reason name.
    NotVerified(&'static str),
    /// The ref exists already.
    RefExists,
    /// GitHub refused the ref with a 4xx.
    RefRefused(u16),
    /// The ref may or may not exist; the tag object's id is kept so that a
    /// later pass can look.
    Unconfirmed {
        tag_object: String,
        status: Option<u16>,
    },
    /// A name that cannot be put in a path. Nothing was sent.
    BadName,
    /// GitHub refused the ref because a repository rule (a ruleset) blocks it.
    RefRuleset(u16),
}

/// A tag that exists: the id of its tag object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagMade {
    pub tag_object: String,
}

/// GitHub's documented `verification.reason` values other than `valid`.
const REASONS: [&str; 12] = [
    "expired_key",
    "not_signing_key",
    "gpgverify_error",
    "gpgverify_unavailable",
    "unsigned",
    "unknown_signature_type",
    "no_user",
    "unverified_email",
    "bad_email",
    "unknown_key",
    "malformed_signature",
    "invalid",
];

fn text(x: Option<&serde_json::Value>) -> Option<&str> {
    x.and_then(serde_json::Value::as_str)
}

/// The body of the tag object request: `tag`, `message`, `object`, `type` and
/// `tagger`, and nothing else.
pub fn tag_body(signed: &SignedTag) -> String {
    serde_json::json!({
        "tag": signed.tag(),
        "message": signed.message(),
        "object": signed.commit(),
        "type": "commit",
        "tagger": {
            "name": signed.tagger().name,
            "email": signed.tagger().email,
            "date": signed.date(),
        },
    })
    .to_string()
}

/// The body of the ref request: `ref` and `sha`, and nothing else.
pub fn ref_body(tag: &str, tag_object: &str) -> String {
    serde_json::json!({"ref": format!("refs/tags/{tag}"), "sha": tag_object}).to_string()
}

/// The body of the release notes request: `body` and nothing else.
pub fn notes_body(text: &str) -> String {
    serde_json::json!({"body": text}).to_string()
}

/// Judges GitHub's answer to the tag object request. `Ok` is the tag
/// object's id; `Err` is one fixed reason name. The answer is read as a
/// `Value`, never into a derived struct.
pub fn judge_tag_answer(body: &[u8], signed: &SignedTag) -> Result<String, &'static str> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Err("other");
    };
    let sha = text(v.get("sha"));
    let object = v.get("object");
    let as_asked = text(v.get("tag")) == Some(signed.tag())
        && text(object.and_then(|o| o.get("sha"))) == Some(signed.commit())
        && text(object.and_then(|o| o.get("type"))) == Some("commit")
        && sha.is_some_and(|s| is_full_commit_id(s) && s.len() == signed.commit().len());
    if !as_asked {
        return Err("answer_differs");
    }
    let verification = v.get("verification");
    let verified =
        verification.and_then(|x| x.get("verified")) == Some(&serde_json::Value::Bool(true));
    let reason = text(verification.and_then(|x| x.get("reason")));
    if !verified && let Some(r) = reason.and_then(|r| REASONS.iter().find(|k| **k == r)) {
        return Err(r);
    }
    let payload = text(verification.and_then(|x| x.get("payload")));
    if payload != Some(signed.payload()) {
        return Err("payload_differs");
    }
    if !verified || reason != Some("valid") {
        return Err("other");
    }
    Ok(sha.unwrap_or_default().to_string())
}

/// Whether a 201 answer to the ref request says what was asked.
pub fn ref_answer_matches(body: &[u8], tag: &str, tag_object: &str) -> bool {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    text(v.get("ref")) == Some(&format!("refs/tags/{tag}"))
        && text(v.get("object").and_then(|o| o.get("sha"))) == Some(tag_object)
        && text(v.get("object").and_then(|o| o.get("type"))) == Some("tag")
}

/// Whether a 422 answer to the ref request is the one for an existing ref.
/// Whether a 4xx answer to a ref create is a rule violation: the JSON
/// `message` starts with `Repository rule violations found`. The text is only
/// compared, never kept.
pub fn ruleset_answer(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .and_then(serde_json::Value::as_str)
                .map(|m| m.starts_with("Repository rule violations found"))
        })
        .unwrap_or(false)
}

pub fn ref_exists_answer(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .and_then(serde_json::Value::as_str)
                .map(|m| m == "Reference already exists")
        })
        .unwrap_or(false)
}
