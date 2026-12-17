//! The traits for the outside systems and their fakes (P0-07).
//!
//! The fakes are reached through the traits only, with generic helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hub::registry::AdminUrl;
use hub::release_rules;
use hub::sources::SourceError;
use hub::sources::cloudflare::{Cloudflare, GraphqlRequest, parse_graphql_answer};
use hub::sources::fake::{
    Failure, FakeCloudflare, FakeContractService, FakeGitHub, FakeIngest, fixtures_dir,
};
use hub::sources::github::{
    CheckRun, CiState, Deployment, DeploymentState, DeploymentStatus, DeploymentView, FileAt,
    GitHub, Job, ReleaseReads, StatusState, Visibility, ci_state, job_id, job_version, live_entry,
    parse_check_runs, parse_compare, parse_deployment_statuses, parse_deployments,
    parse_file_contents, parse_job, parse_pulls, parse_ref_statuses, parse_release,
    parse_repositories, parse_tags, rate_limit,
};
use hub::sources::ingest::{
    AlertKind, HostStatus, Ingest, StatsAnswer, parse_host_alerts, parse_host_stats, parse_hosts,
};
use hub::sources::service::{
    ContractService, ContractTarget, parse_manifest, parse_metrics, parse_status,
};

const RIOT: &str = "NinjaGoldfinch/riot-proxy";
const ARCHIVED: &str = "NinjaGoldfinch/example-archived";

fn sha64(c: char) -> String {
    c.to_string().repeat(64)
}

fn sha40(c: char) -> String {
    c.to_string().repeat(40)
}

// ---- answers from fixtures, through the traits ----

async fn read_all_github<G: GitHub>(g: &G) {
    let repos = g.repos().await.unwrap();
    assert_eq!(repos.len(), 3);
    let by = |n: &str| repos.iter().find(|r| r.name == n).unwrap();
    assert_eq!(by("riot-proxy").visibility, Visibility::Public);
    assert_eq!(by("example-private").visibility, Visibility::Private);
    assert!(by("example-archived").archived);
    assert!(!by("riot-proxy").archived);
    assert_eq!(by("riot-proxy").default_branch, "main");
    assert_eq!(
        by("riot-proxy").pushed_at.as_deref(),
        Some("2026-12-10T08:30:00Z")
    );

    assert_eq!(g.ci_state(RIOT, "main").await.unwrap(), CiState::Passing);
    assert_eq!(g.ci_state(ARCHIVED, "main").await.unwrap(), CiState::None);

    let pulls = g.open_pulls(RIOT).await.unwrap();
    assert_eq!(pulls.len(), 2);
    assert!(pulls.iter().any(|p| p.draft));
    assert_eq!(pulls[0].author, "example-user");

    let release = g.latest_release(RIOT).await.unwrap().unwrap();
    assert_eq!(release.tag, "v2.13.0");
    assert!(!release.prerelease);
    assert_eq!(g.latest_release(ARCHIVED).await.unwrap(), None);

    let staging = g.deployments(RIOT, "staging").await.unwrap();
    assert_eq!(staging.len(), 2);
    assert!(staging.iter().all(|d| d.environment == "staging"));
    let prod = g.deployments(RIOT, "prod").await.unwrap();
    assert_eq!(prod.len(), 1);
    // A deploy started by hand has the branch as its ref: the version is in
    // the job's name.
    assert_eq!(prod[0].git_ref, "main");
    assert_eq!(prod[0].sha.len(), 64);

    let new = g.ref_statuses(RIOT, "v2.13.0").await.unwrap();
    assert_eq!(
        new.get("staging/smoke").unwrap().state,
        StatusState::Success
    );
    assert!(new.get("prod/deployed").is_none());
    let old = g.ref_statuses(RIOT, "v2.12.0").await.unwrap();
    assert_eq!(
        old.get("prod/deployed").unwrap().state,
        StatusState::Success
    );
    assert_eq!(old.sha, prod[0].sha);

    assert!(matches!(
        g.ci_state(RIOT, "nope").await,
        Err(SourceError::Refused(_))
    ));

    let status = g.deployment_status(RIOT, 9002).await.unwrap().unwrap();
    assert_eq!(status.state, DeploymentState::Success);
    assert_eq!(job_id(status.log_url.as_deref().unwrap()), Some(8002));
    let old = g.deployment_status(RIOT, 9001).await.unwrap().unwrap();
    assert_eq!(old.state, DeploymentState::Inactive);
    let on_prod = g.deployment_status(RIOT, 9000).await.unwrap().unwrap();
    assert_eq!(job_id(on_prod.log_url.as_deref().unwrap()), Some(8000));
    // A deployment with no statuses file has no status.
    assert_eq!(g.deployment_status(RIOT, 1).await.unwrap(), None);
    let job = g.job(RIOT, 8002).await.unwrap();
    assert_eq!(job.version.as_deref(), Some("v2.13.0"));
    assert!(job.deploy_step_ok && job.completed);
    assert_eq!(
        g.job(RIOT, 8001).await.unwrap().version.as_deref(),
        Some("v2.12.0")
    );
    assert_eq!(
        g.job(RIOT, 8000).await.unwrap().version.as_deref(),
        Some("v2.12.0")
    );
    assert!(matches!(g.job(RIOT, 1).await, Err(SourceError::Refused(_))));
    assert_eq!(
        g.ci_state("NinjaGoldfinch/example-private", "main")
            .await
            .unwrap(),
        CiState::Failing
    );
    assert!(
        g.open_pulls("NinjaGoldfinch/example-private")
            .await
            .unwrap()
            .is_empty()
    );
}

fn target() -> ContractTarget {
    ContractTarget::new(
        "riot-proxy".into(),
        AdminUrl::parse("http://riot-proxy:9000/admin/v1").unwrap(),
        None,
    )
}

async fn read_all_service<S: ContractService>(s: &S) {
    let url = &target();
    let manifest = s.manifest(url).await.unwrap();
    let status = s.status(url).await.unwrap();
    let metrics = s.metrics(url).await.unwrap();
    let dir = fixtures_dir().join("contract");
    let read = |f: &str| fs::read(dir.join(f)).unwrap();
    assert_eq!(manifest, parse_manifest(&read("manifest.json")).unwrap());
    assert_eq!(status, parse_status(&read("status.json")).unwrap());
    assert_eq!(metrics, parse_metrics(&read("metrics.json")).unwrap());
}

async fn read_all_ingest<I: Ingest>(i: &I) {
    let hosts = i.hosts().await.unwrap();
    let status = |n: &str| hosts.iter().find(|h| h.name == n).unwrap().status;
    assert_eq!(status("ngf-prod-syd1"), HostStatus::Reporting);
    assert_eq!(status("ngf-staging-syd1"), HostStatus::Silent);
    assert_eq!(status("ngf-spare-syd1"), HostStatus::Unknown);
    let silent = hosts.iter().find(|h| h.name == "ngf-staging-syd1").unwrap();
    assert!(silent.silent_since_ms.is_some());

    let StatsAnswer::Sample(prod) = i.host_stats("ngf-prod-syd1").await.unwrap() else {
        panic!("a sample")
    };
    assert_eq!(prod.host, "ngf-prod-syd1");
    assert_eq!(prod.cores, Some(4));
    assert_eq!(prod.cpu_percent, Some(12.5));
    let mem = &prod.memory;
    assert_eq!(mem.total, Some(8_589_934_592));
    assert_eq!(
        mem.total.unwrap(),
        mem.used.unwrap() + mem.available.unwrap()
    );
    assert_eq!(prod.disks[0].mount, "/");
    assert_eq!(prod.disks[0].available, Some(55_834_574_848));
    assert_eq!(prod.disks[0].used_percent, Some(35.0));
    assert_eq!(prod.services.len(), 2);
    assert!(prod.services[0].running);
    assert_eq!(prod.services[0].mem_current_bytes, Some(104_857_600));
    assert_eq!(prod.services[1].cpu_percent, None);
    let StatsAnswer::Sample(staging) = i.host_stats("ngf-staging-syd1").await.unwrap() else {
        panic!("a sample")
    };
    assert_eq!(staging.host, "ngf-staging-syd1");
    assert!(!staging.services[0].running);
    // No directory for the host: ingest would answer 404.
    assert_eq!(
        i.host_stats("nope").await.unwrap(),
        StatsAnswer::UnknownHost
    );
    // A configured host that has never reported: ingest would answer 503.
    assert_eq!(
        i.host_stats("ngf-spare-syd1").await.unwrap(),
        StatsAnswer::NoSamplesYet
    );

    let alerts = i.host_alerts("ngf-prod-syd1").await.unwrap();
    assert_eq!(alerts.len(), 2);
    assert_eq!(alerts[0].kind, AlertKind::Resolved);
    assert_eq!(alerts[1].kind, AlertKind::Firing);
    assert_eq!(alerts[1].value, Some(91.5));
    assert_eq!(alerts[1].held_secs, 300);
    assert!(i.host_alerts("ngf-staging-syd1").await.unwrap().is_empty());
}

fn analytics_request() -> GraphqlRequest {
    let path = fixtures_dir().join("cloudflare/analytics_request.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

async fn read_all_cloudflare<C: Cloudflare>(c: &C) {
    let request = analytics_request();
    for dataset in [
        "r2StorageAdaptiveGroups",
        "r2OperationsAdaptiveGroups",
        "httpRequests1hGroups",
    ] {
        assert!(request.query.contains(dataset), "{dataset}");
    }
    let answer = c.analytics(&request).await.unwrap();
    assert_eq!(answer.rows("r2StorageAdaptiveGroups").len(), 1);
    assert_eq!(answer.rows("r2OperationsAdaptiveGroups").len(), 2);
    assert_eq!(answer.rows("httpRequests1hGroups").len(), 1);
    assert!(answer.rows("nothing").is_empty());
}

#[tokio::test]
async fn github_fake_answers_from_its_fixtures() {
    read_all_github(&FakeGitHub::from_fixtures()).await;
}

#[tokio::test]
async fn contract_fake_answers_what_fixtures_contract_holds() {
    read_all_service(&FakeContractService::from_fixtures()).await;
}

#[tokio::test]
async fn ingest_fake_answers_from_its_fixtures() {
    read_all_ingest(&FakeIngest::from_fixtures()).await;
}

#[tokio::test]
async fn cloudflare_fake_answers_one_request_carrying_three_datasets() {
    let fake = FakeCloudflare::from_fixtures();
    read_all_cloudflare(&fake).await;
    let requests = fake.requests();
    assert_eq!(requests.len(), 1, "one request carried all the datasets");
    assert_eq!(requests[0], analytics_request());
    assert_eq!(requests[0].variables["accountTag"], "<ACCOUNT_ID>");
}

#[tokio::test]
async fn a_fake_over_another_directory_reads_that_directory() {
    let empty = FakeGitHub::with_dir(std::env::temp_dir().join("no-such-fixtures-dir"));
    assert!(matches!(empty.repos().await, Err(SourceError::Refused(_))));
    assert_eq!(empty.latest_release(RIOT).await.unwrap(), None);
    assert!(matches!(
        FakeGitHub::from_fixtures().open_pulls("../etc").await,
        Err(SourceError::Refused(_))
    ));
}

// ---- failures ----

const FAILURES: [Failure; 4] = [
    Failure::Unavailable,
    Failure::RateLimited(Some(Duration::from_secs(60))),
    Failure::RateLimited(None),
    Failure::Malformed,
];

fn expect(failure: Failure, err: SourceError) {
    match (failure, err) {
        (Failure::Unavailable, SourceError::Unavailable(_)) => {}
        (Failure::RateLimited(want), SourceError::RateLimited { retry_after }) => {
            assert_eq!(want, retry_after);
        }
        (Failure::Malformed, SourceError::Malformed(_)) => {}
        (f, e) => panic!("{f:?} gave {e:?}"),
    }
}

#[tokio::test]
async fn the_github_fake_fails_in_each_way_and_recovers() {
    let g = FakeGitHub::from_fixtures();
    let before = g.repos().await.unwrap();
    for f in FAILURES {
        g.set_failure(Some(f));
        expect(f, g.repos().await.unwrap_err());
        expect(f, g.ci_state(RIOT, "main").await.unwrap_err());
        expect(f, g.open_pulls(RIOT).await.unwrap_err());
        expect(f, g.deployments(RIOT, "prod").await.unwrap_err());
        expect(f, g.ref_statuses(RIOT, "v2.12.0").await.unwrap_err());
        expect(f, g.job(RIOT, 8002).await.unwrap_err());
        expect(f, g.tags(RIOT).await.unwrap_err());
        expect(f, g.compare(RIOT, "main", &sha64('a')).await.unwrap_err());
        expect(f, g.check_runs(RIOT, &sha64('a')).await.unwrap_err());
        expect(
            f,
            g.file_at(RIOT, "Cargo.toml", &sha64('a'))
                .await
                .unwrap_err(),
        );
        // The failure stays until it is cleared.
        expect(f, g.repos().await.unwrap_err());
        if f == Failure::Malformed {
            expect(f, g.latest_release(RIOT).await.unwrap_err());
        }
        g.set_failure(None);
        assert_eq!(g.repos().await.unwrap(), before);
    }
    read_all_github(&g).await;
}

#[tokio::test]
async fn the_contract_fake_fails_in_each_way_and_recovers() {
    let s = FakeContractService::from_fixtures();
    for f in FAILURES {
        s.set_failure(Some(f));
        expect(f, s.manifest(&target()).await.unwrap_err());
        expect(f, s.status(&target()).await.unwrap_err());
        expect(f, s.metrics(&target()).await.unwrap_err());
        s.set_failure(None);
        read_all_service(&s).await;
    }
}

#[tokio::test]
async fn the_ingest_fake_fails_in_each_way_and_recovers() {
    let i = FakeIngest::from_fixtures();
    for f in FAILURES {
        i.set_failure(Some(f));
        expect(f, i.hosts().await.unwrap_err());
        expect(f, i.host_stats("ngf-prod-syd1").await.unwrap_err());
        expect(f, i.host_alerts("ngf-prod-syd1").await.unwrap_err());
        i.set_failure(None);
        read_all_ingest(&i).await;
    }
}

#[tokio::test]
async fn the_cloudflare_fake_fails_in_each_way_and_recovers() {
    let c = FakeCloudflare::from_fixtures();
    let request = analytics_request();
    for f in FAILURES {
        c.set_failure(Some(f));
        expect(f, c.analytics(&request).await.unwrap_err());
        c.set_failure(None);
        assert!(c.analytics(&request).await.is_ok());
    }
    assert_eq!(c.requests().len(), FAILURES.len() * 2);
}

// ---- parse functions ----

const SECRET: &str = "SECRET-VALUE-1234";

fn planted(shape: &str) -> Vec<u8> {
    // Valid JSON of the wrong type for every parse function, with a value that
    // an echoing error message would repeat.
    format!("{{\"{shape}\": \"{SECRET}\", \"x\": \"{SECRET}\"").into_bytes()
}

fn wrong_type() -> Vec<u8> {
    format!("\"{SECRET}\"").into_bytes()
}

#[test]
fn every_parse_function_maps_a_broken_body_to_malformed_without_echoing_it() {
    let results: Vec<Result<(), SourceError>> = vec![
        parse_repositories(&planted("repositories")).map(drop),
        parse_check_runs(&planted("check_runs")).map(drop),
        parse_pulls(&planted("a")).map(drop),
        parse_release(&planted("tag_name")).map(drop),
        parse_deployments(&planted("a")).map(drop),
        parse_ref_statuses(&planted("sha")).map(drop),
        parse_deployment_statuses(&planted("a")).map(drop),
        parse_job(&planted("id")).map(drop),
        parse_manifest(&planted("a")).map(drop),
        parse_status(&planted("a")).map(drop),
        parse_metrics(&planted("a")).map(drop),
        parse_hosts(&planted("hosts")).map(drop),
        parse_host_stats(&planted("host")).map(drop),
        parse_host_alerts(&planted("events")).map(drop),
        parse_graphql_answer(&planted("data")).map(drop),
        parse_tags(&planted("a")).map(drop),
        parse_tags(&wrong_type()).map(drop),
        parse_compare(&planted("status")).map(drop),
        parse_compare(&wrong_type()).map(drop),
        parse_repositories(&wrong_type()).map(drop),
        parse_pulls(&wrong_type()).map(drop),
        parse_release(&wrong_type()).map(drop),
        parse_deployment_statuses(&wrong_type()).map(drop),
        parse_job(&wrong_type()).map(drop),
        parse_hosts(&wrong_type()).map(drop),
        parse_host_stats(&wrong_type()).map(drop),
        parse_manifest(&wrong_type()).map(drop),
        parse_graphql_answer(&wrong_type()).map(drop),
        parse_graphql_answer(b"").map(drop),
        parse_file_contents(&planted("type")).map(drop),
        parse_file_contents(&wrong_type()).map(drop),
        parse_file_contents(b"").map(drop),
    ];
    for r in results {
        let err = r.unwrap_err();
        assert!(matches!(err, SourceError::Malformed(_)), "{err:?}");
        let text = format!("{err} {err:?}");
        assert!(!text.contains(SECRET), "{text}");
        assert!(!text.contains("tag_name"), "{text}");
    }
}

#[test]
fn a_missing_field_is_malformed_and_names_no_value() {
    let err = parse_pulls(format!("[{{\"number\": \"{SECRET}\"}}]").as_bytes()).unwrap_err();
    assert!(matches!(&err, SourceError::Malformed(m) if !m.contains(SECRET)));
}

#[test]
fn unknown_values_from_github_do_not_make_the_answer_malformed() {
    let repos = br#"{"repositories":[{"full_name":"o/a","name":"a","visibility":"hidden","default_branch":"main"},
        {"full_name":"o/b","name":"b","private":true,"default_branch":"main"}]}"#;
    let repos = parse_repositories(repos).unwrap();
    assert_eq!(repos[0].visibility, Visibility::Other);
    assert_eq!(repos[1].visibility, Visibility::Private);
    assert_eq!(repos[0].pushed_at, None);

    let body = format!(
        r#"{{"sha":"{}","statuses":[{{"context":"a","state":"flaky"}},{{"context":"b","state":"pending"}}]}}"#,
        sha40('a')
    );
    let s = parse_ref_statuses(body.as_bytes()).unwrap();
    assert_eq!(s.get("a").unwrap().state, StatusState::Other);
    assert_eq!(s.get("b").unwrap().state, StatusState::Pending);
}

#[test]
fn an_unknown_deployment_state_is_other_and_not_malformed() {
    let body =
        br#"[{"state":"in_progress","target_url":"https://x.example/a/job/5","created_at":"t"},
        {"state":"queued","log_url":"","target_url":"https://x.example/b/job/6"},
        {"state":"something_new","log_url":"https://x.example/c/job/7"}]"#;
    let s = parse_deployment_statuses(body).unwrap();
    assert_eq!(s[0].state, DeploymentState::InProgress);
    // `log_url` falls back to `target_url`, also when it is empty.
    assert_eq!(s[0].log_url.as_deref(), Some("https://x.example/a/job/5"));
    assert_eq!(s[1].state, DeploymentState::Queued);
    assert_eq!(s[1].log_url.as_deref(), Some("https://x.example/b/job/6"));
    assert_eq!(s[2].state, DeploymentState::Other);
    assert_eq!(s[2].created_at, "");
}

#[test]
fn a_job_has_its_version_its_deploy_step_and_whether_it_finished() {
    let job = |name: &str, status: &str, conclusion: &str| {
        parse_job(
            format!(
                r#"{{"id":5,"name":"{name}","status":"{status}","steps":[
                {{"name":"Run NinjaGoldfinch/ninja-actions/deploy@v1","conclusion":"{conclusion}"}}]}}"#
            )
            .as_bytes(),
        )
        .unwrap()
    };
    let ok = job("Deploy v2.13.0 to staging", "completed", "success");
    assert_eq!(ok.version.as_deref(), Some("v2.13.0"));
    assert!(ok.deploy_step_ok && ok.completed);
    let failed = job("Deploy v2.13.0 to staging", "in_progress", "failure");
    assert!(!failed.deploy_step_ok && !failed.completed);
    // No step at all.
    let bare = parse_job(br#"{"id":6,"name":"build"}"#).unwrap();
    assert_eq!(bare.version, None);
    assert!(!bare.deploy_step_ok && !bare.completed);
}

#[test]
fn the_version_is_found_anywhere_in_a_job_name() {
    for (name, want) in [
        ("Deploy v2.13.0 to staging", Some("v2.13.0")),
        // A called workflow's job carries its caller's name first.
        ("staging / Deploy v2.13.0 to staging", Some("v2.13.0")),
        ("Deploy v2.13.0 to", Some("v2.13.0")),
        ("Deploy v1.0.0-rc.1 to prod", Some("v1.0.0-rc.1")),
        (
            "Deploy v0.5.0-main.0123456789ab to staging (main)",
            Some("v0.5.0-main.0123456789ab"),
        ),
        ("Deploy main to staging", None),
        ("Deploy v to staging", None),
        ("Deploy v2.13.0", None),
        ("Deploy v2.13.0 on staging", None),
        ("build", None),
        ("", None),
        // The first match that fits wins.
        ("Deploy vX on a, Deploy v2.0.0 to b", Some("v2.0.0")),
    ] {
        assert_eq!(job_version(name).as_deref(), want, "{name:?}");
    }
}

#[test]
fn a_job_id_is_digits_after_job() {
    for (url, want) in [
        ("https://github.com/o/r/actions/runs/7/job/8002", Some(8002)),
        (
            "https://github.com/o/r/actions/runs/7/job/8002?pr=1",
            Some(8002),
        ),
        (
            "https://github.com/o/r/actions/runs/7/job/8002#step:2",
            Some(8002),
        ),
        ("https://github.com/o/r/actions/runs/7", None),
        ("https://github.com/o/r/actions/runs/7/job/", None),
        ("https://github.com/o/r/actions/runs/7/job/abc", None),
        ("https://github.com/o/r/actions/runs/7/job/12ab", None),
        ("https://github.com/o/r/actions/runs/7/job/-3", None),
        (
            "https://github.com/o/r/actions/runs/7/job/99999999999999999999999",
            None,
        ),
        ("", None),
    ] {
        assert_eq!(job_id(url), want, "{url:?}");
    }
}

fn view(
    id: u64,
    state: Option<DeploymentState>,
    version: Option<&str>,
    deploy_step_ok: bool,
) -> DeploymentView {
    DeploymentView {
        deployment: Deployment {
            id,
            sha: sha64('a'),
            git_ref: "main".into(),
            environment: "staging".into(),
            created_at: "t".into(),
        },
        status: state.map(|state| DeploymentStatus {
            state,
            log_url: None,
            created_at: "t".into(),
        }),
        job: Some(Job {
            id,
            name: "n".into(),
            version: version.map(str::to_string),
            deploy_step_ok,
            completed: true,
        }),
    }
}

#[test]
fn live_entry_follows_ngf_deploy() {
    use DeploymentState::*;
    assert_eq!(live_entry(&[]), None);
    // The newest success or inactive entry with a version is live.
    assert_eq!(
        live_entry(&[
            view(3, Some(Success), Some("v3"), true),
            view(2, Some(Inactive), Some("v2"), true)
        ]),
        Some(0)
    );
    assert_eq!(
        live_entry(&[
            view(3, Some(Inactive), Some("v3"), false),
            view(2, Some(Success), Some("v2"), true)
        ]),
        Some(0)
    );
    // A failure counts only when the deploy step succeeded.
    assert_eq!(
        live_entry(&[view(3, Some(Failure), Some("v3"), true)]),
        Some(0)
    );
    assert_eq!(
        live_entry(&[view(3, Some(Error), Some("v3"), true)]),
        Some(0)
    );
    assert_eq!(
        live_entry(&[
            view(3, Some(Failure), Some("v3"), false),
            view(2, Some(Success), Some("v2"), true)
        ]),
        Some(1)
    );
    assert_eq!(live_entry(&[view(3, Some(Error), Some("v3"), false)]), None);
    // No version, no status or a state still moving: skipped.
    assert_eq!(
        live_entry(&[
            view(3, Some(Success), None, true),
            view(2, Some(Success), Some("v2"), true)
        ]),
        Some(1)
    );
    assert_eq!(live_entry(&[view(3, None, Some("v3"), true)]), None);
    for moving in [Queued, Pending, InProgress, Waiting, Other] {
        assert_eq!(
            live_entry(&[view(3, Some(moving), Some("v3"), true)]),
            None,
            "{moving:?}"
        );
    }
    // No job: no version.
    let mut no_job = view(3, Some(Success), Some("v3"), true);
    no_job.job = None;
    assert_eq!(live_entry(&[no_job]), None);
}

#[test]
fn commit_ids_of_40_and_64_characters_both_parse() {
    for sha in [sha40('b'), sha64('c')] {
        let dep = format!(
            r#"[{{"id":1,"sha":"{sha}","ref":"main","environment":"prod","created_at":"2026-12-01T00:00:00Z"}}]"#
        );
        assert_eq!(parse_deployments(dep.as_bytes()).unwrap()[0].sha, sha);
        let st = format!(r#"{{"sha":"{sha}","statuses":[]}}"#);
        assert_eq!(parse_ref_statuses(st.as_bytes()).unwrap().sha, sha);
    }
}

fn run(status: &str, conclusion: Option<&str>) -> CheckRun {
    CheckRun {
        name: "c".into(),
        status: status.into(),
        conclusion: conclusion.map(str::to_string),
    }
}

#[test]
fn ci_state_folds_runs() {
    let done = |c| run("completed", Some(c));
    assert_eq!(ci_state(&[]), CiState::None);
    assert_eq!(ci_state(&[done("success")]), CiState::Passing);
    assert_eq!(
        ci_state(&[done("success"), done("neutral"), done("skipped")]),
        CiState::Passing
    );
    for bad in [
        "failure",
        "timed_out",
        "cancelled",
        "action_required",
        "startup_failure",
        "stale",
        "something_new",
    ] {
        assert_eq!(
            ci_state(&[done("success"), done(bad)]),
            CiState::Failing,
            "{bad}"
        );
    }
    assert_eq!(ci_state(&[run("completed", None)]), CiState::Failing);
    for pending in [
        "queued",
        "in_progress",
        "waiting",
        "requested",
        "pending",
        "something_new",
    ] {
        assert_eq!(
            ci_state(&[done("success"), run(pending, None)]),
            CiState::Pending,
            "{pending}"
        );
        assert_eq!(
            ci_state(&[done("failure"), run(pending, None)]),
            CiState::Pending,
            "{pending}"
        );
    }
}

#[test]
fn ci_state_joins_pages_before_it_folds() {
    let page = |c: &str| {
        parse_check_runs(
            format!(r#"{{"check_runs":[{{"name":"n","status":"completed","conclusion":"{c}"}}]}}"#)
                .as_bytes(),
        )
        .unwrap()
    };
    let mut runs = page("success");
    assert_eq!(ci_state(&runs), CiState::Passing);
    runs.extend(page("failure"));
    assert_eq!(ci_state(&runs), CiState::Failing);
}

#[test]
fn graphql_errors_are_refused_with_the_codes_and_not_the_messages() {
    let body = format!(
        r#"{{"data":null,"errors":[{{"message":"{SECRET}","extensions":{{"code":"authz"}}}}]}}"#
    );
    match parse_graphql_answer(body.as_bytes()).unwrap_err() {
        SourceError::Refused(m) => {
            assert!(m.contains("authz") && m.contains('1'), "{m}");
            assert!(!m.contains(SECRET));
        }
        e => panic!("{e:?}"),
    }
    assert!(matches!(
        parse_graphql_answer(br#"{"data":null}"#),
        Err(SourceError::Malformed(_))
    ));
    assert!(matches!(
        parse_graphql_answer(b"{}"),
        Err(SourceError::Malformed(_))
    ));
    assert!(parse_graphql_answer(br#"{"data":{},"errors":[]}"#).is_ok());
}

#[test]
fn ingest_unknown_status_is_malformed() {
    assert!(matches!(
        parse_hosts(br#"{"hosts":[{"name":"h","status":"lost"}]}"#),
        Err(SourceError::Malformed(_))
    ));
    assert!(parse_hosts(br#"{"hosts":[{"name":"h","status":"unknown"}]}"#).is_ok());
}

fn stats_body(host: &str) -> Vec<u8> {
    format!(r#"{{"timestamp":1,"host":{host},"services":[],"received_at":2}}"#).into_bytes()
}

#[test]
fn ingest_host_as_a_plain_string_is_malformed() {
    assert!(matches!(
        parse_host_stats(&stats_body(r#""ngf-prod-syd1""#)),
        Err(SourceError::Malformed(_))
    ));
}

#[test]
fn ingest_disk_with_null_numbers_parses() {
    let host = r#"{"name":"h","cpu_percent":null,"cores":null,"mem_total_bytes":null,
        "mem_used_bytes":null,"mem_available_bytes":null,
        "disks":[{"mount":"/data","total_bytes":null,"used_bytes":null,
        "avail_bytes":null,"used_percent":null}]}"#;
    let stats = parse_host_stats(&stats_body(host)).unwrap();
    let d = &stats.disks[0];
    assert_eq!(d.mount, "/data");
    assert_eq!(
        (d.total, d.used, d.available, d.used_percent),
        (None, None, None, None)
    );
    assert_eq!(stats.memory.total, None);
}

// ---- rate limits ----

fn wait(secs: Option<u64>) -> Option<SourceError> {
    Some(SourceError::RateLimited {
        retry_after: secs.map(Duration::from_secs),
    })
}

#[test]
fn rate_limit_follows_githubs_rules() {
    // A 429 is always a rate limit.
    assert_eq!(rate_limit(429, None, None, None, 1000), wait(None));
    assert_eq!(
        rate_limit(429, Some("30"), None, None, 1000),
        wait(Some(30))
    );
    // A 403 is one only with retry-after or no calls remaining.
    assert_eq!(
        rate_limit(403, Some("30"), None, None, 1000),
        wait(Some(30))
    );
    assert_eq!(
        rate_limit(403, None, Some("0"), Some("1090"), 1000),
        wait(Some(90))
    );
    assert_eq!(rate_limit(403, None, None, None, 1000), None);
    assert_eq!(rate_limit(403, None, Some("12"), Some("1090"), 1000), None);
    // retry-after wins over the reset time.
    assert_eq!(
        rate_limit(403, Some("5"), Some("0"), Some("1090"), 1000),
        wait(Some(5))
    );
    // A reset time in the past gives zero.
    assert_eq!(
        rate_limit(403, None, Some("0"), Some("900"), 1000),
        wait(Some(0))
    );
    // A header that does not parse is absent.
    assert_eq!(rate_limit(403, Some("soon"), None, None, 1000), None);
    assert_eq!(
        rate_limit(429, Some("soon"), Some("0"), Some("1090"), 1000),
        wait(Some(90))
    );
    assert_eq!(
        rate_limit(403, None, Some("0"), Some("later"), 1000),
        wait(None)
    );
    assert_eq!(rate_limit(429, Some("-1"), None, None, 1000), wait(None));
    // Other statuses are not rate limits, and nothing panics.
    assert_eq!(rate_limit(200, Some("5"), Some("0"), None, 0), None);
    assert_eq!(rate_limit(500, None, None, None, 0), None);
    assert!(rate_limit(403, None, Some("0"), Some("18446744073709551615"), 0).is_some());
}

// ---- how the fakes are kept apart ----

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

// ---- the follow's reads (P3-04) ----

#[tokio::test]
async fn the_fake_reads_the_run_lists_and_the_release_assets() {
    let g = FakeGitHub::from_fixtures();
    let runs = |sha: String| {
        let g = &g;
        async move { g.workflow_runs(RIOT, "release.yml", &sha).await.unwrap() }
    };
    assert!(runs("a".repeat(40)).await.is_empty());
    let q = runs("b".repeat(40)).await;
    assert_eq!(
        (q[0].status.as_str(), q[0].conclusion.clone()),
        ("queued", None)
    );
    assert_eq!(runs("c".repeat(40)).await[0].status, "in_progress");
    let ok = runs("d".repeat(40)).await;
    assert_eq!(ok[0].conclusion.as_deref(), Some("success"));
    assert_eq!(ok[0].event, "push");
    assert_eq!(ok[0].head_branch.as_deref(), Some("v2.14.0"));
    assert_eq!(
        runs("e".repeat(40)).await[0].conclusion.as_deref(),
        Some("failure")
    );
    let other = runs("f".repeat(40)).await;
    assert_eq!(other.len(), 2);
    assert_eq!(other[0].head_branch.as_deref(), Some("main"));
    assert_eq!(other[1].event, "workflow_dispatch");
    assert_eq!(runs("1".repeat(40)).await.len(), 2);
    assert_eq!(runs("2".repeat(64)).await[0].head_sha, "2".repeat(64));
    // A commit with no file is an empty list; a short id or a bad workflow is refused.
    assert!(runs("9".repeat(40)).await.is_empty());
    assert!(g.workflow_runs(RIOT, "release.yml", "abc").await.is_err());
    assert!(
        g.workflow_runs(RIOT, "../x.yml", &"a".repeat(40))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_fake_reads_a_release_with_its_assets() {
    let g = FakeGitHub::from_fixtures();
    let r = g.release_by_tag(RIOT, "v2.14.0").await.unwrap().unwrap();
    assert!(!r.draft);
    assert_eq!(
        r.assets,
        [
            "riot-proxy-linux-amd64",
            "riot-proxy-linux-arm64",
            "sha256sums"
        ]
    );
    assert!(!r.assets_cut);
    let d = g
        .release_by_tag(RIOT, "v2.14.0-draft")
        .await
        .unwrap()
        .unwrap();
    assert!(d.draft);
    let b = g
        .release_by_tag(RIOT, "v2.14.0-bare")
        .await
        .unwrap()
        .unwrap();
    assert!(b.assets.is_empty());
    // A release read before P3-04 has no assets key: no files.
    let old = g.release_by_tag(RIOT, "v2.13.0").await.unwrap().unwrap();
    assert!(old.assets.is_empty());
}

/// The fixtures the tests above read. Add a file here when a test reads it.
const FIXTURES_READ: &[&str] = &[
    "cloudflare/analytics.json",
    "cloudflare/analytics_request.json",
    "cloudflare/budget.json",
    "cloudflare/r2_answer.json",
    "cloudflare/r2_request.json",
    "cloudflare/rate_limited.json",
    "cloudflare/zones_answer.json",
    "cloudflare/zones_request.json",
    "github/app/installations/bump-token.json",
    "github/app/installations/contents-token.json",
    "github/app/installations/dispatch-token.json",
    "github/installation/repositories.json",
    "github/repos/NinjaGoldfinch/example-archived/commits/main/check-runs.json",
    "github/repos/NinjaGoldfinch/example-archived/pulls.json",
    "github/repos/NinjaGoldfinch/example-private/commits/main/check-runs.json",
    "github/repos/NinjaGoldfinch/example-private/pulls.json",
    "github/repos/NinjaGoldfinch/kage-recorder/contents/c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3/package.json.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/jobs/8000.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/jobs/8001.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/jobs/8002.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/runs/7000.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/runs/7000/jobs.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/runs/7000/pending_deployments.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/deploy.yml/dispatches.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/1111111111111111111111111111111111111111.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/2222222222222222222222222222222222222222222222222222222222222222.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/cccccccccccccccccccccccccccccccccccccccc.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/dddddddddddddddddddddddddddddddddddddddd.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.json",
    "github/repos/NinjaGoldfinch/riot-proxy/actions/workflows/release.yml/runs/ffffffffffffffffffffffffffffffffffffffff.json",
    "github/repos/NinjaGoldfinch/riot-proxy/branches/main.json",
    "github/repos/NinjaGoldfinch/riot-proxy/check-runs/8100/annotations.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits-since/v2.13.0...a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits/a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1/check-runs.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits/a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1/status.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits/b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2/check-runs.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits/b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2/status.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits/main/check-runs.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits/v2.12.0/status.json",
    "github/repos/NinjaGoldfinch/riot-proxy/commits/v2.13.0/status.json",
    "github/repos/NinjaGoldfinch/riot-proxy/compare/main...a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.json",
    "github/repos/NinjaGoldfinch/riot-proxy/compare/main...b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2.json",
    "github/repos/NinjaGoldfinch/riot-proxy/contents/a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1/Cargo.toml.json",
    "github/repos/NinjaGoldfinch/riot-proxy/contents/a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1/big/Cargo.toml.json",
    "github/repos/NinjaGoldfinch/riot-proxy/contents/b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2/Cargo.toml.json",
    "github/repos/NinjaGoldfinch/riot-proxy/deployments/9000/statuses.json",
    "github/repos/NinjaGoldfinch/riot-proxy/deployments/9001/statuses.json",
    "github/repos/NinjaGoldfinch/riot-proxy/deployments/9002/statuses.json",
    "github/repos/NinjaGoldfinch/riot-proxy/deployments/prod.json",
    "github/repos/NinjaGoldfinch/riot-proxy/deployments/staging.json",
    "github/repos/NinjaGoldfinch/riot-proxy/git/commits/a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.json",
    "github/repos/NinjaGoldfinch/riot-proxy/git/ref/heads/release-bump/v0.2.0.json",
    "github/repos/NinjaGoldfinch/riot-proxy/git/ref/tags/v2.13.0.json",
    "github/repos/NinjaGoldfinch/riot-proxy/git/refs/created.json",
    "github/repos/NinjaGoldfinch/riot-proxy/git/refs/exists.json",
    "github/repos/NinjaGoldfinch/riot-proxy/git/tags/created-unverified.json",
    "github/repos/NinjaGoldfinch/riot-proxy/git/tags/created-verified.json",
    "github/repos/NinjaGoldfinch/riot-proxy/pulls.json",
    "github/repos/NinjaGoldfinch/riot-proxy/pulls/7.json",
    "github/repos/NinjaGoldfinch/riot-proxy/pulls/8.json",
    "github/repos/NinjaGoldfinch/riot-proxy/pulls/9.json",
    "github/repos/NinjaGoldfinch/riot-proxy/releases/latest.json",
    "github/repos/NinjaGoldfinch/riot-proxy/releases/tags/v2.13.0.json",
    "github/repos/NinjaGoldfinch/riot-proxy/releases/tags/v2.14.0-bare.json",
    "github/repos/NinjaGoldfinch/riot-proxy/releases/tags/v2.14.0-draft.json",
    "github/repos/NinjaGoldfinch/riot-proxy/releases/tags/v2.14.0.json",
    "github/repos/NinjaGoldfinch/riot-proxy/repo.json",
    "github/repos/NinjaGoldfinch/riot-proxy/tags.json",
    "ingest/hosts.json",
    "ingest/hosts/ngf-prod-syd1/alerts.json",
    "ingest/hosts/ngf-prod-syd1/stats.json",
    "ingest/hosts/ngf-spare-syd1/alerts.json",
    "ingest/hosts/ngf-staging-syd1/stats.json",
];

#[test]
fn every_new_fixture_is_read_by_a_test() {
    let root = fixtures_dir();
    let mut files = Vec::new();
    for dir in ["github", "ingest", "cloudflare"] {
        files_under(&root.join(dir), &mut files);
    }
    let mut names: Vec<String> = files
        .iter()
        .map(|p| {
            p.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    names.sort();
    assert_eq!(names, FIXTURES_READ);
}

#[test]
fn no_hub_code_outside_sources_names_a_fake() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    files_under(&src, &mut files);
    assert!(files.iter().any(|p| p.ends_with("main.rs")));
    for path in files {
        if path.ends_with("sources/fake.rs") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for word in ["Fake", "fixtures_dir", "fake::"] {
            assert!(!text.contains(word), "{} names {word}", path.display());
        }
    }
}

#[test]
fn release_build_does_not_switch_on_the_fakes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workflow = fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
    let builds: Vec<&str> = workflow
        .lines()
        .filter(|l| l.contains("cargo build --release"))
        .collect();
    assert!(!builds.is_empty(), "release.yml has no release build");
    for line in builds {
        assert!(
            !line.contains("--all-features") && !line.contains("fakes"),
            "{line}"
        );
    }
    let manifest = fs::read_to_string(root.join("crates/hub/Cargo.toml")).unwrap();
    let default = manifest
        .lines()
        .find(|l| l.trim_start().starts_with("default"));
    assert!(default.is_none_or(|l| !l.contains("fakes")), "{default:?}");
    assert!(manifest.contains("fakes = []"));
}

// ---- release reads and rules (P3-01) ----

#[tokio::test]
async fn the_release_reads_answer_from_their_fixtures() {
    let g = FakeGitHub::from_fixtures();
    let tags = g.tags(RIOT).await.unwrap();
    assert_eq!(tags.len(), 9);
    assert!(tags.iter().any(|t| t.name == "v2.13.0"));
    let a = a();
    assert!(g.compare(RIOT, "main", &a).await.unwrap().head_in_base());
    assert!(!g.compare(RIOT, "main", &b()).await.unwrap().head_in_base());
    assert_eq!(g.check_runs(RIOT, &a).await.unwrap().len(), 3);
}

#[tokio::test]
async fn the_fake_refuses_a_branch_name_and_a_short_id_like_the_real_client() {
    let g = FakeGitHub::from_fixtures();
    for bad in ["main", "a1a1a1a", &"A1".repeat(32)] {
        assert!(matches!(
            g.check_runs(RIOT, bad).await,
            Err(SourceError::Refused(_))
        ));
        assert!(matches!(
            g.compare(RIOT, "main", bad).await,
            Err(SourceError::Refused(_))
        ));
    }
}

fn a() -> String {
    "a1".repeat(32)
}

fn b() -> String {
    "b2".repeat(32)
}

#[tokio::test]
async fn the_fixtures_feed_the_release_rules_one_allowed_and_one_refused() {
    let g = FakeGitHub::from_fixtures();
    let service = release_service();
    let tags = g.tags(RIOT).await.unwrap();
    for (commit, want) in [
        (a(), Ok(())),
        (b(), Err(release_rules::Refusal::NotOnDefaultBranch)),
    ] {
        let on_branch = g
            .compare(RIOT, "main", &commit)
            .await
            .unwrap()
            .head_in_base();
        let runs = g.check_runs(RIOT, &commit).await.unwrap();
        let statuses = g.ref_statuses(RIOT, &commit).await.unwrap();
        let candidate = release_rules::Candidate {
            commit: &commit,
            on_default_branch: on_branch,
            check_runs: &runs,
            statuses: &statuses,
        };
        let got = release_rules::check(&service, &candidate, &tags, "v2.14.0");
        assert_eq!(got.map(|_| ()), want);
    }
    // The newest stable tag of the fixture is v2.13.0.
    let stable = release_rules::stable_tags(&Default::default(), &tags);
    let names: Vec<&str> = stable.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["v2.13.0", "v2.12.0", "v2.9.0"]);
}

fn release_service() -> hub::registry::Service {
    let text = format!(
        "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n[[service]]\nname = \"riot-proxy\"\nrepo = \"{RIOT}\"\nrelease = {{}}\n"
    );
    hub::config::Config::parse(&text, "t.toml")
        .unwrap()
        .services
        .remove(0)
}

// ---- the version file (P3-02) ----

use hub::version_file::{self, FileRefusal, VersionKind};

const KAGE: &str = "NinjaGoldfinch/kage-recorder";

fn c() -> String {
    "c3".repeat(32)
}

#[tokio::test]
async fn the_fake_reads_a_cargo_file_a_workspace_file_and_an_npm_file() {
    let g = FakeGitHub::from_fixtures();
    let cargo = g.file_at(RIOT, "Cargo.toml", &a()).await.unwrap();
    assert_eq!(
        version_file::version_of(VersionKind::Cargo, &cargo).as_deref(),
        Ok("2.14.0")
    );
    // Both `[workspace.package]` and `version.workspace = true`.
    let ws = g.file_at(RIOT, "Cargo.toml", &b()).await.unwrap();
    assert_eq!(
        version_file::version_of(VersionKind::Cargo, &ws).as_deref(),
        Ok("2.15.0")
    );
    let npm = g.file_at(KAGE, "package.json", &c()).await.unwrap();
    assert_eq!(
        version_file::version_of(VersionKind::Npm, &npm).as_deref(),
        Ok("0.2.0")
    );
}

#[tokio::test]
async fn the_fake_says_too_large_for_the_over_one_megabyte_shape_and_missing_for_no_file() {
    let g = FakeGitHub::from_fixtures();
    let big = g.file_at(RIOT, "big/Cargo.toml", &a()).await.unwrap();
    assert_eq!(big, FileAt::TooLarge);
    assert_eq!(
        version_file::version_of(VersionKind::Cargo, &big),
        Err(FileRefusal::TooLarge)
    );
    for (repo, path, commit) in [
        (RIOT, "package.json", a()),
        (RIOT, "Cargo.toml", "d4".repeat(32)),
        (RIOT, "Cargo.toml", sha40('a')),
        ("NinjaGoldfinch/other", "Cargo.toml", a()),
    ] {
        let got = g.file_at(repo, path, &commit).await.unwrap();
        assert_eq!(got, FileAt::Missing, "{repo} {path}");
        assert_eq!(
            version_file::version_of(VersionKind::Cargo, &got),
            Err(FileRefusal::Missing)
        );
    }
}

#[tokio::test]
async fn the_fake_refuses_a_bad_commit_path_or_repo_like_the_real_client() {
    let g = FakeGitHub::from_fixtures();
    for commit in ["main", "a1a1a1a", &"A1".repeat(32), &sha40('a')[..39], ""] {
        assert!(matches!(
            g.file_at(RIOT, "Cargo.toml", commit).await,
            Err(SourceError::Refused(_))
        ));
    }
    for path in [
        "",
        "../x",
        "a/../b",
        "/Cargo.toml",
        "a//b",
        "./a",
        "a b",
        "a%2e",
        "a?x",
    ] {
        assert!(matches!(
            g.file_at(RIOT, path, &a()).await,
            Err(SourceError::Refused(_))
        ));
    }
    assert!(g.file_at("bad", "Cargo.toml", &a()).await.is_err());
}

#[tokio::test]
async fn the_fake_refuses_a_bad_base_in_a_compare_like_the_real_client() {
    let g = FakeGitHub::from_fixtures();
    for base in ["a..b", "../x", "/main", "main/", "ma in", ""] {
        assert!(
            matches!(
                g.compare(RIOT, base, &a()).await,
                Err(SourceError::Refused(ref why)) if why.contains("bad name")
            ),
            "{base:?}"
        );
    }
    assert!(g.compare("bad", "main", &a()).await.is_err());
    assert!(g.compare(RIOT, "main", &a()).await.is_ok());
}

/// Fixtures to release rules to the version-file check, for one tag at one commit.
async fn release_then_file_check(tag: &str, commit: &str) -> Result<String, FileRefusal> {
    let g = FakeGitHub::from_fixtures();
    let service = release_service();
    let tags = g.tags(RIOT).await.unwrap();
    let runs = g.check_runs(RIOT, commit).await.unwrap();
    let statuses = g.ref_statuses(RIOT, commit).await.unwrap();
    let candidate = release_rules::Candidate {
        commit,
        on_default_branch: g
            .compare(RIOT, "main", commit)
            .await
            .unwrap()
            .head_in_base(),
        check_runs: &runs,
        statuses: &statuses,
    };
    let allowed = release_rules::check(&service, &candidate, &tags, tag).unwrap();
    let release = service.release.as_ref().unwrap();
    let file = g
        .file_at(RIOT, release.version_file.path.as_str(), allowed.commit())
        .await
        .unwrap();
    let version = version_file::version_of(release.version_file.kind, &file)?;
    let matched = version_file::check(&allowed, &version)?;
    assert_eq!(matched.tag(), tag);
    assert_eq!(matched.commit(), commit);
    Ok(matched.file_version().to_string())
}

#[tokio::test]
async fn the_fixtures_feed_the_version_file_check_one_matched_and_one_refused() {
    assert_eq!(
        release_then_file_check("v2.14.0", &a()).await.as_deref(),
        Ok("2.14.0")
    );
    assert_eq!(
        release_then_file_check("v2.15.0", &a()).await,
        Err(FileRefusal::Mismatch)
    );
}

// ---- the release page's reads (P3-03) ----

#[tokio::test]
async fn the_fake_reads_the_default_head_commits_release_and_ref() {
    let g = FakeGitHub::from_fixtures();
    let head = g.default_head(RIOT).await.unwrap();
    assert_eq!(head.branch, "main");
    assert_eq!(head.commit, a());
    let since = g.commits_since(RIOT, "v2.13.0", &a()).await.unwrap();
    assert_eq!(since.total, 2);
    assert_eq!(since.commits.len(), 2);
    assert_eq!(since.commits[0].title, "Add a thing");
    let rel = g.release_by_tag(RIOT, "v2.13.0").await.unwrap().unwrap();
    assert_eq!(
        (rel.id, rel.draft, rel.body.as_str()),
        (555_001, false, "Generated notes")
    );
    assert!(g.release_by_tag(RIOT, "v9.9.9").await.unwrap().is_none());
    let r = g.tag_ref(RIOT, "v2.13.0").await.unwrap().unwrap();
    assert_eq!(
        (r.sha.as_str(), r.kind.as_str()),
        ("d4".repeat(32).as_str(), "tag")
    );
    assert!(g.tag_ref(RIOT, "v9.9.9").await.unwrap().is_none());
}

#[tokio::test]
async fn the_fake_refuses_bad_names_in_the_new_reads() {
    let g = FakeGitHub::from_fixtures();
    assert!(g.default_head("bad").await.is_err());
    assert!(g.commits_since(RIOT, "a..b", &a()).await.is_err());
    assert!(g.commits_since(RIOT, "v2.13.0", "main").await.is_err());
    assert!(g.release_by_tag(RIOT, "a/../b").await.is_err());
    assert!(g.tag_ref(RIOT, "").await.is_err());
}
