//! The contract poller (P1-04, boxes 2 and 3), over the fake service and a
//! clock and intervals that the test gives. Nothing waits in real time except
//! the one test of `run_loop`, which uses a few milliseconds.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hub::collectors::contract::{
    ContractPoller, Entry, Intervals, Liveness, SOURCE, ServiceView, liveness, run_loop,
};
use hub::config::Config;
use hub::db::Db;
use hub::secrets::ServiceToken;
use hub::sources::SourceError;
use hub::sources::fake::{Failure, FakeContractService};
use hub::sources::service::{ContractService, ContractTarget};
use hub::stream::SystemClock;
use serde_json::Value;
use tokio::sync::watch;

const T0: u64 = 1_700_000_000_000;
const NAME: &str = "riot-proxy";
const KEY: &str = "service/riot-proxy";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/contract")
}

/// A directory with the fixture manifest and status, to be rewritten.
fn contract_dir(name: &str) -> PathBuf {
    let dir = common::test_dir(name);
    for f in ["manifest.json", "status.json"] {
        fs::copy(fixtures().join(f), dir.join(f)).unwrap();
    }
    dir
}

fn edit(dir: &Path, file: &str, from: &str, to: &str) {
    let p = dir.join(file);
    let text = fs::read_to_string(&p).unwrap();
    assert!(text.contains(from), "{file} has no {from}");
    fs::write(&p, text.replace(from, to)).unwrap();
}

/// The fake behind an `Arc`, so a test can count its calls after the poller
/// has taken a client.
struct Shared(Arc<FakeContractService>);

impl ContractService for Shared {
    async fn manifest(&self, t: &ContractTarget) -> Result<contract::Manifest, SourceError> {
        self.0.manifest(t).await
    }
    async fn status(&self, t: &ContractTarget) -> Result<contract::Status, SourceError> {
        self.0.status(t).await
    }
    async fn metrics(&self, t: &ContractTarget) -> Result<contract::Metrics, SourceError> {
        self.0.metrics(t).await
    }
}

fn config(services: &str) -> Config {
    let text = format!(
        "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n{services}"
    );
    Config::parse(&text, "t.toml").unwrap()
}

fn entries(services: &str) -> Vec<Entry> {
    config(services)
        .services
        .into_iter()
        .map(|service| {
            let target = service.admin_url.clone().map(|url| {
                ContractTarget::new(
                    service.name.clone(),
                    url,
                    Some(ServiceToken::new("tok-placeholder").unwrap()),
                )
            });
            Entry { service, target }
        })
        .collect()
}

const ONE: &str = "[[service]]\nname = \"riot-proxy\"\nrepo = \"o/riot-proxy\"\ningest_host = \"h1\"\nadmin_url = \"http://riot-proxy:9000/admin/v1\"\ndeploy = { workflow = \"d.yml\", environments = [\"staging\", \"prod\"] }\n";

struct Rig {
    db: Db,
    fake: Arc<FakeContractService>,
    dir: PathBuf,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let dir = contract_dir(name);
        Rig {
            db: Db::open(&dir.join("hub.sqlite3")).unwrap(),
            fake: Arc::new(FakeContractService::with_dir(&dir)),
            dir,
        }
    }

    fn poller(&self, services: &str, started: u64) -> ContractPoller<Shared> {
        ContractPoller::new(
            Shared(self.fake.clone()),
            self.db.clone(),
            entries(services),
            started,
        )
    }

    fn row(&self, key: &str) -> hub::db::Snapshot {
        self.db.snapshot(SOURCE, key).unwrap().expect("a row")
    }

    fn body(&self, key: &str) -> Value {
        serde_json::from_str(&self.row(key).body.expect("a body")).unwrap()
    }

    fn view(&self) -> ServiceView {
        serde_json::from_value(self.body(KEY)).unwrap()
    }
}

fn is() -> Intervals {
    Intervals::default()
}

// ---- box 2: manifest and status are read and stored; calls are counted ----

#[tokio::test]
async fn three_good_passes_make_one_manifest_call_and_three_status_calls() {
    let r = Rig::new("poller_calls");
    let mut p = r.poller(ONE, T0);
    for i in 0..3 {
        p.poll(T0 + i * 10_000, &is()).await;
    }
    assert_eq!(r.fake.calls(), (1, 3, 0));
    let row = r.row(KEY);
    assert_eq!(row.fetched_at_ms, Some(i64::try_from(T0 + 20_000).unwrap()));
    assert!(row.error.is_none());
    let v = r.view();
    assert_eq!(v.state, Liveness::Fresh);
    assert!(v.contract);
    assert_eq!(v.name, NAME);
    assert_eq!(v.repo, "o/riot-proxy");
    assert_eq!(v.ingest_host.as_deref(), Some("h1"));
    assert_eq!(v.environments, ["staging", "prod"]);
    assert_eq!(v.version.as_deref(), Some("v2.12.0"));
    assert_eq!(v.commit.as_deref(), Some("<sha>"));
    assert_eq!(v.status.unwrap().checks.len(), 2);
    assert_eq!(v.manifest.unwrap().service, "riot-proxy");
}

#[tokio::test]
async fn a_new_version_makes_exactly_one_more_manifest_call() {
    let r = Rig::new("poller_new_version");
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    p.poll(T0 + 10_000, &is()).await;
    assert_eq!(r.fake.calls(), (1, 2, 0));
    edit(&r.dir, "status.json", "v2.12.0", "v2.13.0");
    edit(&r.dir, "manifest.json", "v2.12.0", "v2.13.0");
    p.poll(T0 + 20_000, &is()).await;
    p.poll(T0 + 30_000, &is()).await;
    assert_eq!(r.fake.calls(), (2, 4, 0));
    let v = r.view();
    assert_eq!(v.version.as_deref(), Some("v2.13.0"));
    assert_eq!(v.manifest.unwrap().version, "v2.13.0");
}

#[tokio::test]
async fn a_service_whose_manifest_and_status_differ_in_version_does_not_loop() {
    let r = Rig::new("poller_mismatch");
    edit(&r.dir, "manifest.json", "v2.12.0", "build-77");
    let mut p = r.poller(ONE, T0);
    for i in 0..4 {
        p.poll(T0 + i * 10_000, &is()).await;
    }
    assert_eq!(r.fake.calls(), (1, 4, 0));
    // The version shown comes from the status.
    assert_eq!(r.view().version.as_deref(), Some("v2.12.0"));
}

#[tokio::test]
async fn a_failed_manifest_is_retried_and_the_state_stays_fresh() {
    let r = Rig::new("poller_manifest_retry");
    fs::rename(r.dir.join("manifest.json"), r.dir.join("manifest.hold")).unwrap();
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    p.poll(T0 + 10_000, &is()).await;
    assert_eq!(r.fake.calls(), (2, 2, 0));
    let v = r.view();
    assert_eq!(v.state, Liveness::Fresh);
    assert!(v.manifest.is_none());
    assert_eq!(v.version.as_deref(), Some("v2.12.0"));
    assert!(v.commit.is_none());
    fs::rename(r.dir.join("manifest.hold"), r.dir.join("manifest.json")).unwrap();
    p.poll(T0 + 20_000, &is()).await;
    p.poll(T0 + 30_000, &is()).await;
    assert_eq!(r.fake.calls(), (3, 4, 0));
    assert!(r.view().manifest.is_some());
}

#[tokio::test]
async fn a_failed_second_manifest_keeps_the_old_one() {
    let r = Rig::new("poller_manifest_kept");
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    edit(&r.dir, "status.json", "v2.12.0", "v3.0.0");
    fs::remove_file(r.dir.join("manifest.json")).unwrap();
    p.poll(T0 + 10_000, &is()).await;
    let v = r.view();
    assert_eq!(v.state, Liveness::Fresh);
    assert_eq!(v.version.as_deref(), Some("v3.0.0"));
    assert_eq!(v.manifest.unwrap().version, "v2.12.0");
}

#[tokio::test]
async fn commit_ids_of_40_and_64_characters_and_open_values_are_stored() {
    for (n, commit) in [
        (40, "a".repeat(40)),
        (64, "b".repeat(64)),
        (0, String::new()),
    ] {
        let r = Rig::new(&format!("poller_commit_{n}"));
        edit(&r.dir, "manifest.json", "<sha>", &commit);
        edit(&r.dir, "manifest.json", "\"events\"", "\"telepathy\"");
        edit(&r.dir, "manifest.json", "\"gauge\"", "\"histogram\"");
        let mut p = r.poller(ONE, T0);
        p.poll(T0, &is()).await;
        let v = r.view();
        assert_eq!(v.state, Liveness::Fresh, "{n}");
        assert_eq!(v.commit.as_deref(), Some(commit.as_str()), "{n}");
        let m = serde_json::to_string(&v.manifest.unwrap()).unwrap();
        assert!(m.contains("telepathy") && m.contains("histogram"), "{m}");
    }
}

#[tokio::test]
async fn an_unknown_state_is_a_failed_poll_and_never_a_panic() {
    let r = Rig::new("poller_unknown_state");
    edit(&r.dir, "status.json", "\"degraded\"", "\"on-fire\"");
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    let row = r.row(KEY);
    assert!(row.error.unwrap().starts_with("malformed answer"));
    let v = r.view();
    assert_eq!(v.state, Liveness::Unknown);
    assert!(v.status.is_none());
    edit(&r.dir, "manifest.json", "\"confirm\"", "\"explode\"");
    edit(&r.dir, "status.json", "\"on-fire\"", "\"degraded\"");
    p.poll(T0 + 10_000, &is()).await;
    // A good status is a fresh row even when the manifest is malformed.
    assert_eq!(r.view().state, Liveness::Fresh);
    assert!(r.view().manifest.is_none());
}

#[tokio::test]
async fn the_body_is_written_from_the_parsed_types_not_the_bytes() {
    let r = Rig::new("poller_parsed_types");
    edit(
        &r.dir,
        "status.json",
        "\"checks\"",
        "\"extra_marker_zz\": 1, \"checks\"",
    );
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    let text = r.row(KEY).body.unwrap();
    assert!(!text.contains("extra_marker_zz"), "{text}");
}

#[tokio::test]
async fn a_poll_that_changes_nothing_leaves_the_body_alone_and_moves_the_fetch_time() {
    let r = Rig::new("poller_stable_body");
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    let first = r.row(KEY);
    p.poll(T0 + 10_000, &is()).await;
    let second = r.row(KEY);
    assert_eq!(first.body, second.body);
    assert_eq!(
        second.fetched_at_ms,
        Some(i64::try_from(T0 + 10_000).unwrap())
    );
}

#[tokio::test]
async fn a_service_with_no_admin_url_is_no_contract_and_is_never_called() {
    let r = Rig::new("poller_no_contract");
    let text = "[[service]]\nname = \"riot-proxy\"\nrepo = \"o/riot-proxy\"\n";
    let mut p = r.poller(text, T0);
    p.poll(T0, &is()).await;
    p.poll(T0 + 500_000, &is()).await;
    assert_eq!(r.fake.calls(), (0, 0, 0));
    let v = r.view();
    assert_eq!(v.state, Liveness::NoContract);
    assert!(!v.contract);
    assert_eq!(r.body(KEY)["state"], "no_contract");
    assert!(v.status.is_none() && v.manifest.is_none() && v.version.is_none());
}

#[tokio::test]
async fn rows_of_services_no_longer_configured_are_removed() {
    let r = Rig::new("poller_prune");
    r.db.put_snapshot(SOURCE, "service/gone", "{}", 1).unwrap();
    r.db.put_snapshot("github", "repos", "[]", 1).unwrap();
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    assert!(r.db.snapshot(SOURCE, "service/gone").unwrap().is_none());
    assert!(r.db.snapshot(SOURCE, KEY).unwrap().is_some());
    assert!(r.db.snapshot("github", "repos").unwrap().is_some());
}

// ---- box 3: fresh, stale, down; the last known status is kept ----

#[tokio::test]
async fn the_state_goes_fresh_stale_down_and_keeps_the_last_status() {
    let r = Rig::new("poller_states");
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    assert_eq!(r.view().state, Liveness::Fresh);
    let good = r.view();

    r.fake.set_failure(Some(Failure::Unavailable));
    let seen = i64::try_from(T0).unwrap();
    // At exactly three intervals it is still fresh: stale is more than that.
    for (after, want) in [
        (10_000, Liveness::Fresh),
        (30_000, Liveness::Fresh),
        (30_001, Liveness::Stale),
        (60_000, Liveness::Stale),
        (60_001, Liveness::Down),
        (3_600_000, Liveness::Down),
    ] {
        p.poll(T0 + after, &is()).await;
        let v = r.view();
        assert_eq!(v.state, want, "after {after} ms");
        // The last known status, manifest and version stay.
        assert_eq!(v.status, good.status);
        assert_eq!(v.manifest, good.manifest);
        assert_eq!(v.version, good.version);
        // The row's fetch time is the last-seen time, so the stream's own
        // stale flag agrees with the state.
        let row = r.row(KEY);
        assert_eq!(row.fetched_at_ms, Some(seen), "after {after} ms");
        assert_eq!(
            row.error.as_deref(),
            Some("unavailable: fake told to fail"),
            "the error is recorded"
        );
        assert_eq!(row.error_at_ms, Some(i64::try_from(T0 + after).unwrap()));
    }

    // Answering again is fresh, with the error cleared.
    r.fake.set_failure(None);
    p.poll(T0 + 3_700_000, &is()).await;
    assert_eq!(r.view().state, Liveness::Fresh);
    let row = r.row(KEY);
    assert!(row.error.is_none());
    assert_eq!(
        row.fetched_at_ms,
        Some(i64::try_from(T0 + 3_700_000).unwrap())
    );
}

#[tokio::test]
async fn the_intervals_are_inputs() {
    let r = Rig::new("poller_custom_intervals");
    let tight = Intervals {
        status: Duration::from_millis(100),
        down_after: Duration::from_millis(1_000),
    };
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &tight).await;
    r.fake.set_failure(Some(Failure::Malformed));
    p.poll(T0 + 301, &tight).await;
    assert_eq!(r.view().state, Liveness::Stale);
    p.poll(T0 + 1_001, &tight).await;
    assert_eq!(r.view().state, Liveness::Down);
    assert!(r.row(KEY).error.unwrap().starts_with("malformed answer"));
}

#[tokio::test]
async fn a_service_that_never_answered_is_unknown_then_down_with_no_status() {
    let r = Rig::new("poller_never");
    r.fake.set_failure(Some(Failure::Unavailable));
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    let row = r.row(KEY);
    // The row has a body and the start time as its fetch time.
    assert_eq!(row.fetched_at_ms, Some(i64::try_from(T0).unwrap()));
    assert_eq!(r.view().state, Liveness::Unknown);
    p.poll(T0 + 60_000, &is()).await;
    assert_eq!(r.view().state, Liveness::Unknown);
    p.poll(T0 + 60_001, &is()).await;
    let v = r.view();
    assert_eq!(v.state, Liveness::Down);
    assert!(v.status.is_none() && v.manifest.is_none() && v.version.is_none());
    assert_eq!(r.row(KEY).fetched_at_ms, Some(i64::try_from(T0).unwrap()));
}

#[tokio::test]
async fn a_restart_keeps_the_last_known_status_and_asks_for_the_manifest_once() {
    let r = Rig::new("poller_restart");
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    let before = r.view();
    drop(p);

    // The hub starts again, and the service is down.
    r.fake.set_failure(Some(Failure::Unavailable));
    let mut p = r.poller(ONE, T0 + 40_000);
    p.poll(T0 + 40_000, &is()).await;
    let v = r.view();
    assert_eq!(v.state, Liveness::Stale, "the last-seen time came back");
    assert_eq!(v.status, before.status);
    assert_eq!(v.manifest, before.manifest);
    assert_eq!(r.row(KEY).fetched_at_ms, Some(i64::try_from(T0).unwrap()));

    // The service is back: one manifest call for this run.
    r.fake.set_failure(None);
    let (m0, s0, _) = r.fake.calls();
    p.poll(T0 + 50_000, &is()).await;
    p.poll(T0 + 60_000, &is()).await;
    let (m1, s1, _) = r.fake.calls();
    assert_eq!((m1 - m0, s1 - s0), (1, 2));
    assert_eq!(r.view().state, Liveness::Fresh);
}

#[tokio::test]
async fn a_restored_manifest_is_shown_until_the_first_fetch_replaces_it() {
    let r = Rig::new("poller_restore_manifest");
    let mut p = r.poller(ONE, T0);
    p.poll(T0, &is()).await;
    drop(p);
    fs::remove_file(r.dir.join("manifest.json")).unwrap();
    let mut p = r.poller(ONE, T0 + 10_000);
    p.poll(T0 + 10_000, &is()).await;
    // The manifest fetch failed, and the stored one is still there.
    assert_eq!(r.view().manifest.unwrap().service, "riot-proxy");
}

#[tokio::test]
async fn a_stored_row_without_a_status_or_one_that_does_not_parse_is_no_history() {
    let r = Rig::new("poller_no_history");
    // A body that is not a view at all.
    r.db.put_snapshot(
        SOURCE,
        KEY,
        "{\"nonsense\": true}",
        i64::try_from(T0).unwrap(),
    )
    .unwrap();
    r.fake.set_failure(Some(Failure::Unavailable));
    let mut p = r.poller(ONE, T0 + 500_000);
    p.poll(T0 + 500_000, &is()).await;
    let v = r.view();
    assert_eq!(v.state, Liveness::Unknown);
    assert!(v.status.is_none());

    // A row of a service that never answered: its fetch time is not a
    // last-seen time.
    drop(p);
    let mut p = r.poller(ONE, T0 + 1_000_000);
    p.poll(T0 + 1_000_100, &is()).await;
    assert_eq!(r.view().state, Liveness::Unknown, "never, not stale");
}

#[test]
fn liveness_follows_the_stream_rule_and_the_down_interval() {
    let i = is();
    let now = T0;
    let at = |ago: u64| liveness(Some(now - ago), 0, now, &i);
    assert_eq!(at(0), Liveness::Fresh);
    assert_eq!(at(30_000), Liveness::Fresh);
    assert_eq!(at(30_001), Liveness::Stale);
    assert_eq!(at(60_000), Liveness::Stale);
    assert_eq!(at(60_001), Liveness::Down);
    // A last-seen time in the future is fresh, and nothing overflows.
    assert_eq!(liveness(Some(now + 5_000), 0, now, &i), Liveness::Fresh);
    assert_eq!(liveness(Some(u64::MAX), 0, 0, &i), Liveness::Fresh);
    assert_eq!(liveness(Some(0), 0, u64::MAX, &i), Liveness::Down);
    // No answer yet.
    assert_eq!(liveness(None, now, now, &i), Liveness::Unknown);
    assert_eq!(liveness(None, now, now + 60_000, &i), Liveness::Unknown);
    assert_eq!(liveness(None, now, now + 60_001, &i), Liveness::Down);
    assert_eq!(liveness(None, now + 9, now, &i), Liveness::Unknown);
    // It uses the same rule as the stream.
    assert!(hub::stream::is_stale(
        i64::try_from(now - 30_001).unwrap(),
        now,
        10_000
    ));
}

#[test]
fn the_intervals_are_the_proposed_ones_and_the_stream_uses_the_same_poll_interval() {
    let i = Intervals::default();
    assert_eq!(i.status, Duration::from_secs(10));
    assert_eq!(i.down_after, Duration::from_secs(60));
    assert_eq!(i.status, hub::collectors::contract::INTERVAL);
    assert_eq!(hub::stream::Intervals::default().get(SOURCE), Some(10_000));
}

// ---- services do not wait for each other ----

/// A service called `slow` never answers. The others read the fake.
struct Hanging(Arc<FakeContractService>);

impl ContractService for Hanging {
    async fn manifest(&self, t: &ContractTarget) -> Result<contract::Manifest, SourceError> {
        if t.name == "slow" {
            std::future::pending::<()>().await;
        }
        self.0.manifest(t).await
    }
    async fn status(&self, t: &ContractTarget) -> Result<contract::Status, SourceError> {
        if t.name == "slow" {
            std::future::pending::<()>().await;
        }
        self.0.status(t).await
    }
    async fn metrics(&self, t: &ContractTarget) -> Result<contract::Metrics, SourceError> {
        self.0.metrics(t).await
    }
}

const TWO: &str = "[[service]]\nname = \"slow\"\nrepo = \"o/slow\"\nadmin_url = \"http://slow:9000/admin/v1\"\n[[service]]\nname = \"fast\"\nrepo = \"o/fast\"\nadmin_url = \"http://fast:9000/admin/v1\"\n";

#[tokio::test]
async fn a_hung_service_does_not_delay_another() {
    let r = Rig::new("poller_hung");
    let poller = ContractPoller::new(Hanging(r.fake.clone()), r.db.clone(), entries(TWO), 0);
    assert_eq!(poller.len(), 2);
    let (stop_tx, stop_rx) = watch::channel(false);
    let tiny = Intervals {
        status: Duration::from_millis(10),
        down_after: Duration::from_secs(60),
    };
    let task = tokio::spawn(run_loop(poller, SystemClock, tiny, stop_rx));
    let mut fresh = false;
    for _ in 0..500 {
        let row = r.db.snapshot(SOURCE, "service/fast").unwrap();
        if let Some(body) = row.and_then(|r| r.body) {
            fresh = body.contains("\"fresh\"");
            if fresh {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(fresh, "the healthy service became fresh");
    assert!(r.db.snapshot(SOURCE, "service/slow").unwrap().is_none());
    // The loop stops on the signal even with a call that never completes.
    stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the loop stopped")
        .unwrap();
}
