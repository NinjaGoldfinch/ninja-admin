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
    CheckRun, CiState, Deployment, DeploymentStatus, GitHub, Job, PullRequest, RefStatuses,
    Release, Repo, ci_state, parse_check_runs, parse_deployment_statuses, parse_deployments,
    parse_job, parse_pulls, parse_ref_statuses, parse_release, parse_repositories, rate_limit,
};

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
fn check_ref(git_ref: &str) -> Result<(), SourceError> {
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
