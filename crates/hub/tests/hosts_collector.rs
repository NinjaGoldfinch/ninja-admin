//! The hosts collector (P1-06, boxes 1 and 3), over the fake ingest and a clock
//! and intervals that the test gives. The longest wait is a host deadline of a
//! few tens of milliseconds.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hub::collectors::hosts::{
    HostView, HostsCollector, Intervals, MAX_HOSTS, Presence, SOURCE, StatsState, firing_alerts,
    run_loop,
};
use hub::config::Config;
use hub::db::Db;
use hub::sources::SourceError;
use hub::sources::fake::{Failure, FakeIngest, fixtures_dir};
use hub::sources::ingest::{AlertEvent, Host, Ingest, StatsAnswer, parse_host_alerts};
use hub::stream::SystemClock;
use tokio::sync::watch;

const T0: u64 = 1_700_000_000_000;
const PROD: &str = "host/ngf-prod-syd1";

fn intervals() -> Intervals {
    Intervals {
        pass: Duration::from_millis(10),
        host_deadline: Duration::from_millis(60),
    }
}

fn services(text: &str) -> Vec<hub::registry::Service> {
    let text = format!(
        "[server]\nlisten = \"127.0.0.1:1\"\nadmin_listen = \"127.0.0.1:2\"\n[storage]\ndatabase = \"x.db\"\n{text}"
    );
    Config::parse(&text, "t.toml").unwrap().services
}

const PROD_SERVICE: &str = "[[service]]\nname = \"riot-proxy\"\nrepo = \"o/riot-proxy\"\ningest_host = \"ngf-prod-syd1\"\n";

fn db(name: &str) -> Db {
    Db::open(&common::test_dir(name).join("hub.sqlite3")).unwrap()
}

/// A copy of the ingest fixtures, to be rewritten.
fn ingest_dir(name: &str) -> PathBuf {
    let dir = common::test_dir(name);
    copy_dir(&fixtures_dir().join("ingest"), &dir);
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}

fn view(db: &Db, key: &str) -> HostView {
    let row = db.snapshot(SOURCE, key).unwrap().expect("a row");
    serde_json::from_str(&row.body.expect("a body")).unwrap()
}

fn fetched(db: &Db, key: &str) -> Option<i64> {
    db.snapshot(SOURCE, key).unwrap().unwrap().fetched_at_ms
}

/// The fake behind an `Arc`, so a test can change it after the collector has
/// taken a client.
struct Shared(Arc<FakeIngest>);

impl Ingest for Shared {
    async fn hosts(&self) -> Result<Vec<Host>, SourceError> {
        self.0.hosts().await
    }
    async fn host_stats(&self, h: &str) -> Result<StatsAnswer, SourceError> {
        self.0.host_stats(h).await
    }
    async fn host_alerts(&self, h: &str) -> Result<Vec<AlertEvent>, SourceError> {
        self.0.host_alerts(h).await
    }
}

/// Never answers for the stats of one host.
struct Hangs {
    inner: FakeIngest,
    host: &'static str,
}

impl Ingest for Hangs {
    async fn hosts(&self) -> Result<Vec<Host>, SourceError> {
        self.inner.hosts().await
    }
    async fn host_stats(&self, h: &str) -> Result<StatsAnswer, SourceError> {
        if h == self.host {
            std::future::pending::<()>().await;
        }
        self.inner.host_stats(h).await
    }
    async fn host_alerts(&self, h: &str) -> Result<Vec<AlertEvent>, SourceError> {
        self.inner.host_alerts(h).await
    }
}

/// Answers a fixed list of host names, to test names and the cap.
struct Listing {
    names: Vec<String>,
    stats_calls: Mutex<Vec<String>>,
}

impl Ingest for Listing {
    async fn hosts(&self) -> Result<Vec<Host>, SourceError> {
        Ok(self
            .names
            .iter()
            .map(|n| Host {
                name: n.clone(),
                status: hub::sources::ingest::HostStatus::Unknown,
                first_seen_ms: None,
                last_seen_ms: None,
                silent_since_ms: None,
                agent: None,
            })
            .collect())
    }
    async fn host_stats(&self, h: &str) -> Result<StatsAnswer, SourceError> {
        self.stats_calls.lock().unwrap().push(h.to_string());
        Ok(StatsAnswer::NoSamplesYet)
    }
    async fn host_alerts(&self, _: &str) -> Result<Vec<AlertEvent>, SourceError> {
        Ok(Vec::new())
    }
}

fn collector_over(dir: &Path, db: &Db, svc: &str) -> (HostsCollector<Shared>, Arc<FakeIngest>) {
    let fake = Arc::new(FakeIngest::with_dir(dir));
    (
        HostsCollector::new(Shared(fake.clone()), db.clone(), &services(svc), T0),
        fake,
    )
}

// ---- box 1: figures per host and per service ----

#[tokio::test]
async fn a_pass_stores_each_host_with_its_figures() {
    let db = db("hosts_pass");
    let (mut c, _) = collector_over(&fixtures_dir().join("ingest"), &db, PROD_SERVICE);
    c.pass(T0 + 1_000, &intervals()).await;

    let prod = view(&db, PROD);
    assert_eq!(prod.status, Presence::Reporting);
    assert_eq!(prod.stats_state, StatsState::Ok);
    assert!(prod.fresh);
    assert_eq!(prod.services, vec!["riot-proxy".to_string()]);
    let sample = prod.sample.unwrap();
    assert_eq!(sample.cpu_percent, Some(12.5));
    assert_eq!(sample.cores, Some(4));
    assert_eq!(sample.mem_total, Some(8_589_934_592));
    assert_eq!(sample.disks[0].mount, "/");
    assert_eq!(sample.disks[0].used_percent, Some(35.0));
    assert_eq!(sample.services.len(), 2);
    assert!(sample.services[0].running);
    assert_eq!(sample.services[0].mem_current_bytes, Some(104_857_600));
    // The newest event of the fixture's alert is a resolved one.
    assert!(prod.firing.is_empty());
    assert_eq!(fetched(&db, PROD), Some(i64::try_from(T0 + 1_000).unwrap()));

    // A configured host that has never reported is its own state.
    let spare = view(&db, "host/ngf-spare-syd1");
    assert_eq!(spare.stats_state, StatsState::NoSamples);
    assert!(spare.sample.is_none());
    assert!(spare.fresh);
}

#[tokio::test]
async fn a_registry_host_that_ingest_does_not_know_is_stored_as_unknown_host() {
    let db = db("hosts_unknown");
    let svc = format!(
        "{PROD_SERVICE}[[service]]\nname = \"other\"\nrepo = \"o/other\"\ningest_host = \"nowhere-1\"\n"
    );
    let (mut c, _) = collector_over(&fixtures_dir().join("ingest"), &db, &svc);
    c.pass(T0, &intervals()).await;
    let v = view(&db, "host/nowhere-1");
    assert_eq!(v.status, Presence::NotListed);
    assert_eq!(v.stats_state, StatsState::UnknownHost);
    assert!(v.sample.is_none() && v.firing.is_empty());
    assert_eq!(v.services, vec!["other".to_string()]);
}

#[tokio::test]
async fn firing_alerts_are_those_whose_newest_event_is_firing_or_repeat() {
    let dir = ingest_dir("hosts_firing");
    let events = |kinds: &[(&str, &str, &str)]| -> Vec<AlertEvent> {
        let list: Vec<String> = kinds
            .iter()
            .enumerate()
            .map(|(i, (rule, scope, kind))| {
                format!(
                    r#"{{"timestamp":{},"rule":"{rule}","scope":"{scope}","metric":"m-{rule}","kind":"{kind}","value":1.0,"op":">","threshold":0.5,"held_secs":1}}"#,
                    1000 - i
                )
            })
            .collect();
        parse_host_alerts(format!(r#"{{"events":[{}]}}"#, list.join(",")).as_bytes()).unwrap()
    };
    let list = events(&[
        ("a", "host", "repeat"),
        ("b", "host", "resolved"),
        ("b", "host", "firing"),
        ("c", "svc", "firing"),
        ("c", "host", "resolved"),
        ("a", "host", "firing"),
    ]);
    let f = firing_alerts(&list);
    let names: Vec<_> = f
        .iter()
        .map(|x| (x.rule.as_str(), x.scope.as_str()))
        .collect();
    assert_eq!(names, vec![("a", "host"), ("c", "svc")]);
    assert_eq!(f[0].metric, "m-a");

    // The same through a pass: the newest event of disk-high is now firing.
    fs::write(
        dir.join("hosts/ngf-prod-syd1/alerts.json"),
        r#"{"events":[{"timestamp":5,"rule":"disk-high","scope":"host","metric":"disk_used_percent","kind":"repeat","value":91.0,"op":">","threshold":85.0,"held_secs":60}]}"#,
    )
    .unwrap();
    let db = db("hosts_firing_db");
    let (mut c, fake) = collector_over(&dir, &db, PROD_SERVICE);
    c.pass(T0, &intervals()).await;
    let v = view(&db, PROD);
    assert_eq!(v.firing.len(), 1);
    assert_eq!(v.firing[0].rule, "disk-high");

    // A failed alerts call keeps the last firing and does not fail the host.
    fs::write(
        dir.join("hosts/ngf-prod-syd1/alerts.json"),
        "{ \"broken\": ",
    )
    .unwrap();
    c.pass(T0 + 30_000, &intervals()).await;
    let v = view(&db, PROD);
    assert_eq!(v.firing.len(), 1);
    assert!(v.fresh);
    assert_eq!(v.stats_state, StatsState::Ok);
    drop(fake);
}

// ---- box 3: silent hosts ----

#[tokio::test]
async fn a_silent_host_is_stored_with_when_it_was_last_heard() {
    let db = db("hosts_silent");
    let (mut c, _) = collector_over(&fixtures_dir().join("ingest"), &db, "");
    c.pass(T0, &intervals()).await;
    let v = view(&db, "host/ngf-staging-syd1");
    assert_eq!(v.status, Presence::Silent);
    assert_eq!(v.last_seen_ms, Some(1_765_690_000_000));
    assert_eq!(v.silent_since_ms, Some(1_765_690_300_000));
    assert_eq!(v.agent.as_deref(), Some("ninja-monitor/0.4.0"));
    let body = db
        .snapshot(SOURCE, "host/ngf-staging-syd1")
        .unwrap()
        .unwrap()
        .body;

    // A silent host's body does not change from pass to pass: no event.
    c.pass(T0 + 30_000, &intervals()).await;
    let again = db
        .snapshot(SOURCE, "host/ngf-staging-syd1")
        .unwrap()
        .unwrap()
        .body;
    assert_eq!(body, again);
}

// ---- failures, staleness and history ----

#[tokio::test]
async fn a_failure_keeps_the_last_sample_and_marks_it_not_fresh() {
    let db = db("hosts_failure");
    let (mut c, fake) = collector_over(&fixtures_dir().join("ingest"), &db, PROD_SERVICE);
    c.pass(T0, &intervals()).await;
    let first = fetched(&db, PROD);
    let sample = view(&db, PROD).sample.unwrap();

    fake.set_failure(Some(Failure::Unavailable));
    c.pass(T0 + 30_000, &intervals()).await;
    let v = view(&db, PROD);
    assert!(!v.fresh);
    assert_eq!(v.sample.as_ref(), Some(&sample));
    // The list failed: held rows are re-stored not fresh, times kept.
    assert_eq!(fetched(&db, PROD), first);

    // The list is back but `stats` fails: the same, and the error is recorded.
    struct StatsDown(Arc<FakeIngest>);
    impl Ingest for StatsDown {
        async fn hosts(&self) -> Result<Vec<Host>, SourceError> {
            self.0.hosts().await
        }
        async fn host_stats(&self, _: &str) -> Result<StatsAnswer, SourceError> {
            Err(SourceError::Unavailable("HTTP 500".into()))
        }
        async fn host_alerts(&self, h: &str) -> Result<Vec<AlertEvent>, SourceError> {
            self.0.host_alerts(h).await
        }
    }
    let db2 = db_named("hosts_failure2");
    let good = Arc::new(FakeIngest::from_fixtures());
    let mut c = HostsCollector::new(Shared(good.clone()), db2.clone(), &services(""), T0);
    c.pass(T0, &intervals()).await;
    drop(c);
    let mut c = HostsCollector::new(StatsDown(good), db2.clone(), &services(""), T0 + 5);
    c.pass(T0 + 30_000, &intervals()).await;
    let v = view(&db2, PROD);
    assert!(!v.fresh);
    assert_eq!(v.stats_state, StatsState::Failed);
    assert!(v.sample.is_some(), "restored from the database");
    assert_eq!(fetched(&db2, PROD), Some(i64::try_from(T0).unwrap()));
    let row = db2.snapshot(SOURCE, PROD).unwrap().unwrap();
    assert_eq!(row.error.as_deref(), Some("unavailable: HTTP 500"));
}

fn db_named(name: &str) -> Db {
    db(name)
}

#[tokio::test]
async fn a_newer_sample_changes_a_reporting_hosts_body() {
    let dir = ingest_dir("hosts_newer");
    let db = db("hosts_newer_db");
    let (mut c, _) = collector_over(&dir, &db, PROD_SERVICE);
    let mut rx = db.subscribe_changes();
    c.pass(T0, &intervals()).await;
    let before = db.snapshot(SOURCE, PROD).unwrap().unwrap().body;
    let counter = *rx.borrow_and_update();
    let path = dir.join("hosts/ngf-prod-syd1/stats.json");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"timestamp\": 1765700000000"));
    fs::write(
        &path,
        text.replace(
            "\"timestamp\": 1765700000000",
            "\"timestamp\": 1765700030000",
        ),
    )
    .unwrap();
    c.pass(T0 + 30_000, &intervals()).await;
    let after = db.snapshot(SOURCE, PROD).unwrap().unwrap().body;
    assert_ne!(before, after);
    assert!(*rx.borrow() > counter, "the change counter moved");
    assert_eq!(
        view(&db, PROD).sample.unwrap().timestamp_ms,
        1_765_700_030_000
    );
}

#[tokio::test]
async fn a_second_identical_pass_leaves_the_body_unchanged() {
    let db = db("hosts_same");
    let (mut c, _) = collector_over(&fixtures_dir().join("ingest"), &db, PROD_SERVICE);
    let mut rx = db.subscribe_changes();
    c.pass(T0, &intervals()).await;
    let after_first = *rx.borrow_and_update();
    c.pass(T0 + 30_000, &intervals()).await;
    assert_eq!(*rx.borrow(), after_first, "no body changed: no event");
    assert_eq!(
        fetched(&db, PROD),
        Some(i64::try_from(T0 + 30_000).unwrap())
    );
}

#[tokio::test]
async fn a_hung_host_does_not_stop_another_and_is_marked_failed() {
    let db = db("hosts_hung");
    let hangs = Hangs {
        inner: FakeIngest::from_fixtures(),
        host: "ngf-staging-syd1",
    };
    let mut c = HostsCollector::new(hangs, db.clone(), &services(""), T0);
    // The limit is only a guard against hanging, not a speed check.
    tokio::time::timeout(Duration::from_secs(30), c.pass(T0 + 1_000, &intervals()))
        .await
        .expect("the pass ends without waiting for the hung host");
    assert_eq!(view(&db, PROD).stats_state, StatsState::Ok);
    let stuck = view(&db, "host/ngf-staging-syd1");
    assert_eq!(stuck.stats_state, StatsState::Failed);
    assert!(!stuck.fresh);
    assert_eq!(stuck.status, Presence::Silent);
    // No answer yet: counted from the start of the hub.
    assert_eq!(
        fetched(&db, "host/ngf-staging-syd1"),
        Some(i64::try_from(T0).unwrap())
    );
    let row = db
        .snapshot(SOURCE, "host/ngf-staging-syd1")
        .unwrap()
        .unwrap();
    assert_eq!(row.error.as_deref(), Some("unavailable: timed out"));
}

#[tokio::test]
async fn a_host_gone_from_the_list_is_pruned_and_alerts_skip_unknown_hosts() {
    let dir = ingest_dir("hosts_prune");
    let db = db("hosts_prune_db");
    let (mut c, _) = collector_over(&dir, &db, "");
    c.pass(T0, &intervals()).await;
    assert!(
        db.snapshot(SOURCE, "host/ngf-staging-syd1")
            .unwrap()
            .is_some()
    );
    let text = fs::read_to_string(dir.join("hosts.json")).unwrap();
    let cut = text
        .find("{\n      \"name\": \"ngf-staging-syd1\"")
        .unwrap();
    let end = text.find("{\n      \"name\": \"ngf-spare-syd1\"").unwrap();
    fs::write(
        dir.join("hosts.json"),
        format!("{}{}", &text[..cut], &text[end..]),
    )
    .unwrap();
    c.pass(T0 + 30_000, &intervals()).await;
    assert!(
        db.snapshot(SOURCE, "host/ngf-staging-syd1")
            .unwrap()
            .is_none()
    );
    assert!(db.snapshot(SOURCE, PROD).unwrap().is_some());
}

#[tokio::test]
async fn bad_names_are_not_read_and_the_list_is_cut() {
    let db = db("hosts_names");
    let mut names: Vec<String> = vec!["a/b".into(), "..".into(), "x y".into(), "ok-1".into()];
    names.extend((0..80).map(|i| format!("h{i}")));
    let client = Listing {
        names,
        stats_calls: Mutex::new(Vec::new()),
    };
    let mut c = HostsCollector::new(client, db.clone(), &services(PROD_SERVICE), T0);
    c.pass(T0, &intervals()).await;
    let rows = db.snapshots(SOURCE).unwrap();
    assert_eq!(rows.len(), MAX_HOSTS);
    assert!(rows.iter().all(|r| {
        let name = r.key.strip_prefix("host/").unwrap();
        !name.contains(['/', ' ']) && name != ".."
    }));
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert!(keys.contains(&PROD), "registry hosts come first");
    assert!(keys.contains(&"host/ok-1"));
    assert!(!keys.iter().any(|k| k.contains("..") || k.contains("a/b")));
}

#[tokio::test]
async fn the_last_views_come_back_after_a_restart_and_junk_is_no_history() {
    let db = db("hosts_restore");
    let (mut c, _) = collector_over(&fixtures_dir().join("ingest"), &db, "");
    c.pass(T0, &intervals()).await;
    db.put_snapshot(SOURCE, "host/junk", "{\"not\": \"a view\"}", 1)
        .unwrap();
    drop(c);
    let down = Hangs {
        inner: FakeIngest::from_fixtures(),
        host: "ngf-prod-syd1",
    };
    let mut c = HostsCollector::new(down, db.clone(), &services(""), T0 + 99);
    c.pass(T0 + 100, &intervals()).await;
    let v = view(&db, PROD);
    assert!(v.sample.is_some() && !v.fresh);
    assert_eq!(fetched(&db, PROD), Some(i64::try_from(T0).unwrap()));
    assert!(db.snapshot(SOURCE, "host/junk").unwrap().is_none());
}

#[tokio::test]
async fn the_loop_stops_on_the_stop_signal_in_the_middle_of_a_call() {
    let db = db("hosts_loop");
    let hangs = Hangs {
        inner: FakeIngest::from_fixtures(),
        host: "ngf-staging-syd1",
    };
    let c = HostsCollector::new(hangs, db.clone(), &services(""), T0);
    let (tx, rx) = watch::channel(false);
    let slow = Intervals {
        pass: Duration::from_secs(3600),
        host_deadline: Duration::from_secs(3600),
    };
    let handle = tokio::spawn(run_loop(c, SystemClock, slow, rx));
    for _ in 0..200 {
        if db.snapshot(SOURCE, PROD).unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(db.snapshot(SOURCE, PROD).unwrap().is_some());
    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("the loop ends")
        .unwrap();
}
