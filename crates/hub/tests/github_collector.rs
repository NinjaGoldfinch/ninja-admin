//! The GitHub collector (P1-01), over the fake and a counting wrapper.
//!
//! One test or more per box of the task. Times are passed in, so no test waits.

mod common;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hub::collectors::github::{
    GitHubCollector, SOURCE, ServiceRepo, SweepOutcome, run_loop, wait_until,
};
use hub::db::{Db, Snapshot};
use hub::sources::SourceError;
use hub::sources::fake::{Failure, FakeGitHub, fixtures_dir};
use hub::sources::github::{
    CiState, Deployment, DeploymentStatus, GitHub, Job, PullRequest, RefStatuses, Release, Repo,
};
use serde_json::Value;

const RIOT: &str = "NinjaGoldfinch/riot-proxy";
const T0: u64 = 1_700_000_000_000;

struct Inner {
    fake: FakeGitHub,
    calls: AtomicUsize,
    /// The call (1-based, counted over the wrapper's life) that is rate limited.
    limit_at: Mutex<Option<usize>>,
    job_error: Mutex<Option<SourceError>>,
    ci_error: Mutex<Option<SourceError>>,
    /// A tag whose commit statuses answer `Refused`.
    gone_tag: Mutex<Option<String>>,
    /// Every call, by label, in order.
    log: Mutex<Vec<String>>,
    /// A call label that is rate limited, whenever it is made.
    limit_label: Mutex<Option<String>>,
    /// A call label that answers `Unavailable`, whenever it is made.
    fail_label: Mutex<Option<String>>,
}

/// Counts every call and can fail one of them.
#[derive(Clone)]
struct Counting(Arc<Inner>);

impl Counting {
    fn over(fake: FakeGitHub) -> Self {
        Self(Arc::new(Inner {
            fake,
            calls: AtomicUsize::new(0),
            limit_at: Mutex::new(None),
            job_error: Mutex::new(None),
            ci_error: Mutex::new(None),
            gone_tag: Mutex::new(None),
            log: Mutex::new(Vec::new()),
            limit_label: Mutex::new(None),
            fail_label: Mutex::new(None),
        }))
    }

    fn fixtures() -> Self {
        Self::over(FakeGitHub::from_fixtures())
    }

    fn calls(&self) -> usize {
        self.0.calls.load(Ordering::SeqCst)
    }

    fn fail(&self, f: Option<Failure>) {
        self.0.fake.set_failure(f);
    }

    fn limit_at(&self, n: Option<usize>) {
        *self.0.limit_at.lock().unwrap() = n;
    }

    fn job_fails(&self, e: Option<SourceError>) {
        *self.0.job_error.lock().unwrap() = e;
    }

    fn ci_fails(&self, e: Option<SourceError>) {
        *self.0.ci_error.lock().unwrap() = e;
    }

    /// The calls made so far, in order, as `repos`, `deployments/{env}`,
    /// `status/{id}`, `job/{id}`, `ref/{tag}` and so on.
    fn log(&self) -> Vec<String> {
        self.0.log.lock().unwrap().clone()
    }

    fn tick(&self, label: String) -> Result<(), SourceError> {
        let n = self.0.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.log.lock().unwrap().push(label.clone());
        if self.0.limit_label.lock().unwrap().as_deref() == Some(label.as_str()) {
            return Err(SourceError::RateLimited {
                retry_after: Some(Duration::from_secs(30)),
            });
        }
        if self.0.fail_label.lock().unwrap().as_deref() == Some(label.as_str()) {
            return Err(SourceError::Unavailable("HTTP 502 for a test".into()));
        }
        if *self.0.limit_at.lock().unwrap() == Some(n) {
            return Err(SourceError::RateLimited {
                retry_after: Some(Duration::from_secs(30)),
            });
        }
        Ok(())
    }
}

impl GitHub for Counting {
    async fn repos(&self) -> Result<Vec<Repo>, SourceError> {
        self.tick("repos".into())?;
        self.0.fake.repos().await
    }
    async fn ci_state(&self, repo: &str, git_ref: &str) -> Result<CiState, SourceError> {
        self.tick("ci".into())?;
        if let Some(e) = self.0.ci_error.lock().unwrap().clone() {
            return Err(e);
        }
        self.0.fake.ci_state(repo, git_ref).await
    }
    async fn open_pulls(&self, repo: &str) -> Result<Vec<PullRequest>, SourceError> {
        self.tick("pulls".into())?;
        self.0.fake.open_pulls(repo).await
    }
    async fn latest_release(&self, repo: &str) -> Result<Option<Release>, SourceError> {
        self.tick("release".into())?;
        self.0.fake.latest_release(repo).await
    }
    async fn deployments(&self, repo: &str, env: &str) -> Result<Vec<Deployment>, SourceError> {
        self.tick(format!("deployments/{env}"))?;
        self.0.fake.deployments(repo, env).await
    }
    async fn ref_statuses(&self, repo: &str, git_ref: &str) -> Result<RefStatuses, SourceError> {
        self.tick(format!("ref/{git_ref}"))?;
        if self.0.gone_tag.lock().unwrap().as_deref() == Some(git_ref) {
            return Err(SourceError::Refused("HTTP 422 for commit statuses".into()));
        }
        self.0.fake.ref_statuses(repo, git_ref).await
    }
    async fn deployment_status(
        &self,
        repo: &str,
        id: u64,
    ) -> Result<Option<DeploymentStatus>, SourceError> {
        self.tick(format!("status/{id}"))?;
        self.0.fake.deployment_status(repo, id).await
    }
    async fn job(&self, repo: &str, id: u64) -> Result<Job, SourceError> {
        self.tick(format!("job/{id}"))?;
        if let Some(e) = self.0.job_error.lock().unwrap().clone() {
            return Err(e);
        }
        self.0.fake.job(repo, id).await
    }
}

fn riot() -> Vec<ServiceRepo> {
    vec![ServiceRepo {
        name: "riot-proxy".into(),
        repo: RIOT.into(),
        environments: vec!["staging".into(), "prod".into()],
    }]
}

fn setup(name: &str, services: Vec<ServiceRepo>) -> (Counting, Db, GitHubCollector<Counting>) {
    let db = Db::open(&common::test_dir(name).join("hub.sqlite3")).unwrap();
    let gh = Counting::fixtures();
    let collector = GitHubCollector::new(gh.clone(), db.clone(), services);
    (gh, db, collector)
}

fn row(db: &Db, key: &str) -> Snapshot {
    db.snapshot(SOURCE, key)
        .unwrap()
        .unwrap_or_else(|| panic!("no row {key}"))
}

fn json(db: &Db, key: &str) -> Value {
    serde_json::from_str(row(db, key).body.as_deref().expect("a body")).unwrap()
}

fn keys(db: &Db) -> Vec<String> {
    db.snapshots(SOURCE)
        .unwrap()
        .into_iter()
        .map(|s| s.key)
        .collect()
}

/// The rows of a sweep over the fixtures with riot-proxy configured: `repos`,
/// three rows for each of three repositories, two environments and statuses.
/// P2-04: plus one `history/` row for each of the two environments.
const ALL_ROWS: usize = 1 + 9 + 2 + 1 + 2;

// ---- box 1: the repositories ----

#[tokio::test]
async fn the_repositories_are_stored_with_their_facts() {
    let (_, db, mut c) = setup("gh_repos", vec![]);
    c.sweep(T0).await;
    let repos = json(&db, "repos");
    let repos = repos.as_array().unwrap();
    assert_eq!(repos.len(), 3);
    let by = |n: &str| repos.iter().find(|r| r["name"] == n).unwrap();
    assert_eq!(by("riot-proxy")["visibility"], "public");
    assert_eq!(by("example-private")["visibility"], "private");
    assert_eq!(by("example-archived")["archived"], true);
    assert_eq!(by("riot-proxy")["archived"], false);
    assert_eq!(by("riot-proxy")["default_branch"], "main");
    assert_eq!(by("riot-proxy")["pushed_at"], "2026-12-10T08:30:00Z");
}

// ---- box 2: CI, pull requests and the latest release ----

#[tokio::test]
async fn each_repository_has_ci_pulls_and_a_release_snapshot() {
    let (_, db, mut c) = setup("gh_per_repo", vec![]);
    c.sweep(T0).await;
    for repo in [
        RIOT,
        "NinjaGoldfinch/example-private",
        "NinjaGoldfinch/example-archived",
    ] {
        for kind in ["ci", "pulls", "release"] {
            row(&db, &format!("{kind}/{repo}"));
        }
    }
    assert_eq!(json(&db, &format!("ci/{RIOT}")), "passing");
    assert_eq!(json(&db, "ci/NinjaGoldfinch/example-private"), "failing");
    assert_eq!(json(&db, "ci/NinjaGoldfinch/example-archived"), "none");
    assert_eq!(
        json(&db, &format!("pulls/{RIOT}"))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(json(&db, &format!("release/{RIOT}"))["tag"], "v2.13.0");
    assert_eq!(
        json(&db, "release/NinjaGoldfinch/example-archived"),
        Value::Null
    );
}

// ---- box 3: deployments and release statuses of the services ----

#[tokio::test]
async fn deployments_show_what_is_live_from_the_job_and_not_from_the_ref() {
    let (_, db, mut c) = setup("gh_deployments", riot());
    c.sweep(T0).await;

    let staging = json(&db, &format!("deployments/{RIOT}/staging"));
    // The walk stops at the live entry.
    let staging = staging.as_array().unwrap();
    assert_eq!(staging.len(), 1);
    assert_eq!(staging[0]["deployment"]["id"], 9002);
    assert_eq!(staging[0]["job"]["version"], "v2.13.0");
    assert_eq!(staging[0]["status"]["state"], "success");
    assert!(
        staging[0]["status"]["log_url"]
            .as_str()
            .unwrap()
            .ends_with("/job/8002"),
        "the status's URL is kept"
    );

    let prod = json(&db, &format!("deployments/{RIOT}/prod"));
    let prod = prod.as_array().unwrap();
    assert_eq!(prod.len(), 1);
    assert_eq!(prod[0]["deployment"]["id"], 9000);
    // A deploy started by hand: the ref is `main`, the version is in the job.
    assert_eq!(prod[0]["deployment"]["git_ref"], "main");
    assert_eq!(prod[0]["job"]["version"], "v2.12.0");
    assert_eq!(prod[0]["job"]["deploy_step_ok"], true);
}

#[tokio::test]
async fn statuses_cover_the_latest_release_and_each_live_version_once() {
    let (_, db, mut c) = setup("gh_statuses", riot());
    c.sweep(T0).await;
    let statuses = json(&db, &format!("statuses/{RIOT}"));
    let statuses = statuses.as_array().unwrap();
    assert_eq!(
        statuses.len(),
        2,
        "v2.13.0 is latest and live on staging: no tag twice"
    );
    assert_eq!(statuses[0]["tag"], "v2.13.0");
    assert_eq!(statuses[0]["staging_smoke"]["state"], "success");
    assert_eq!(statuses[0]["prod_deployed"], Value::Null);
    assert_eq!(statuses[0]["sha"].as_str().unwrap().len(), 64);
    assert_eq!(statuses[1]["tag"], "v2.12.0");
    assert_eq!(statuses[1]["prod_deployed"]["state"], "success");
}

#[tokio::test]
async fn a_live_version_whose_tag_is_gone_does_not_freeze_the_latest_release() {
    let (gh, db, mut c) = setup("gh_gone_tag", riot());
    // v2.12.0 is live on prod only.
    *gh.0.gone_tag.lock().unwrap() = Some("v2.12.0".into());
    c.sweep(T0).await;
    let row = row(&db, &format!("statuses/{RIOT}"));
    assert!(row.error.is_none());
    assert_eq!(row.fetched_at_ms, Some(T0 as i64));
    let statuses = json(&db, &format!("statuses/{RIOT}"));
    let statuses = statuses.as_array().unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0]["tag"], "v2.13.0");
    // The latest release's own lookup stays strict.
    *gh.0.gone_tag.lock().unwrap() = Some("v2.13.0".into());
    c.sweep(T0 + 1000).await;
    let row = self::row(&db, &format!("statuses/{RIOT}"));
    assert!(row.error.is_some());
    assert_eq!(row.fetched_at_ms, Some(T0 as i64));
}

#[tokio::test]
async fn the_latest_release_is_not_asked_twice() {
    let (gh, db, mut c) = setup("gh_release_once", riot());
    let report = c.sweep(T0).await;
    assert_eq!(report.calls, gh.calls());
    // repos 1; three calls for each of 3 repositories; staging and prod 3
    // each (deployments, status, job); two tags. P2-04: plus the older entry
    // 9001 of staging, read for `history/` after the rows above: its status and
    // its job.
    assert_eq!(report.calls, 1 + 9 + 3 + 3 + 2 + 2);
    assert!(row(&db, &format!("statuses/{RIOT}")).error.is_none());
}

// ---- box 4: snapshots keep their fetch time, and a failure keeps the old one ----

#[tokio::test]
async fn every_row_carries_the_time_of_its_fetch() {
    let (_, db, mut c) = setup("gh_time", riot());
    let report = c.sweep(T0).await;
    assert_eq!(report.outcome, SweepOutcome::Complete);
    let rows = db.snapshots(SOURCE).unwrap();
    assert_eq!(rows.len(), ALL_ROWS);
    for r in rows {
        assert_eq!(r.fetched_at_ms, Some(T0 as i64), "{}", r.key);
        assert!(r.error.is_none());
    }
}

#[tokio::test]
async fn a_failed_fetch_keeps_the_old_body_and_time() {
    for (n, failure) in [Failure::Unavailable, Failure::Malformed]
        .into_iter()
        .enumerate()
    {
        let (gh, db, mut c) = setup(&format!("gh_failure_{n}"), riot());
        c.sweep(T0).await;
        let before = db.snapshots(SOURCE).unwrap();
        gh.fail(Some(failure));
        let report = c.sweep(T0 + 60_000).await;
        assert_eq!(report.outcome, SweepOutcome::Complete);
        assert_eq!(report.stored, 0);
        let after = db.snapshots(SOURCE).unwrap();
        assert_eq!(before.len(), after.len());
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(
                (&b.body, b.fetched_at_ms),
                (&a.body, a.fetched_at_ms),
                "{}",
                a.key
            );
            // The repositories failed, so the rows per repository were not tried.
            let tried = a.key == "repos"
                || a.key.starts_with("deployments/")
                || a.key.starts_with("statuses/");
            assert_eq!(a.error.is_some(), tried, "{}", a.key);
        }
        // The next good answer clears the error.
        gh.fail(None);
        c.sweep(T0 + 120_000).await;
        for r in db.snapshots(SOURCE).unwrap() {
            assert!(r.error.is_none() && r.fetched_at_ms == Some(T0 as i64 + 120_000));
        }
    }
}

#[tokio::test]
async fn one_failing_fetch_does_not_stop_the_others() {
    let (gh, db, mut c) = setup("gh_one_failure", riot());
    c.sweep(T0).await;
    gh.ci_fails(Some(SourceError::Unavailable(
        "HTTP 503 for check runs".into(),
    )));
    let report = c.sweep(T0 + 5000).await;
    assert_eq!(report.failed, 3);
    let ci = row(&db, &format!("ci/{RIOT}"));
    assert_eq!(ci.fetched_at_ms, Some(T0 as i64));
    assert_eq!(ci.body.as_deref(), Some("\"passing\""));
    assert!(ci.error.unwrap().contains("503"));
    assert_eq!(
        row(&db, &format!("pulls/{RIOT}")).fetched_at_ms,
        Some(T0 as i64 + 5000)
    );
}

#[tokio::test]
async fn a_source_that_never_answered_shows_its_error() {
    let (gh, db, mut c) = setup("gh_first_failure", riot());
    gh.fail(Some(Failure::Unavailable));
    c.sweep(T0).await;
    let repos = row(&db, "repos");
    assert_eq!(repos.body, None);
    assert_eq!(repos.fetched_at_ms, None);
    assert!(repos.error.unwrap().starts_with("unavailable"));
}

#[tokio::test]
async fn a_refused_job_is_skipped_but_other_failures_fail_the_environment() {
    // A 404 for one job: the entry has no job and the walk goes on.
    let (gh, db, mut c) = setup("gh_job_refused", riot());
    gh.job_fails(Some(SourceError::Refused("HTTP 404 for job".into())));
    c.sweep(T0).await;
    let staging = json(&db, &format!("deployments/{RIOT}/staging"));
    let staging = staging.as_array().unwrap();
    assert_eq!(staging.len(), 2, "no version, so the walk went on");
    assert!(staging.iter().all(|v| v["job"].is_null()));
    assert!(
        row(&db, &format!("deployments/{RIOT}/staging"))
            .error
            .is_none()
    );

    // Unavailable fails the environment's snapshot and keeps the old one.
    let (gh, db, mut c) = setup("gh_job_unavailable", riot());
    c.sweep(T0).await;
    gh.job_fails(Some(SourceError::Unavailable("HTTP 502 for job".into())));
    // Finished jobs are cached, so a new collector makes the lookup again.
    drop(c);
    let mut c = GitHubCollector::new(gh.clone(), db.clone(), riot());
    c.sweep(T0 + 1000).await;
    let staging = row(&db, &format!("deployments/{RIOT}/staging"));
    assert_eq!(staging.fetched_at_ms, Some(T0 as i64));
    assert!(staging.error.unwrap().contains("502"));
    assert!(row(&db, &format!("statuses/{RIOT}")).error.is_some());
}

// ---- keeping the walk cheap ----

#[tokio::test]
async fn a_second_sweep_makes_fewer_calls_because_finished_jobs_are_cached() {
    let (_, _, mut c) = setup("gh_cache", riot());
    let first = c.sweep(T0).await;
    let second = c.sweep(T0 + 60_000).await;
    assert!(
        second.calls < first.calls,
        "{} {}",
        second.calls,
        first.calls
    );
    // The two jobs, and (P2-04) the status and job of the older staging entry
    // 9001, which is settled after the first sweep.
    assert_eq!(
        first.calls - second.calls,
        4,
        "the jobs and the older entry"
    );
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[tokio::test]
async fn an_inactive_entry_is_cached_and_a_deployment_in_progress_is_kept() {
    let dir = common::test_dir("gh_settled").join("github");
    copy_dir(&fixtures_dir().join("github"), &dir);
    // 9002 is still running, with no job yet; 9001 is the live one.
    fs::write(
        dir.join("repos/NinjaGoldfinch/riot-proxy/deployments/9002/statuses.json"),
        r#"[{"id":10002,"state":"in_progress","created_at":"2026-12-09T03:25:00Z"}]"#,
    )
    .unwrap();
    let db = Db::open(&common::test_dir("gh_settled_db").join("hub.sqlite3")).unwrap();
    let gh = Counting::over(FakeGitHub::with_dir(&dir));
    let services = vec![ServiceRepo {
        name: "riot-proxy".into(),
        repo: RIOT.into(),
        environments: vec!["staging".into()],
    }];
    let mut c = GitHubCollector::new(gh, db.clone(), services);
    let first = c.sweep(T0).await;
    let staging = json(&db, &format!("deployments/{RIOT}/staging"));
    let staging = staging.as_array().unwrap();
    assert_eq!(staging.len(), 2);
    assert_eq!(staging[0]["status"]["state"], "in_progress");
    assert_eq!(staging[1]["status"]["state"], "inactive");
    assert_eq!(staging[1]["job"]["version"], "v2.12.0");
    let second = c.sweep(T0 + 1000).await;
    // The settled entry costs no status call and no job call.
    assert_eq!(first.calls - second.calls, 2);
}

// ---- pruning ----

#[tokio::test]
async fn rows_for_things_that_are_gone_are_pruned_after_the_repositories_are_read() {
    let (gh, db, mut c) = setup("gh_prune", riot());
    c.sweep(T0).await;
    db.put_snapshot(SOURCE, "ci/NinjaGoldfinch/gone", "\"passing\"", 1)
        .unwrap();
    db.put_snapshot(SOURCE, "deployments/NinjaGoldfinch/gone/prod", "[]", 1)
        .unwrap();
    db.put_snapshot("other", "x", "1", 1).unwrap();
    // The repositories could not be read: nothing is pruned.
    gh.fail(Some(Failure::Unavailable));
    c.sweep(T0 + 1000).await;
    assert!(keys(&db).contains(&"ci/NinjaGoldfinch/gone".to_string()));
    gh.fail(Some(Failure::RateLimited(Some(Duration::from_secs(1)))));
    c.sweep(T0 + 2000).await;
    assert!(keys(&db).contains(&"ci/NinjaGoldfinch/gone".to_string()));
    gh.fail(None);
    c.sweep(T0 + 10_000).await;
    let k = keys(&db);
    assert!(!k.iter().any(|k| k.contains("gone")), "{k:?}");
    assert_eq!(k.len(), ALL_ROWS);
    assert!(db.snapshot("other", "x").unwrap().is_some());

    // A service no longer configured loses its deployment and status rows.
    let mut c = GitHubCollector::new(gh.clone(), db.clone(), vec![]);
    c.sweep(T0 + 20_000).await;
    assert_eq!(keys(&db).len(), 1 + 9);
}

#[tokio::test]
async fn a_failed_fetch_never_removes_a_row() {
    let (gh, db, mut c) = setup("gh_prune_failed", riot());
    c.sweep(T0).await;
    let n = keys(&db).len();
    // Only the deployments fail: the repositories answer.
    gh.job_fails(Some(SourceError::Unavailable("HTTP 500 for job".into())));
    drop(c);
    let mut c = GitHubCollector::new(gh.clone(), db.clone(), riot());
    c.sweep(T0 + 1000).await;
    assert_eq!(keys(&db).len(), n);
}

// ---- box 5: the back-off ----

#[tokio::test]
async fn a_rate_limit_stops_the_sweep_and_pauses_for_the_time_given() {
    let (gh, db, mut c) = setup("gh_limit", riot());
    gh.fail(Some(Failure::RateLimited(Some(Duration::from_secs(120)))));
    let report = c.sweep(T0).await;
    assert_eq!(report.calls, 1);
    assert_eq!(gh.calls(), 1);
    assert_eq!(
        report.outcome,
        SweepOutcome::RateLimited {
            until_ms: T0 + 120_000
        }
    );
    // Only the entry that met the limit has a row, and it is marked failed.
    assert_eq!(keys(&db), ["repos"]);
    assert!(row(&db, "repos").error.unwrap().contains("rate limited"));
    assert_eq!(c.next_due_ms(T0, 30_000), T0 + 120_000);

    let report = c.sweep(T0 + 60_000).await;
    assert_eq!(
        report.outcome,
        SweepOutcome::Paused {
            until_ms: T0 + 120_000
        }
    );
    assert_eq!(report.calls, 0);
    assert_eq!(gh.calls(), 1);

    gh.fail(None);
    let report = c.sweep(T0 + 121_000).await;
    assert_eq!(report.outcome, SweepOutcome::Complete);
    assert!(report.calls > 1);
    assert_eq!(c.next_due_ms(T0 + 121_000, 30_000), T0 + 151_000);
}

#[tokio::test]
async fn without_a_retry_time_the_pause_doubles_and_a_clean_sweep_resets_it() {
    let (gh, _, mut c) = setup("gh_backoff", riot());
    gh.fail(Some(Failure::RateLimited(None)));
    let r = c.sweep(T0).await;
    assert_eq!(
        r.outcome,
        SweepOutcome::RateLimited {
            until_ms: T0 + 60_000
        }
    );
    let r = c.sweep(T0 + 60_000).await;
    assert_eq!(
        r.outcome,
        SweepOutcome::RateLimited {
            until_ms: T0 + 60_000 + 120_000
        }
    );
    let mut now = T0 + 180_000;
    let mut last = 0;
    for _ in 0..8 {
        let r = c.sweep(now).await;
        let SweepOutcome::RateLimited { until_ms } = r.outcome else {
            panic!("{r:?}")
        };
        last = until_ms - now;
        now = until_ms;
    }
    assert_eq!(last, 15 * 60_000, "capped at fifteen minutes");
    gh.fail(None);
    assert_eq!(c.sweep(now).await.outcome, SweepOutcome::Complete);
    gh.fail(Some(Failure::RateLimited(None)));
    let r = c.sweep(now + 1000).await;
    assert_eq!(
        r.outcome,
        SweepOutcome::RateLimited {
            until_ms: now + 1000 + 60_000
        }
    );
}

#[tokio::test]
async fn one_pause_is_at_most_an_hour_whatever_github_says() {
    let (gh, _, mut c) = setup("gh_cap", riot());
    gh.fail(Some(Failure::RateLimited(Some(Duration::from_secs(
        u64::MAX,
    )))));
    let r = c.sweep(T0).await;
    assert_eq!(
        r.outcome,
        SweepOutcome::RateLimited {
            until_ms: T0 + 3_600_000
        }
    );
    // The sum saturates at the end of time.
    let r = c.sweep(u64::MAX - 5).await;
    assert_eq!(r.outcome, SweepOutcome::RateLimited { until_ms: u64::MAX });
}

#[tokio::test]
async fn a_limit_part_way_marks_only_that_entry_and_leaves_the_rest_untouched() {
    let (gh, db, mut c) = setup("gh_part_way", riot());
    c.sweep(T0).await;
    let before = db.snapshots(SOURCE).unwrap();
    // Call 1 is repos, 2 is the CI state and 3 the pull requests of the first
    // repository.
    gh.limit_at(Some(gh.calls() + 3));
    let report = c.sweep(T0 + 1000).await;
    assert_eq!(report.calls, 3);
    assert_eq!(
        report.outcome,
        SweepOutcome::RateLimited {
            until_ms: T0 + 1000 + 30_000
        }
    );
    let ci = format!("ci/{RIOT}");
    let pulls = format!("pulls/{RIOT}");
    for b in before {
        let a = row(&db, &b.key);
        if b.key == "repos" || b.key == ci {
            assert_eq!(a.fetched_at_ms, Some(T0 as i64 + 1000), "{}", b.key);
        } else if b.key == pulls {
            assert!(a.error.unwrap().contains("rate limited"));
            assert_eq!(a.fetched_at_ms, b.fetched_at_ms);
        } else {
            assert!(
                a.error.is_none() && a.fetched_at_ms == b.fetched_at_ms,
                "{}",
                b.key
            );
        }
    }
}

// ---- the loop ----

struct FixedClock(u64);

impl hub::stream::Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

#[test]
fn wait_until_honours_a_later_pause_and_never_goes_below_zero() {
    assert_eq!(wait_until(T0 + 60_000, T0), Duration::from_secs(60));
    assert_eq!(
        wait_until(T0 + 900_000, T0 + 1_000),
        Duration::from_millis(899_000)
    );
    assert_eq!(wait_until(T0, T0 + 5), Duration::ZERO);
}

#[tokio::test]
async fn the_loop_sweeps_at_once_and_stops_on_the_signal() {
    let (_gh, db, collector) = setup("collector_loop", Vec::new());
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(run_loop(collector, FixedClock(T0), rx));
    // The first sweep runs at once, not after an interval.
    for _ in 0..200 {
        if db.snapshot(SOURCE, "repos").unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(db.snapshot(SOURCE, "repos").unwrap().is_some());
    // It is now asleep for an interval; the signal ends it at once.
    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the loop stops")
        .unwrap();
}

#[tokio::test]
async fn the_loop_stops_when_the_signal_is_already_set_or_its_sender_is_gone() {
    let (_gh, db, collector) = setup("collector_loop_set", Vec::new());
    let (tx, rx) = tokio::sync::watch::channel(true);
    run_loop(collector, FixedClock(T0), rx).await;
    assert!(db.snapshot(SOURCE, "repos").unwrap().is_none());
    drop(tx);
    let (_gh, _db, collector) = setup("collector_loop_gone", Vec::new());
    let (tx, rx) = tokio::sync::watch::channel(false);
    drop(tx);
    tokio::time::timeout(
        Duration::from_secs(5),
        run_loop(collector, FixedClock(T0), rx),
    )
    .await
    .expect("the loop stops");
}

// ---- the deploy board (P1-05), over what the collector stored ----

#[tokio::test]
async fn the_board_row_for_the_fixture_service_matches_what_was_collected() {
    let (_, db, mut c) = setup("gh_board", riot());
    c.sweep(T0).await;
    let services = hub::config::Config::parse(
        "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n\n[[service]]\nname = \"riot-proxy\"\nrepo = \"NinjaGoldfinch/riot-proxy\"\ndeploy = { workflow = \"deploy.yml\", environments = [\"staging\", \"prod\"] }\n",
        "t.toml",
    )
    .unwrap()
    .services;
    hub::board::Deriver::new(db.clone(), services)
        .refresh(T0)
        .unwrap();
    let board = db
        .snapshot("board", "deploys/riot-proxy")
        .unwrap()
        .expect("a board row");
    let row: Value = serde_json::from_str(&board.body.unwrap()).unwrap();
    let staging = json(&db, &format!("deployments/{RIOT}/staging"));
    let prod = json(&db, &format!("deployments/{RIOT}/prod"));
    assert_eq!(row["service"], "riot-proxy");
    assert_eq!(row["latest_release"]["tag"], "v2.13.0");
    assert_eq!(row["latest_release"]["staging_smoke"], "success");
    assert_eq!(row["staging"]["version"], "v2.13.0");
    assert_eq!(row["staging"]["smoke"], "success");
    assert_eq!(row["staging"]["sha"], staging[0]["deployment"]["sha"]);
    assert_eq!(row["production"]["version"], "v2.12.0");
    assert_eq!(row["production"]["sha"], prod[0]["deployment"]["sha"]);
    assert_eq!(row["in_progress"], serde_json::json!([]));
    // Production runs v2.12.0 and the latest release passed staging.
    assert_eq!(row["behind"], true);
    // No contract poller ran: nothing to compare.
    assert_eq!(row["contract_version"], Value::Null);
    assert_eq!(row["mismatch"], false);
    // The row's time is the oldest of its GitHub inputs.
    assert_eq!(board.fetched_at_ms, Some(i64::try_from(T0).unwrap()));
}

// ---- P2-04: the older entries, for the rollback list ----

/// The `deployments/` bodies of a sweep over the fixtures, taken from a sweep
/// on `main` before `history/` existed. They must not change by a byte.
const STAGING_BODY: &str = r#"[{"deployment":{"id":9002,"sha":"466094e78b1ba08b4fe3e3c26cb10361317dbe2cb1df186de28487cd196b5d8f","git_ref":"v2.13.0","environment":"staging","created_at":"2026-12-09T03:20:00Z"},"status":{"state":"success","log_url":"https://github.com/NinjaGoldfinch/riot-proxy/actions/runs/7002/job/8002","created_at":"2026-12-09T03:25:00Z"},"job":{"id":8002,"name":"Deploy v2.13.0 to staging","version":"v2.13.0","deploy_step_ok":true,"completed":true}}]"#;
const PROD_BODY: &str = r#"[{"deployment":{"id":9000,"sha":"e5ed03709b462391ca2181517eb058eb065d5106a8710bb3e74aa15d99cf2c58","git_ref":"main","environment":"prod","created_at":"2026-11-21T04:00:00Z"},"status":{"state":"success","log_url":"https://github.com/NinjaGoldfinch/riot-proxy/actions/runs/7000/job/8000","created_at":"2026-11-21T04:05:00Z"},"job":{"id":8000,"name":"Deploy v2.12.0 to prod","version":"v2.12.0","deploy_step_ok":true,"completed":true}}]"#;

#[tokio::test]
async fn the_deployments_bodies_are_byte_identical_to_those_before_the_history() {
    let (_, db, mut c) = setup("gh_bytes", riot());
    c.sweep(T0).await;
    c.sweep(T0 + 60_000).await;
    let body = |env: &str| row(&db, &format!("deployments/{RIOT}/{env}")).body.unwrap();
    assert_eq!(body("staging"), STAGING_BODY);
    assert_eq!(body("prod"), PROD_BODY);
}

/// One entry of a generated deployments page.
struct Entry {
    id: u64,
    version: &'static str,
    state: &'static str,
    /// Whether the job's deploy step succeeded.
    step_ok: bool,
}

fn entry(id: u64, version: &'static str, state: &'static str) -> Entry {
    Entry {
        id,
        version,
        state,
        step_ok: true,
    }
}

/// A copy of the fixtures where each environment's deployments page, with its
/// statuses and jobs, is the one given. Job ids are 5000 plus the id.
fn long_dir(name: &str, pages: &[(&str, Vec<Entry>)]) -> std::path::PathBuf {
    let dir = common::test_dir(name).join("github");
    copy_dir(&fixtures_dir().join("github"), &dir);
    let base = dir.join("repos/NinjaGoldfinch/riot-proxy");
    for (env, entries) in pages {
        let page: Vec<Value> = entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "id": e.id,
                    "sha": "466094e78b1ba08b4fe3e3c26cb10361317dbe2cb1df186de28487cd196b5d8f",
                    "ref": e.version,
                    "environment": env,
                    "created_at": "2026-12-01T00:00:00Z",
                })
            })
            .collect();
        fs::write(
            base.join(format!("deployments/{env}.json")),
            Value::Array(page).to_string(),
        )
        .unwrap();
        for e in entries {
            let job = 5000 + e.id;
            fs::create_dir_all(base.join(format!("deployments/{}", e.id))).unwrap();
            fs::write(
                base.join(format!("deployments/{}/statuses.json", e.id)),
                serde_json::json!([{
                    "id": e.id * 10,
                    "state": e.state,
                    "log_url": format!("https://github.com/NinjaGoldfinch/riot-proxy/actions/runs/1/job/{job}"),
                    "created_at": "2026-12-01T00:05:00Z",
                }])
                .to_string(),
            )
            .unwrap();
            fs::write(
                base.join(format!("actions/jobs/{job}.json")),
                serde_json::json!({
                    "id": job,
                    "name": format!("Deploy {} to {env}", e.version),
                    "status": "completed",
                    "conclusion": "success",
                    "steps": [{
                        "name": "Run NinjaGoldfinch/ninja-actions/deploy@v1",
                        "status": "completed",
                        "conclusion": if e.step_ok { "success" } else { "failure" },
                        "number": 2,
                    }],
                })
                .to_string(),
            )
            .unwrap();
        }
    }
    dir
}

/// Staging: the live version, a repeat of it, a failed entry whose deploy
/// step failed, a version that is not a release tag, a version twice, then
/// more versions than five.
/// Prod: a short page that ends before five versions are known.
fn long_pages() -> Vec<(&'static str, Vec<Entry>)> {
    vec![
        (
            "staging",
            vec![
                entry(100, "v2.13.0", "success"),
                entry(101, "v2.13.0", "inactive"),
                Entry {
                    id: 102,
                    version: "v2.11.5",
                    state: "failure",
                    step_ok: false,
                },
                entry(103, "vnext", "inactive"),
                entry(104, "v2.11.0", "inactive"),
                entry(105, "v2.11.0", "inactive"),
                entry(106, "v2.10.0", "inactive"),
                entry(107, "v2.9.0", "inactive"),
                entry(108, "v2.8.0", "inactive"),
                entry(109, "v2.7.0", "inactive"),
                entry(110, "v2.6.0", "inactive"),
            ],
        ),
        (
            "prod",
            vec![
                entry(200, "v2.12.0", "success"),
                entry(201, "v2.11.0", "inactive"),
                entry(202, "v2.10.0", "inactive"),
            ],
        ),
    ]
}

fn long_setup(name: &str) -> (Counting, Db, GitHubCollector<Counting>) {
    let dir = long_dir(&format!("{name}_dir"), &long_pages());
    let db = Db::open(&common::test_dir(name).join("hub.sqlite3")).unwrap();
    let gh = Counting::over(FakeGitHub::with_dir(&dir));
    let c = GitHubCollector::new(gh.clone(), db.clone(), riot());
    (gh, db, c)
}

fn ids_of(body: &Value) -> Vec<u64> {
    body.as_array()
        .unwrap()
        .iter()
        .map(|v| v["deployment"]["id"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn older_entries_are_read_down_to_five_distinct_live_versions_and_no_further() {
    let (gh, db, mut c) = long_setup("gh_history_five");
    let report = c.sweep(T0).await;
    assert_eq!(report.outcome, SweepOutcome::Complete);
    // The deployments row still ends at the live entry.
    let deployments = json(&db, &format!("deployments/{RIOT}/staging"));
    assert_eq!(ids_of(&deployments), [100]);
    // The history starts with the same live view, then every entry read.
    let history = json(&db, &format!("history/{RIOT}/staging"));
    assert_eq!(history[0], deployments[0]);
    assert_eq!(
        ids_of(&history),
        [100, 101, 102, 103, 104, 105, 106, 107, 108]
    );
    // The entry for "vnext" is read, but its version is not a release tag.
    assert_eq!(history[3]["job"]["version"], "vnext");
    // v2.13.0, v2.11.0, v2.10.0, v2.9.0 and v2.8.0 are the five. The status of
    // the entry after the fifth is never asked.
    let log = gh.log();
    assert!(log.contains(&"status/108".to_string()));
    assert!(!log.contains(&"status/109".to_string()), "{log:?}");
    assert!(!log.contains(&"status/110".to_string()));
    // Only one list call for each environment.
    assert_eq!(
        log.iter().filter(|l| *l == "deployments/staging").count(),
        1
    );
    // A page that ends first: everything after the live entry is kept.
    let prod = json(&db, &format!("history/{RIOT}/prod"));
    assert_eq!(ids_of(&prod), [200, 201, 202]);
    assert_eq!(row(&db, &format!("history/{RIOT}/staging")).error, None);
}

#[tokio::test]
async fn every_deployments_and_statuses_call_comes_before_the_first_older_entry() {
    let (gh, _, mut c) = long_setup("gh_history_order");
    c.sweep(T0).await;
    let log = gh.log();
    let at = |l: &str| {
        log.iter()
            .position(|x| x == l)
            .unwrap_or_else(|| panic!("{l}"))
    };
    let first_older = ["status/101", "status/201"]
        .map(at)
        .into_iter()
        .min()
        .unwrap();
    let last_row_call = log
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            l.starts_with("deployments/")
                || l.starts_with("ref/")
                || ["status/100", "status/200", "job/5100", "job/5200"].contains(&l.as_str())
        })
        .map(|(i, _)| i)
        .max()
        .unwrap();
    assert!(last_row_call < first_older, "{log:?}");
}

#[tokio::test]
async fn settled_older_entries_cost_no_call_on_the_next_sweep() {
    let (gh, _, mut c) = long_setup("gh_history_settled");
    let first = c.sweep(T0).await;
    let seen = gh.log().len();
    let second = c.sweep(T0 + 60_000).await;
    let log = gh.log()[seen..].to_vec();
    // Only the two live entries, which are `success`, are asked again; their
    // jobs are cached.
    let statuses: Vec<&String> = log.iter().filter(|l| l.starts_with("status/")).collect();
    assert_eq!(statuses, ["status/100", "status/200"], "{log:?}");
    assert!(!log.iter().any(|l| l.starts_with("job/")), "{log:?}");
    assert!(second.calls < first.calls);
}

#[tokio::test]
async fn a_failure_on_an_older_entry_leaves_every_other_row_written_and_fresh() {
    let (gh, db, mut c) = long_setup("gh_history_fail");
    c.sweep(T0).await;
    let before = row(&db, &format!("history/{RIOT}/staging"));
    drop(c);
    // A new collector has no settled entries, so it asks for 103 again.
    let mut c = GitHubCollector::new(gh.clone(), db.clone(), riot());
    *gh.0.fail_label.lock().unwrap() = Some("status/103".into());
    let seen = gh.log().len();
    let report = c.sweep(T0 + 60_000).await;
    assert_eq!(report.outcome, SweepOutcome::Complete);
    for key in [
        format!("deployments/{RIOT}/staging"),
        format!("deployments/{RIOT}/prod"),
        format!("statuses/{RIOT}"),
    ] {
        let r = row(&db, &key);
        assert_eq!(r.fetched_at_ms, Some(T0 as i64 + 60_000), "{key}");
        assert!(r.error.is_none(), "{key}");
    }
    // The history of the first environment records the error and keeps its
    // old body and time.
    let after = row(&db, &format!("history/{RIOT}/staging"));
    assert!(after.error.unwrap().contains("502"));
    assert_eq!(after.body, before.body);
    assert_eq!(after.fetched_at_ms, before.fetched_at_ms);
    // The second environment's older entries are not asked and its row has no
    // error.
    let log = gh.log()[seen..].to_vec();
    assert!(!log.contains(&"status/201".to_string()), "{log:?}");
    let prod = row(&db, &format!("history/{RIOT}/prod"));
    assert!(prod.error.is_none());
    assert_eq!(prod.fetched_at_ms, Some(T0 as i64));
}

#[tokio::test]
async fn a_rate_limit_on_an_older_entry_stops_the_sweep_after_every_row_was_written() {
    let (gh, db, mut c) = long_setup("gh_history_limit");
    *gh.0.limit_label.lock().unwrap() = Some("status/103".into());
    let report = c.sweep(T0).await;
    assert_eq!(
        report.outcome,
        SweepOutcome::RateLimited {
            until_ms: T0 + 30_000
        }
    );
    for key in [
        format!("deployments/{RIOT}/staging"),
        format!("deployments/{RIOT}/prod"),
        format!("statuses/{RIOT}"),
    ] {
        let r = row(&db, &key);
        assert_eq!(r.fetched_at_ms, Some(T0 as i64), "{key}");
        assert!(r.error.is_none(), "{key}");
    }
    assert!(
        row(&db, &format!("history/{RIOT}/staging"))
            .error
            .unwrap()
            .contains("rate limited")
    );
    // Nothing is asked after it, and the second environment is not tried.
    assert_eq!(gh.log().last().map(String::as_str), Some("status/103"));
    assert!(
        db.snapshot(SOURCE, &format!("history/{RIOT}/prod"))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn history_rows_are_pruned_with_their_service_and_a_failed_deployments_row_leaves_them() {
    let (gh, db, mut c) = long_setup("gh_history_prune");
    c.sweep(T0).await;
    let before = row(&db, &format!("history/{RIOT}/staging"));
    drop(c);
    // A failed deployments row: its history row is not tried and not touched.
    let mut c = GitHubCollector::new(gh.clone(), db.clone(), riot());
    *gh.0.fail_label.lock().unwrap() = Some("deployments/staging".into());
    c.sweep(T0 + 60_000).await;
    let after = row(&db, &format!("history/{RIOT}/staging"));
    assert_eq!(after.body, before.body);
    assert_eq!(after.fetched_at_ms, before.fetched_at_ms);
    assert!(after.error.is_none());
    // A service no longer configured loses its history rows.
    *gh.0.fail_label.lock().unwrap() = None;
    let mut c = GitHubCollector::new(gh.clone(), db.clone(), vec![]);
    c.sweep(T0 + 120_000).await;
    assert!(!keys(&db).iter().any(|k| k.starts_with("history/")));
}

#[tokio::test]
async fn with_nothing_live_the_history_is_empty() {
    let (gh, db, mut c) = setup("gh_history_none", riot());
    gh.job_fails(Some(SourceError::Refused("HTTP 404 for job".into())));
    c.sweep(T0).await;
    assert_eq!(
        json(&db, &format!("history/{RIOT}/staging")),
        serde_json::json!([])
    );
}

#[tokio::test]
async fn main_builds_do_not_count_towards_the_five_versions() {
    let mains = [
        "v2.13.0-main.000000000001",
        "v2.13.0-main.000000000002",
        "v2.13.0-main.000000000003",
        "v2.13.0-main.000000000004",
        "v2.13.0-main.000000000005",
        "v2.13.0-main.000000000006",
    ];
    let mut staging = vec![entry(100, "v2.13.0", "success")];
    for (i, m) in mains.iter().enumerate() {
        staging.push(entry(101 + i as u64, m, "inactive"));
    }
    staging.push(entry(107, "v2.12.0", "inactive"));
    staging.push(entry(108, "v2.11.0", "inactive"));
    staging.push(entry(109, "v2.10.0", "inactive"));
    staging.push(entry(110, "v2.9.0", "inactive"));
    staging.push(entry(111, "v2.8.0", "inactive"));
    let prod = long_pages().into_iter().nth(1).unwrap();
    let dir = long_dir("gh_history_main_dir", &[("staging", staging), prod]);
    let db = Db::open(&common::test_dir("gh_history_main").join("hub.sqlite3")).unwrap();
    let gh = Counting::over(FakeGitHub::with_dir(&dir));
    let mut c = GitHubCollector::new(gh.clone(), db.clone(), riot());
    let report = c.sweep(T0).await;
    assert_eq!(report.outcome, SweepOutcome::Complete);
    let history = json(&db, &format!("history/{RIOT}/staging"));
    assert_eq!(ids_of(&history), (100..=110).collect::<Vec<u64>>());
    // The main-build views stay in the body.
    for (i, m) in mains.iter().enumerate() {
        assert_eq!(history[i + 1]["job"]["version"], *m);
    }
    for (i, v) in ["v2.12.0", "v2.11.0", "v2.10.0", "v2.9.0"]
        .iter()
        .enumerate()
    {
        assert_eq!(history[7 + i]["job"]["version"], *v);
    }
    let log = gh.log();
    for id in 101..=110 {
        for l in [format!("status/{id}"), format!("job/{}", 5000 + id)] {
            assert_eq!(log.iter().filter(|x| **x == l).count(), 1, "{l}: {log:?}");
        }
    }
    assert!(!log.contains(&"status/111".to_string()), "{log:?}");
    assert!(!log.contains(&"job/5111".to_string()), "{log:?}");
    assert_eq!(
        log.iter().filter(|l| *l == "deployments/staging").count(),
        1
    );
    assert_eq!(row(&db, &format!("history/{RIOT}/staging")).error, None);
}
