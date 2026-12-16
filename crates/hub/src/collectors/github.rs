//! The GitHub collector (P1-01).
//!
//! One sweep reads, through the [`GitHub`] trait:
//!
//! - the repositories, into the key `repos`;
//! - for each repository, the default-branch CI state, the open pull requests
//!   and the latest release, into `ci/{repo}`, `pulls/{repo}` and
//!   `release/{repo}`;
//! - for each configured service and environment, the deployments with the
//!   status and job `ngf-deploy` reads to decide what is live, into
//!   `deployments/{repo}/{env}`;
//! - for each of those environments whose `deployments/` row was written, the
//!   older entries of the same page, into `history/{repo}/{env}` (P2-04): the
//!   live view first, then every older view read, newest first, or `[]` when
//!   nothing is live. They are read after every `deployments/` and `statuses/`
//!   row of the sweep has been tried, and on down the page until
//!   [`HISTORY_VERSIONS`] distinct release-tag versions that reached live are
//!   known (the live version counts) or the page ends. Main builds
//!   (`is_main_build`) do not count. No second list call is
//!   made. The row is written only when all its reads succeeded; a failure
//!   other than a rate limit is recorded on it, keeps its old body and ends
//!   this reading for the sweep, and touches no other row. It is not on the
//!   stream. Settled entries cost no call, so at start a sweep makes up to two
//!   calls for each older entry read, and later none for settled ones;
//! - for each service, the `staging/smoke` and `prod/deployed` statuses of the
//!   latest release and of each environment's live version, into
//!   `statuses/{repo}`.
//!
//! Every key is a row of the `snapshots` table under the source `github`. A
//! row is written only when every call behind it succeeded. A failed fetch
//! records the error and keeps the old body and fetch time. A rate-limit answer
//! stops the sweep at once and pauses the collector for the time GitHub gave.
//!
//! When `repos()` fails, the rows per repository (`ci/`, `pulls/`, `release/`)
//! are not tried that sweep and get no new error, so they go stale; the
//! staleness rule of the stream shows that. The service rows are still tried.
//!
//! [`run_loop`] sweeps once at once and then every [`INTERVAL`], or when the
//! rate-limit pause ends if that is later, and stops on the shutdown signal.
//! `startup` builds the collector when the GitHub App is set.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::db::Db;
use crate::deploy_checks::{is_main_build, is_release_tag};
use crate::sources::SourceError;
use crate::sources::github::{
    CommitStatus, Deployment, DeploymentState, DeploymentView, GitHub, Job, Release, job_id,
    live_entry, reached_live,
};

/// The `source` column of this collector's rows.
pub const SOURCE: &str = "github";

/// How often this collector is meant to sweep. It is the 60 seconds of the
/// "Collection intervals" table in `docs/ARCHITECTURE.md`, so it is still
/// proposed. The stream's stale rule is this times three.
pub const INTERVAL: Duration = Duration::from_secs(60);

/// With no retry time from GitHub, the first pause and the one after a streak.
const FIRST_BACKOFF: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(15 * 60);
/// The longest one pause may be, whatever GitHub says.
const MAX_PAUSE: Duration = Duration::from_secs(60 * 60);

/// A service the hub deploys, as far as this collector needs it. The caller
/// gives these: the collector does not read the services file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRepo {
    pub name: String,
    /// `owner/name`.
    pub repo: String,
    pub environments: Vec<String>,
}

/// How one sweep ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepOutcome {
    /// Every fetch was tried (some may have failed and kept their old row).
    Complete,
    /// The collector is paused, so the sweep made no call.
    Paused { until_ms: u64 },
    /// GitHub limited the rate during the sweep, which stopped there.
    RateLimited { until_ms: u64 },
}

/// What one sweep did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub outcome: SweepOutcome,
    /// Calls made to GitHub.
    pub calls: usize,
    /// Rows written with a new answer.
    pub stored: usize,
    /// Rows that recorded an error.
    pub failed: usize,
}

/// One entry of `statuses/{repo}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseStatuses {
    pub tag: String,
    pub sha: String,
    pub staging_smoke: Option<CommitStatus>,
    pub prod_deployed: Option<CommitStatus>,
}

/// How long to wait from `now_ms` until `next_due_ms`; zero when it has passed.
pub fn wait_until(next_due_ms: u64, now_ms: u64) -> Duration {
    Duration::from_millis(next_due_ms.saturating_sub(now_ms))
}

/// Runs the collector until `stop` turns true or its sender is dropped: one
/// sweep at once, then one every [`INTERVAL`], later when a rate-limit pause
/// says so. Stopping ends the loop whether it is sweeping or sleeping. It logs
/// fixed text and counts only.
pub async fn run_loop<G: GitHub>(
    mut collector: GitHubCollector<G>,
    clock: impl crate::stream::Clock,
    mut stop: watch::Receiver<bool>,
) {
    let interval_ms = u64::try_from(INTERVAL.as_millis()).unwrap_or(u64::MAX);
    loop {
        if *stop.borrow() || stop.has_changed().is_err() {
            return;
        }
        let started = clock.now_ms();
        let report = tokio::select! {
            report = collector.sweep(started) => report,
            _ = stop.wait_for(|s| *s) => return,
        };
        tracing::debug!(
            calls = report.calls,
            stored = report.stored,
            failed = report.failed,
            "GitHub sweep done"
        );
        let wait = wait_until(collector.next_due_ms(started, interval_ms), clock.now_ms());
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

/// How many distinct release-tag versions that reached live the older entries
/// are read for, the live one counted. The board lists at most one fewer.
pub const HISTORY_VERSIONS: usize = 5;

/// An environment whose `deployments/` row was written, and what is left of
/// its page to read for `history/`.
struct Pending {
    repo: String,
    env: String,
    /// The live view, which ends the `deployments/` body.
    live: Option<DeploymentView>,
    /// The entries of the page after the live one, newest first.
    rest: Vec<Deployment>,
}

/// A rate limit, with the wait GitHub gave if it gave one.
struct Limited(Option<Duration>);

/// A cache key: repository, environment and deployment id.
type CacheKey = (String, String, u64);

pub struct GitHubCollector<G: GitHub> {
    github: G,
    db: Db,
    services: Vec<ServiceRepo>,
    paused_until_ms: u64,
    rate_limit_streak: u32,
    /// Entries that cannot change: an inactive, failed or errored deployment
    /// whose job is completed or absent.
    settled: HashMap<CacheKey, DeploymentView>,
    /// Completed jobs by repository and job id. A job that has finished does
    /// not change.
    jobs: HashMap<(String, u64), Job>,
    /// The jobs the current sweep used; the rest are dropped at its end.
    jobs_used: HashSet<(String, u64)>,
    calls: usize,
}

fn ms(now: u64) -> i64 {
    i64::try_from(now).unwrap_or(i64::MAX)
}

impl<G: GitHub> GitHubCollector<G> {
    pub fn new(github: G, db: Db, services: Vec<ServiceRepo>) -> Self {
        Self {
            github,
            db,
            services,
            paused_until_ms: 0,
            rate_limit_streak: 0,
            settled: HashMap::new(),
            jobs: HashMap::new(),
            jobs_used: HashSet::new(),
            calls: 0,
        }
    }

    /// The services this collector reads the deployments of.
    pub fn services(&self) -> &[ServiceRepo] {
        &self.services
    }

    /// When the next sweep is due: the next interval, or the end of the pause
    /// if that is later.
    pub fn next_due_ms(&self, now_ms: u64, interval_ms: u64) -> u64 {
        now_ms.saturating_add(interval_ms).max(self.paused_until_ms)
    }

    /// One pass over GitHub. `now_ms` is the time in milliseconds since the
    /// epoch, given by the caller.
    pub async fn sweep(&mut self, now_ms: u64) -> SweepReport {
        let mut report = SweepReport {
            outcome: SweepOutcome::Complete,
            calls: 0,
            stored: 0,
            failed: 0,
        };
        if now_ms < self.paused_until_ms {
            report.outcome = SweepOutcome::Paused {
                until_ms: self.paused_until_ms,
            };
            return report;
        }
        self.calls = 0;
        self.jobs_used.clear();
        match self.run(now_ms, &mut report).await {
            Ok(()) => self.rate_limit_streak = 0,
            Err(Limited(wait)) => {
                let wait = match wait {
                    Some(w) => {
                        self.rate_limit_streak = 0;
                        w.min(MAX_PAUSE)
                    }
                    None => {
                        let doubled = FIRST_BACKOFF
                            .saturating_mul(2u32.saturating_pow(self.rate_limit_streak));
                        self.rate_limit_streak = self.rate_limit_streak.saturating_add(1);
                        doubled.min(MAX_BACKOFF)
                    }
                };
                let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
                self.paused_until_ms = now_ms.saturating_add(wait_ms);
                report.outcome = SweepOutcome::RateLimited {
                    until_ms: self.paused_until_ms,
                };
                tracing::warn!(wait_secs = wait.as_secs(), "GitHub rate limit: pausing");
            }
        }
        report.calls = self.calls;
        report
    }

    /// Records the end of one fetch. A good answer is stored. A failure is
    /// recorded against the key, which keeps the old body, and a rate limit is
    /// passed on after that.
    fn finish<T: Serialize>(
        &self,
        key: &str,
        result: Result<T, SourceError>,
        now: u64,
        report: &mut SweepReport,
    ) -> Result<Result<T, SourceError>, Limited> {
        let error = match result {
            Ok(value) => match serde_json::to_string(&value) {
                Ok(body) => match self.db.put_snapshot(SOURCE, key, &body, ms(now)) {
                    Ok(_) => {
                        report.stored += 1;
                        return Ok(Ok(value));
                    }
                    Err(e) => SourceError::Unavailable(format!("cannot store: {e}")),
                },
                Err(_) => SourceError::Malformed("cannot write the snapshot".into()),
            },
            Err(e) => e,
        };
        self.fail(key, &error, now, report);
        match error {
            SourceError::RateLimited { retry_after } => Err(Limited(retry_after)),
            other => Ok(Err(other)),
        }
    }

    fn fail(&self, key: &str, error: &SourceError, now: u64, report: &mut SweepReport) {
        // `SourceError`'s text never holds a token, a header or an answer body.
        let text = error.to_string();
        tracing::warn!(key, error = %text, "GitHub fetch failed; keeping the old snapshot");
        if let Err(e) = self.db.snapshot_failed(SOURCE, key, &text, ms(now)) {
            tracing::error!(key, error = %e, "cannot record a failed fetch");
        }
        report.failed += 1;
    }

    async fn run(&mut self, now: u64, report: &mut SweepReport) -> Result<(), Limited> {
        let mut releases: HashMap<String, Result<Option<Release>, SourceError>> = HashMap::new();

        self.calls += 1;
        let repos = self.github.repos().await;
        if let Ok(repos) = self.finish("repos", repos, now, report)? {
            let mut expected: Vec<String> = vec!["repos".into()];
            for r in &repos {
                let name = &r.full_name;
                expected.extend([
                    format!("ci/{name}"),
                    format!("pulls/{name}"),
                    format!("release/{name}"),
                ]);
            }
            for s in &self.services {
                expected.push(format!("statuses/{}", s.repo));
                for e in &s.environments {
                    expected.push(format!("deployments/{}/{e}", s.repo));
                    expected.push(format!("history/{}/{e}", s.repo));
                }
            }
            if let Err(e) = self.db.prune_snapshots(SOURCE, &expected) {
                tracing::error!(error = %e, "cannot prune old snapshots");
            }
            for r in &repos {
                let name = &r.full_name;
                self.calls += 1;
                let ci = self.github.ci_state(name, &r.default_branch).await;
                self.finish(&format!("ci/{name}"), ci, now, report)?.ok();
                self.calls += 1;
                let pulls = self.github.open_pulls(name).await;
                self.finish(&format!("pulls/{name}"), pulls, now, report)?
                    .ok();
                self.calls += 1;
                let release = self.github.latest_release(name).await;
                let kept = self.finish(&format!("release/{name}"), release, now, report)?;
                releases.insert(name.clone(), kept);
            }
        }

        let mut pending: Vec<Pending> = Vec::new();
        for service in self.services.clone() {
            self.service(&service, &mut releases, &mut pending, now, report)
                .await?;
        }
        // The older entries are read after every `deployments/` and
        // `statuses/` row of every service has been tried, so they delay none
        // of them. A failure other than a rate limit ends this reading for the
        // sweep and touches no other row.
        for p in pending {
            let key = format!("history/{}/{}", p.repo, p.env);
            let read = self.older(&p).await;
            if self.finish(&key, read, now, report)?.is_err() {
                break;
            }
        }
        let services = &self.services;
        let wanted = |k: &CacheKey| {
            services
                .iter()
                .any(|s| s.repo == k.0 && s.environments.contains(&k.1))
        };
        self.settled.retain(|k, _| wanted(k));
        let used = &self.jobs_used;
        self.jobs.retain(|k, _| used.contains(k));
        Ok(())
    }

    async fn service(
        &mut self,
        service: &ServiceRepo,
        releases: &mut HashMap<String, Result<Option<Release>, SourceError>>,
        pending: &mut Vec<Pending>,
        now: u64,
        report: &mut SweepReport,
    ) -> Result<(), Limited> {
        let repo = &service.repo;
        let mut live_tags: Vec<String> = Vec::new();
        // The first failure that the statuses depend on.
        let mut dependency: Option<SourceError> = None;
        for env in &service.environments {
            let (walked, rest) = match self.walk(repo, env).await {
                Ok((views, rest)) => (Ok(views), rest),
                Err(e) => (Err(e), Vec::new()),
            };
            let key = format!("deployments/{repo}/{env}");
            match self.finish(&key, walked, now, report)? {
                Ok(views) => {
                    let at = live_entry(&views);
                    let live = at
                        .and_then(|i| views[i].job.as_ref())
                        .and_then(|j| j.version.clone());
                    live_tags.extend(live);
                    pending.push(Pending {
                        repo: repo.clone(),
                        env: env.clone(),
                        live: at.map(|i| views[i].clone()),
                        rest,
                    });
                }
                Err(e) => dependency = dependency.or(Some(e)),
            }
        }

        let release = match releases.get(repo) {
            Some(known) => known.clone(),
            None => {
                self.calls += 1;
                let asked = self.github.latest_release(repo).await;
                if let Err(SourceError::RateLimited { retry_after }) = &asked {
                    self.fail(
                        &format!("statuses/{repo}"),
                        &SourceError::RateLimited {
                            retry_after: *retry_after,
                        },
                        now,
                        report,
                    );
                    return Err(Limited(*retry_after));
                }
                releases.insert(repo.clone(), asked.clone());
                asked
            }
        };
        let key = format!("statuses/{repo}");
        let built = match (dependency, release) {
            (Some(e), _) | (None, Err(e)) => Err(e),
            (None, Ok(release)) => {
                let latest: Option<String> = release.map(|r| r.tag);
                let mut tags: Vec<(String, bool)> =
                    latest.iter().map(|t| (t.clone(), true)).collect();
                for t in live_tags {
                    if !tags.iter().any(|(have, _)| *have == t) {
                        tags.push((t, false));
                    }
                }
                self.statuses(repo, &tags).await
            }
        };
        self.finish(&key, built, now, report)?.ok();
        Ok(())
    }

    async fn statuses(
        &mut self,
        repo: &str,
        tags: &[(String, bool)],
    ) -> Result<Vec<ReleaseStatuses>, SourceError> {
        let mut out = Vec::new();
        for (tag, strict) in tags {
            self.calls += 1;
            let asked = self.github.ref_statuses(repo, tag).await;
            // A live version whose tag is gone or unreadable is skipped, so it
            // cannot freeze the latest release's entry. The latest release's
            // own lookup stays strict.
            let s = match asked {
                Err(SourceError::Refused(_)) if !strict => continue,
                other => other?,
            };
            out.push(ReleaseStatuses {
                tag: tag.clone(),
                staging_smoke: s.get("staging/smoke").cloned(),
                prod_deployed: s.get("prod/deployed").cloned(),
                sha: s.sha,
            });
        }
        Ok(out)
    }

    /// The deployments of one environment, newest first, down to the live one,
    /// and the rest of the same page after it (empty when nothing is live).
    ///
    /// A `Refused` answer for one deployment's status or job means "none" for
    /// that entry. Any other failure fails the whole environment.
    async fn walk(
        &mut self,
        repo: &str,
        env: &str,
    ) -> Result<(Vec<DeploymentView>, Vec<Deployment>), SourceError> {
        self.calls += 1;
        let page: Vec<Deployment> = self.github.deployments(repo, env).await?;
        let ids: HashSet<u64> = page.iter().map(|d| d.id).collect();
        let this = |k: &CacheKey| k.0 == repo && k.1 == env;
        self.settled.retain(|k, _| !this(k) || ids.contains(&k.2));

        let mut views: Vec<DeploymentView> = Vec::new();
        let mut page = page.into_iter();
        while let Some(deployment) = page.next() {
            views.push(self.view_of(repo, env, deployment).await?);
            if live_entry(&views).is_some() {
                return Ok((views, page.collect()));
            }
        }
        Ok((views, Vec::new()))
    }

    /// One deployment with its newest status and its job: from the settled
    /// cache when it is there, else by asking.
    async fn view_of(
        &mut self,
        repo: &str,
        env: &str,
        deployment: Deployment,
    ) -> Result<DeploymentView, SourceError> {
        let key: CacheKey = (repo.to_string(), env.to_string(), deployment.id);
        if let Some(view) = self.settled.get(&key) {
            return Ok(view.clone());
        }
        self.calls += 1;
        let status = soft(self.github.deployment_status(repo, deployment.id).await)?.flatten();
        let job_number = status
            .as_ref()
            .and_then(|s| s.log_url.as_deref())
            .and_then(job_id);
        let job = match job_number {
            None => None,
            Some(n) => match self.jobs.get(&(repo.to_string(), n)) {
                Some(job) => {
                    self.jobs_used.insert((repo.to_string(), n));
                    Some(job.clone())
                }
                None => {
                    self.calls += 1;
                    let job = soft(self.github.job(repo, n).await)?;
                    if let Some(j) = job.as_ref().filter(|j| j.completed) {
                        let id = (repo.to_string(), n);
                        self.jobs_used.insert(id.clone());
                        self.jobs.insert(id, j.clone());
                    }
                    job
                }
            },
        };
        let stable = status.as_ref().is_some_and(|s| {
            matches!(
                s.state,
                DeploymentState::Inactive | DeploymentState::Failure | DeploymentState::Error
            )
        }) && job.as_ref().is_none_or(|j| j.completed);
        let view = DeploymentView {
            deployment,
            status,
            job,
        };
        if stable {
            self.settled.insert(key, view.clone());
        }
        Ok(view)
    }

    /// The body of `history/{repo}/{env}`: the live view, then the older
    /// entries of the same page, newest first, read until [`HISTORY_VERSIONS`]
    /// distinct release-tag versions that reached live are known. The live
    /// version takes one place whatever its version. A main build
    /// ([`is_main_build`]) does not count, so the reading goes on down the page
    /// past it; a page holding mostly main builds can give a short list, which
    /// is accepted. The next entry is not asked once the places are full. It
    /// makes no list call.
    async fn older(&mut self, p: &Pending) -> Result<Vec<DeploymentView>, SourceError> {
        let Some(live) = &p.live else {
            return Ok(Vec::new());
        };
        let mut out = vec![live.clone()];
        let mut known: Vec<String> = live
            .job
            .as_ref()
            .and_then(|j| j.version.clone())
            .into_iter()
            .collect();
        for deployment in &p.rest {
            if known.len() >= HISTORY_VERSIONS {
                break;
            }
            let view = self.view_of(&p.repo, &p.env, deployment.clone()).await?;
            if reached_live(&view)
                && let Some(v) = view.job.as_ref().and_then(|j| j.version.as_deref())
                && is_release_tag(v)
                && !is_main_build(v)
                && !known.iter().any(|k| k == v)
            {
                known.push(v.to_string());
            }
            out.push(view);
        }
        Ok(out)
    }
}

/// A `Refused` answer is "no answer" for one deployment's lookup. Anything
/// else that failed is passed on.
fn soft<T>(r: Result<T, SourceError>) -> Result<Option<T>, SourceError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(SourceError::Refused(_)) => Ok(None),
        Err(e) => Err(e),
    }
}
