mod common;

use std::fs;

use hub::db::{Db, MIGRATIONS, migrate_with};
use rusqlite::Connection;

fn version(c: &Connection) -> i64 {
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn fresh_file_is_migrated_and_is_the_only_file() {
    let dir = common::test_dir("db_fresh");
    let path = dir.join("hub.sqlite3");
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    db.ping().unwrap();
    assert!(db.started_at().ends_with('Z') && db.started_at().len() == 20);
    let conn = Connection::open(&path).unwrap();
    let n: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'meta'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    for entry in fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            name == "hub.sqlite3" || name == "hub.sqlite3-wal" || name == "hub.sqlite3-shm",
            "unexpected file {name}"
        );
    }
}

#[test]
fn migrations_apply_in_order() {
    let mut c = Connection::open_in_memory().unwrap();
    migrate_with(
        &mut c,
        &[
            "CREATE TABLE t (a INTEGER);",
            "ALTER TABLE t ADD COLUMN b INTEGER;",
        ],
    )
    .unwrap();
    assert_eq!(version(&c), 2);
    c.execute("INSERT INTO t (a, b) VALUES (1, 2)", []).unwrap();
}

#[test]
fn database_at_version_one_applies_only_step_two() {
    let mut c = Connection::open_in_memory().unwrap();
    migrate_with(&mut c, &["CREATE TABLE t (a INTEGER);"]).unwrap();
    c.execute("INSERT INTO t (a) VALUES (7)", []).unwrap();
    // Step one would fail if it ran again.
    migrate_with(
        &mut c,
        &[
            "CREATE TABLE t (a INTEGER);",
            "ALTER TABLE t ADD COLUMN b INTEGER;",
        ],
    )
    .unwrap();
    assert_eq!(version(&c), 2);
}

#[test]
fn failing_step_rolls_back_and_keeps_the_version() {
    let mut c = Connection::open_in_memory().unwrap();
    migrate_with(&mut c, &["CREATE TABLE t (a INTEGER);"]).unwrap();
    let err = migrate_with(
        &mut c,
        &[
            "CREATE TABLE t (a INTEGER);",
            "CREATE TABLE u (a INTEGER); THIS IS NOT SQL;",
        ],
    )
    .unwrap_err();
    assert!(err.contains("migration 2"), "{err}");
    assert_eq!(version(&c), 1);
    let n: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'u'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn reopening_is_a_no_op() {
    let dir = common::test_dir("db_reopen");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
}

#[test]
fn newer_database_is_refused() {
    let dir = common::test_dir("db_newer");
    let path = dir.join("hub.sqlite3");
    {
        let c = Connection::open(&path).unwrap();
        c.execute_batch("PRAGMA user_version = 99;").unwrap();
    }
    let err = Db::open(&path).err().expect("must refuse");
    assert!(err.contains("newer than this binary"), "{err}");
    assert!(err.contains("hub.sqlite3"), "{err}");
}

#[test]
fn missing_directory_is_not_created_and_error_names_the_path() {
    let dir = common::test_dir("db_nodir");
    let path = dir.join("missing").join("hub.sqlite3");
    let err = Db::open(&path).err().expect("must fail");
    assert!(err.contains("missing"), "{err}");
    assert!(!dir.join("missing").exists());
}

#[test]
fn negative_user_version_is_refused() {
    let dir = common::test_dir("db_negative");
    let path = dir.join("hub.sqlite3");
    {
        let c = Connection::open(&path).unwrap();
        c.execute_batch("PRAGMA user_version = -1;").unwrap();
    }
    let err = Db::open(&path).err().expect("must refuse");
    assert!(err.contains("-1"), "{err}");
}

// ---- snapshots ----

fn open(name: &str) -> Db {
    Db::open(&common::test_dir(name).join("hub.sqlite3")).unwrap()
}

#[test]
fn a_snapshot_is_stored_read_back_and_told_apart_by_its_body() {
    let db = open("db_snapshot_put");
    assert_eq!(db.snapshot("github", "repos").unwrap(), None);
    assert!(db.put_snapshot("github", "repos", "[1]", 10).unwrap());
    let s = db.snapshot("github", "repos").unwrap().unwrap();
    assert_eq!(s.body.as_deref(), Some("[1]"));
    assert_eq!(
        (s.fetched_at_ms, s.error, s.error_at_ms),
        (Some(10), None, None)
    );
    // The same body again: the fetch time moves and nothing else is new.
    assert!(!db.put_snapshot("github", "repos", "[1]", 20).unwrap());
    assert_eq!(
        db.snapshot("github", "repos")
            .unwrap()
            .unwrap()
            .fetched_at_ms,
        Some(20)
    );
    assert!(db.put_snapshot("github", "repos", "[2]", 30).unwrap());
    db.put_snapshot("github", "a", "1", 1).unwrap();
    db.put_snapshot("other", "repos", "9", 1).unwrap();
    let keys: Vec<_> = db
        .snapshots("github")
        .unwrap()
        .into_iter()
        .map(|s| s.key)
        .collect();
    assert_eq!(keys, ["a", "repos"]);
}

#[test]
fn a_failure_keeps_the_body_and_a_good_answer_clears_it() {
    let db = open("db_snapshot_failed");
    db.put_snapshot("github", "k", "{}", 10).unwrap();
    db.snapshot_failed("github", "k", "unavailable: x", 20)
        .unwrap();
    let s = db.snapshot("github", "k").unwrap().unwrap();
    assert_eq!(s.body.as_deref(), Some("{}"));
    assert_eq!(s.fetched_at_ms, Some(10));
    assert_eq!(
        (s.error.as_deref(), s.error_at_ms),
        (Some("unavailable: x"), Some(20))
    );
    db.snapshot_failed("github", "k", "refused: y", 30).unwrap();
    assert_eq!(
        db.snapshot("github", "k")
            .unwrap()
            .unwrap()
            .error
            .as_deref(),
        Some("refused: y")
    );
    assert!(!db.put_snapshot("github", "k", "{}", 40).unwrap());
    let s = db.snapshot("github", "k").unwrap().unwrap();
    assert_eq!(
        (s.error, s.error_at_ms, s.fetched_at_ms),
        (None, None, Some(40))
    );
}

#[test]
fn a_first_failure_makes_a_row_with_an_error_and_no_body() {
    let db = open("db_snapshot_first_failure");
    db.snapshot_failed("github", "k", "unavailable: x", 5)
        .unwrap();
    let s = db.snapshot("github", "k").unwrap().unwrap();
    assert_eq!((s.body, s.fetched_at_ms), (None, None));
    assert_eq!(
        (s.error.as_deref(), s.error_at_ms),
        (Some("unavailable: x"), Some(5))
    );
    // The first answer fills it in, and counts as a change.
    assert!(db.put_snapshot("github", "k", "1", 6).unwrap());
    assert_eq!(db.snapshot("github", "k").unwrap().unwrap().error, None);
}

#[test]
fn the_snapshot_table_refuses_rows_that_break_its_checks() {
    let path = common::test_dir("db_snapshot_checks").join("hub.sqlite3");
    Db::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();
    let insert = |body: &str, fetched: &str, error: &str, at: &str| {
        conn.execute(
            &format!(
                "INSERT INTO snapshots (source, key, body, fetched_at_ms, error, error_at_ms) \
                 VALUES ('s', lower(hex(randomblob(8))), {body}, {fetched}, {error}, {at})"
            ),
            [],
        )
    };
    // A body with no fetch time, and the reverse.
    assert!(insert("'x'", "NULL", "NULL", "NULL").is_err());
    assert!(insert("NULL", "1", "NULL", "NULL").is_err());
    // An error with no time, and the reverse.
    assert!(insert("'x'", "1", "'e'", "NULL").is_err());
    assert!(insert("'x'", "1", "NULL", "2").is_err());
    // Neither a body nor an error.
    assert!(insert("NULL", "NULL", "NULL", "NULL").is_err());
    // The legal shapes.
    assert!(insert("'x'", "1", "NULL", "NULL").is_ok());
    assert!(insert("'x'", "1", "'e'", "2").is_ok());
    assert!(insert("NULL", "NULL", "'e'", "2").is_ok());
}

#[test]
fn pruning_deletes_only_the_rows_of_one_source_that_are_not_kept() {
    let db = open("db_snapshot_prune");
    for k in ["a", "b", "c"] {
        db.put_snapshot("github", k, "1", 1).unwrap();
    }
    db.snapshot_failed("github", "d", "e", 1).unwrap();
    db.put_snapshot("other", "a", "1", 1).unwrap();
    let gone = db
        .prune_snapshots("github", &["a".into(), "c".into(), "zz".into()])
        .unwrap();
    assert_eq!(gone, 2);
    let keys: Vec<_> = db
        .snapshots("github")
        .unwrap()
        .into_iter()
        .map(|s| s.key)
        .collect();
    assert_eq!(keys, ["a", "c"]);
    assert_eq!(db.snapshots("other").unwrap().len(), 1);
    assert_eq!(db.prune_snapshots("github", &[]).unwrap(), 2);
}

#[test]
fn event_ids_are_taken_in_blocks_and_survive_a_reopen() {
    let dir = common::test_dir("db_event_ids");
    let path = dir.join("hub.sqlite3");
    let db = Db::open(&path).unwrap();
    assert_eq!(db.take_event_ids(1).unwrap(), 1);
    assert_eq!(db.take_event_ids(3).unwrap(), 2);
    assert_eq!(db.take_event_ids(1).unwrap(), 5);
    drop(db);
    let db = Db::open(&path).unwrap();
    assert_eq!(db.take_event_ids(2).unwrap(), 6);
    let conn = Connection::open(&path).unwrap();
    let stored: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'stream.last_event_id'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, "7");
}

#[test]
fn a_corrupt_or_full_event_counter_is_an_error_that_names_the_key() {
    let dir = common::test_dir("db_event_ids_bad");
    let path = dir.join("hub.sqlite3");
    let db = Db::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();
    for bad in ["x1", "-3", ""] {
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('stream.last_event_id', ?1) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [bad],
        )
        .unwrap();
        let e = db.take_event_ids(1).unwrap_err();
        assert!(e.contains("stream.last_event_id"), "{e}");
        assert!(bad.is_empty() || !e.contains(bad), "{e}");
    }
    conn.execute(
        "UPDATE meta SET value = ?1 WHERE key = 'stream.last_event_id'",
        [u64::MAX.to_string()],
    )
    .unwrap();
    assert!(db.take_event_ids(1).unwrap_err().contains("overflow"));
    conn.execute(
        "UPDATE meta SET value = ?1 WHERE key = 'stream.last_event_id'",
        [(u64::MAX - 1).to_string()],
    )
    .unwrap();
    assert!(db.take_event_ids(5).unwrap_err().contains("overflow"));
}

#[test]
fn all_snapshots_are_ordered_by_source_then_key() {
    let db = open("db_all_snapshots");
    db.put_snapshot("b", "a", "1", 1).unwrap();
    db.put_snapshot("a", "z", "1", 1).unwrap();
    db.put_snapshot("a", "y", "1", 1).unwrap();
    let all: Vec<_> = db
        .all_snapshots()
        .unwrap()
        .into_iter()
        .map(|s| (s.source, s.key))
        .collect();
    let want = [("a", "y"), ("a", "z"), ("b", "a")];
    assert_eq!(all, want.map(|(a, b)| (a.to_string(), b.to_string())));
}

#[test]
fn the_change_watch_moves_on_a_new_body_and_a_prune_only() {
    let db = open("db_watch");
    let mut rx = db.subscribe_changes();
    let moved = |rx: &mut tokio::sync::watch::Receiver<u64>| {
        rx.has_changed().unwrap() && {
            rx.borrow_and_update();
            true
        }
    };
    assert!(!moved(&mut rx));
    db.put_snapshot("github", "k", "1", 1).unwrap();
    assert!(moved(&mut rx));
    db.put_snapshot("github", "k", "1", 2).unwrap();
    assert!(!moved(&mut rx), "same body");
    db.snapshot_failed("github", "k", "unavailable: x", 3)
        .unwrap();
    assert!(!moved(&mut rx), "a failure");
    db.put_snapshot("github", "k", "2", 4).unwrap();
    assert!(moved(&mut rx));
    assert_eq!(db.prune_snapshots("github", &["k".to_string()]).unwrap(), 0);
    assert!(!moved(&mut rx), "a prune that deleted nothing");
    assert_eq!(db.prune_snapshots("github", &[]).unwrap(), 1);
    assert!(moved(&mut rx));
}

// ---- P2-01: migration 4, the audit table ----

fn sha256_hex_of(text: &str) -> String {
    common::hex(ring::digest::digest(&ring::digest::SHA256, text.as_bytes()).as_ref())
}

#[test]
fn entries_one_to_ten_are_unchanged_and_migration_eleven_is_the_bumps() {
    // The digests of entries 1 to 7 as they shipped (entry 4 in v0.3.0).
    let shipped = [
        "c65e8738afb639bd91e3e112008e572216209da0b26799638885f80f5f80f0d8",
        "02447895c85970b121c59536bac9c920ee8c6b944cf97a8e723dc17877b717bf",
        "eb24f77d7f25fd91a813d44f7b4877ca92917ec455949c6652f1c07a05d3827c",
        "fad44c13c83a496061eeb761cfc8601056064b8a9474572c96325befa7cb54f4",
        "5b78bf09a317ee4ef0e09918d6ced7ddebc28fb0eb3cef2f314fa7ee6edae172",
        "d530efeaef9a74f628300239d3accc8ceea5a4ad995c6198952eccfa97ab7dd7",
        "fc9573d0934c06b9b3649bd97fa1687f573fe062a9e66ec6949b7db027cfd350",
    ];
    assert_eq!(MIGRATIONS.len(), 11);
    let have: Vec<String> = MIGRATIONS[..7].iter().map(|m| sha256_hex_of(m)).collect();
    assert_eq!(have, shipped);
    assert!(MIGRATIONS[3].starts_with("CREATE TABLE audit "));
    assert!(MIGRATIONS[4].starts_with("CREATE TABLE dispatches "));
    assert!(MIGRATIONS[5].starts_with("CREATE TABLE discord_outbox "));
    assert!(MIGRATIONS[6].starts_with("CREATE TABLE storage_rollups "));
    assert!(MIGRATIONS[7].starts_with("CREATE TABLE traffic_rollups "));
    assert!(MIGRATIONS[8].starts_with("CREATE TABLE releases "));
    assert!(MIGRATIONS[9].starts_with("CREATE TABLE prereleases "));
    assert!(MIGRATIONS[10].starts_with("CREATE TABLE bumps "));
    assert_eq!(
        sha256_hex_of(MIGRATIONS[9]),
        "b21d6a7c05461250d2b9d5226352b7b5cb8044428f34f9ea65e3c2a43e37e848",
        "migration 10 changed"
    );
    assert_eq!(
        sha256_hex_of(MIGRATIONS[8]),
        "e348a6ec990fcec735cba0cb84706dfdc7ea18f2d67e1db8bac0530c1fad4584",
        "migration 9 changed"
    );
    // Entry 8's digest, computed from main before migration 9 was added.
    assert_eq!(
        sha256_hex_of(MIGRATIONS[7]),
        "bc1cbf6e6969051bc8fc112d505cf00a0f83358e29087d8cd1167211843ad4e1",
        "migration 8 changed"
    );
}

#[test]
fn migration_eight_applies_on_a_version_seven_file_and_keeps_the_storage_rollups() {
    let dir = common::test_dir("db_traffic_migrate");
    let path = dir.join("hub.sqlite3");
    {
        let mut c = Connection::open(&path).unwrap();
        migrate_with(&mut c, &MIGRATIONS[..7]).unwrap();
        assert_eq!(version(&c), 7);
        c.execute(
            "INSERT INTO storage_rollups (provider, bucket, grain, start_ms, end_ms, hours, \
             bytes, objects, download_bytes, upload_bytes, operations, updated_at_ms) \
             VALUES ('r2', 'abc', 'hour', 0, 1000, 1, 1, 1, 0, 0, '{}', 1)",
            [],
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    let c = Connection::open(&path).unwrap();
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM storage_rollups"), 1);
    assert_eq!(n("SELECT count(*) FROM traffic_rollups"), 0);
}

#[test]
fn migration_nine_applies_on_a_version_eight_file_and_keeps_the_rollups() {
    let dir = common::test_dir("db_releases_migrate");
    let path = dir.join("hub.sqlite3");
    {
        let mut c = Connection::open(&path).unwrap();
        migrate_with(&mut c, &MIGRATIONS[..8]).unwrap();
        assert_eq!(version(&c), 8);
        c.execute(
            "INSERT INTO storage_rollups (provider, bucket, grain, start_ms, end_ms, hours, \
             bytes, objects, download_bytes, upload_bytes, operations, updated_at_ms) \
             VALUES ('r2', 'abc', 'hour', 0, 1000, 1, 1, 1, 0, 0, '{}', 1)",
            [],
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    let c = Connection::open(&path).unwrap();
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM storage_rollups"), 1);
    assert_eq!(n("SELECT count(*) FROM releases"), 0);
}

#[test]
fn the_releases_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_releases_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    let rid = "r".repeat(16);
    let insert = |id: &str, tag: &str, commit: &str, state: &str, notes: Option<&str>| {
        c.execute(
            "INSERT INTO releases (request_id, service, tag, commit_id, state, notes, \
             created_at_ms, updated_at_ms) VALUES (?1, 'svc', ?2, ?3, ?4, ?5, 1, 1)",
            rusqlite::params![id, tag, commit, state, notes],
        )
    };
    let c40 = "ab".repeat(20);
    assert!(insert(&rid, "v1.0.0", &c40, "tagged", None).is_ok());
    assert!(insert(&rid, "v1.0.1", &c40, "tagged", None).is_err());
    let r2 = "s".repeat(16);
    assert!(insert(&r2, "", &c40, "tagged", None).is_err());
    assert!(insert(&r2, "v1", &"AB".repeat(20), "tagged", None).is_err());
    assert!(insert(&r2, "v1", &"ab".repeat(19), "tagged", None).is_err());
    assert!(insert(&r2, "v1", &c40, "done", None).is_err());
    assert!(insert(&r2, "v1", &c40, "tagged", Some(&"é".repeat(8000))).is_ok());
    let r3 = "t".repeat(16);
    assert!(insert(&r3, "v1", &c40, "tagged", Some(&"é".repeat(8001))).is_err());
    // One tagging or unconfirmed row for a service.
    let (a, b) = ("u".repeat(16), "v".repeat(16));
    assert!(insert(&a, "v2", &c40, "tagging", None).is_ok());
    assert!(insert(&b, "v3", &c40, "unconfirmed", None).is_err());
    assert!(insert(&b, "v3", &c40, "refused", None).is_ok());
}

#[test]
fn the_traffic_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_traffic_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    // zone, grain, start, end, hours, requests, bytes, 1xx, 2xx, 3xx, 4xx, 5xx, other
    let insert =
        |z: &str, g: &str, s: i64, e: i64, h: i64, v: [i64; 8]| {
            c.execute(
            "INSERT INTO traffic_rollups (zone, grain, start_ms, end_ms, hours, requests, bytes, \
             status_1xx, status_2xx, status_3xx, status_4xx, status_5xx, status_other, \
             updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1)",
            rusqlite::params![z, g, s, e, h, v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]],
        )
        };
    let zone = "ab12".repeat(8);
    let zeros = [0i64; 8];
    assert!(insert(&zone, "hour", 0, 1000, 1, zeros).is_ok());
    // The key is (zone, grain, start).
    assert!(insert(&zone, "hour", 0, 1000, 1, zeros).is_err());
    assert!(insert(&zone, "day", 0, 1000, 24, zeros).is_ok());
    // A bad zone: short, long, upper-case, not hex.
    assert!(insert(&"ab12".repeat(7), "hour", 5, 6, 1, zeros).is_err());
    assert!(insert(&"ab12".repeat(9), "hour", 5, 6, 1, zeros).is_err());
    assert!(insert(&"AB12".repeat(8), "hour", 5, 6, 1, zeros).is_err());
    assert!(insert(&"zz12".repeat(8), "hour", 5, 6, 1, zeros).is_err());
    assert!(insert(&zone, "week", 5, 6, 1, zeros).is_err());
    assert!(insert(&zone, "hour", -1, 6, 1, zeros).is_err());
    assert!(insert(&zone, "hour", 5, 5, 1, zeros).is_err());
    assert!(insert(&zone, "day", 5, 6, 0, zeros).is_err());
    assert!(insert(&zone, "day", 5, 6, 25, zeros).is_err());
    // An hour row is one hour.
    assert!(insert(&zone, "hour", 7, 8, 2, zeros).is_err());
    // No negative count, in any of the eight columns.
    for i in 0..8 {
        let mut v = zeros;
        v[i] = -1;
        assert!(insert(&zone, "hour", 9, 10, 1, v).is_err(), "column {i}");
    }
}

#[test]
fn migration_five_applies_on_a_version_four_file_and_keeps_what_it_holds() {
    let dir = common::test_dir("db_dispatches_migrate");
    let path = dir.join("hub.sqlite3");
    {
        let mut c = Connection::open(&path).unwrap();
        migrate_with(&mut c, &MIGRATIONS[..4]).unwrap();
        assert_eq!(version(&c), 4);
        c.execute(
            "INSERT INTO passkeys (credential_id, public_key, sign_count, created_at_ms) \
             VALUES (x'01', zeroblob(65), 0, 1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO audit (at_ms, route, action, outcome, summary) \
             VALUES (1, '/x', 'x', 'allowed', '{}')",
            [],
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    assert_eq!(db.passkey_count().unwrap(), 1);
    let c = Connection::open(&path).unwrap();
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM audit"), 1);
    assert_eq!(n("SELECT count(*) FROM dispatches"), 0);
}

#[test]
fn the_dispatches_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_dispatches_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    let insert = |id: &str, service: &str, env: &str, state: &str, run: Option<i64>| {
        c.execute(
            "INSERT INTO dispatches (request_id, service, env, version, state, run_id, \
             created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, 'v1.0.0', ?4, ?5, 1, 1)",
            rusqlite::params![id, service, env, state, run],
        )
    };
    let id = |n: u32| format!("req-{n:016}");
    assert!(insert(&id(1), "svc", "staging", "live", Some(5)).is_ok());
    assert!(insert("short", "svc", "staging", "live", None).is_err());
    assert!(insert(&"a".repeat(65), "svc", "staging", "live", None).is_err());
    assert!(insert("has_underscore_0123456789", "svc", "staging", "live", None).is_err());
    assert!(insert(&id(2), "", "staging", "live", None).is_err());
    assert!(insert(&id(2), &"s".repeat(64), "staging", "live", None).is_err());
    assert!(insert(&id(2), "svc", "dev", "live", None).is_err());
    assert!(insert(&id(2), "svc", "staging", "unknown", None).is_err());
    assert!(insert(&id(2), "svc", "staging", "live", Some(0)).is_err());
    // The same id is refused, and one live row for a service and environment.
    assert!(insert(&id(1), "svc", "prod", "live", None).is_err());
    assert!(insert(&id(3), "svc", "staging", "queued", Some(6)).is_ok());
    assert!(insert(&id(4), "svc", "staging", "dispatching", None).is_err());
    assert!(insert(&id(4), "svc", "prod", "dispatching", None).is_ok());
    assert!(insert(&id(5), "svc", "staging", "failed", Some(7)).is_ok());
}

#[test]
fn migration_four_applies_on_a_version_three_file() {
    let dir = common::test_dir("db_audit_migrate");
    let path = dir.join("hub.sqlite3");
    {
        let mut c = Connection::open(&path).unwrap();
        migrate_with(&mut c, &MIGRATIONS[..3]).unwrap();
        assert_eq!(version(&c), 3);
        c.execute(
            "INSERT INTO passkeys (credential_id, public_key, sign_count, created_at_ms) \
             VALUES (x'01', zeroblob(65), 0, 1)",
            [],
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    assert_eq!(db.passkey_count().unwrap(), 1);
    let c = Connection::open(&path).unwrap();
    let n: i64 = c
        .query_row("SELECT count(*) FROM audit", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn the_audit_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_audit_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    let insert = |outcome: &str, reason: Option<&str>, status: Option<i64>, summary: &str| {
        c.execute(
            "INSERT INTO audit (at_ms, who, route, action, outcome, reason, status, summary) \
             VALUES (1, NULL, '/x', 'x', ?1, ?2, ?3, ?4)",
            rusqlite::params![outcome, reason, status, summary],
        )
    };
    assert!(insert("allowed", None, Some(200), "{}").is_ok());
    assert!(insert("unfinished", None, None, "{}").is_ok());
    assert!(insert("refused", Some("csrf"), Some(403), "{}").is_ok());
    // A refusal needs a reason, and only a refusal has one.
    assert!(insert("refused", None, Some(403), "{}").is_err());
    assert!(insert("allowed", Some("csrf"), Some(200), "{}").is_err());
    // The reason is a lower-case word.
    assert!(insert("refused", Some("Bad Reason"), Some(403), "{}").is_err());
    assert!(insert("refused", Some("a1"), Some(403), "{}").is_err());
    assert!(insert("refused", Some(&"a".repeat(33)), Some(403), "{}").is_err());
    assert!(insert("nope", None, None, "{}").is_err());
    assert!(insert("allowed", None, Some(99), "{}").is_err());
    assert!(insert("allowed", None, Some(600), "{}").is_err());
    assert!(insert("allowed", None, None, &"x".repeat(513)).is_err());
    assert!(
        c.execute(
            "INSERT INTO audit (at_ms, route, action, outcome, summary) \
             VALUES (1, '', 'x', 'allowed', '{}')",
            [],
        )
        .is_err()
    );
}

#[test]
fn forgetting_passkeys_keeps_the_audit_rows() {
    let dir = common::test_dir("db_audit_forget");
    let path = dir.join("hub.sqlite3");
    let db = Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    c.execute(
        "INSERT INTO passkeys (credential_id, public_key, sign_count, created_at_ms) \
         VALUES (x'01', zeroblob(65), 0, 1)",
        [],
    )
    .unwrap();
    let id: i64 = c
        .query_row("SELECT id FROM passkeys", [], |r| r.get(0))
        .unwrap();
    c.execute(
        "INSERT INTO audit (at_ms, who, route, action, outcome, summary) \
         VALUES (1, ?1, '/x', 'x', 'allowed', '{}')",
        [id],
    )
    .unwrap();
    assert_eq!(db.forget_passkeys().unwrap(), (1, 0));
    let n: i64 = c
        .query_row("SELECT count(*) FROM audit WHERE who = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn migration_six_applies_on_a_version_five_file_and_keeps_the_dispatches() {
    let dir = common::test_dir("db_outbox_migrate");
    let path = dir.join("hub.sqlite3");
    {
        let mut c = Connection::open(&path).unwrap();
        migrate_with(&mut c, &MIGRATIONS[..5]).unwrap();
        assert_eq!(version(&c), 5);
        c.execute(
            "INSERT INTO dispatches (request_id, service, env, version, state, run_id, \
             created_at_ms, updated_at_ms) VALUES ('req-0000000000000001', 'svc', 'staging', \
             'v1.0.0', 'live', 5, 1, 1)",
            [],
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    let c = Connection::open(&path).unwrap();
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM dispatches"), 1);
    assert_eq!(n("SELECT count(*) FROM discord_outbox"), 0);
}

#[test]
fn migration_seven_applies_on_a_version_six_file_and_keeps_what_it_holds() {
    let dir = common::test_dir("db_rollups_migrate");
    let path = dir.join("hub.sqlite3");
    {
        let mut c = Connection::open(&path).unwrap();
        migrate_with(&mut c, &MIGRATIONS[..6]).unwrap();
        assert_eq!(version(&c), 6);
        c.execute(
            "INSERT INTO discord_outbox (request_id, state, body, queued_at_ms, next_at_ms) \
             VALUES ('req-0000000000000001', 'live', 'a line', 1, 1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO dispatches (request_id, service, env, version, state, run_id, \
             created_at_ms, updated_at_ms) VALUES ('req-0000000000000001', 'svc', 'staging', \
             'v1.0.0', 'live', 5, 1, 1)",
            [],
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    let c = Connection::open(&path).unwrap();
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM dispatches"), 1);
    assert_eq!(n("SELECT count(*) FROM discord_outbox"), 1);
    assert_eq!(n("SELECT count(*) FROM storage_rollups"), 0);
}

#[test]
fn the_rollup_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_rollup_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    // provider, bucket, grain, start, end, hours, bytes, objects, down, up, operations
    let insert = |p: &str,
                  b: &str,
                  g: &str,
                  s: i64,
                  e: i64,
                  h: i64,
                  bytes: Option<i64>,
                  objects: Option<i64>,
                  down: i64,
                  up: i64,
                  ops: &str| {
        c.execute(
            "INSERT INTO storage_rollups (provider, bucket, grain, start_ms, end_ms, hours, \
             bytes, objects, download_bytes, upload_bytes, operations, updated_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1)",
            rusqlite::params![p, b, g, s, e, h, bytes, objects, down, up, ops],
        )
    };
    let good = |b: &str, g: &str, s: i64, h: i64| {
        insert("r2", b, g, s, s + 1000, h, Some(1), Some(1), 0, 0, "{}")
    };
    assert!(good("abc", "hour", 0, 1).is_ok());
    // The key is (provider, bucket, grain, start).
    assert!(good("abc", "hour", 0, 1).is_err());
    assert!(good("abc", "day", 0, 24).is_ok());
    assert!(good("eu_my-bucket", "hour", 0, 1).is_ok());
    assert!(good("ab", "hour", 0, 1).is_err());
    assert!(good("Abc", "hour", 0, 1).is_err());
    assert!(good("a.bc", "hour", 0, 1).is_err());
    assert!(good(&"a".repeat(81), "hour", 0, 1).is_err());
    assert!(good(&"a".repeat(80), "hour", 0, 1).is_ok());
    assert!(good("abc", "week", 1, 1).is_err());
    assert!(good("abc", "hour", -1, 1).is_err());
    assert!(good("abc", "hour", 5, 0).is_err());
    assert!(good("abc", "day", 5, 25).is_err());
    // An hour row is one hour.
    assert!(good("abc", "hour", 7, 2).is_err());
    assert!(insert("b2", "abc", "hour", 9, 10, 1, Some(1), Some(1), 0, 0, "{}").is_err());
    assert!(insert("r2", "abc", "hour", 11, 11, 1, Some(1), Some(1), 0, 0, "{}").is_err());
    assert!(
        insert(
            "r2",
            "abc",
            "hour",
            13,
            14,
            1,
            Some(-1),
            Some(1),
            0,
            0,
            "{}"
        )
        .is_err()
    );
    assert!(
        insert(
            "r2",
            "abc",
            "hour",
            15,
            16,
            1,
            Some(1),
            Some(-1),
            0,
            0,
            "{}"
        )
        .is_err()
    );
    assert!(
        insert(
            "r2",
            "abc",
            "hour",
            17,
            18,
            1,
            Some(1),
            Some(1),
            -1,
            0,
            "{}"
        )
        .is_err()
    );
    assert!(
        insert(
            "r2",
            "abc",
            "hour",
            19,
            20,
            1,
            Some(1),
            Some(1),
            0,
            -1,
            "{}"
        )
        .is_err()
    );
    // Not known: both are NULL, never one.
    assert!(insert("r2", "abc", "hour", 21, 22, 1, None, None, 0, 0, "{}").is_ok());
    assert!(insert("r2", "abc", "hour", 23, 24, 1, None, Some(1), 0, 0, "{}").is_err());
    assert!(insert("r2", "abc", "hour", 25, 26, 1, Some(1), None, 0, 0, "{}").is_err());
    assert!(insert("r2", "abc", "hour", 27, 28, 1, Some(1), Some(1), 0, 0, "").is_err());
    assert!(
        insert(
            "r2",
            "abc",
            "hour",
            29,
            30,
            1,
            Some(1),
            Some(1),
            0,
            0,
            &format!("{{{}}}", "x".repeat(16383))
        )
        .is_err()
    );
}

#[test]
fn the_outbox_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_outbox_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    let insert = |id: &str, state: &str, body: &str| {
        c.execute(
            "INSERT INTO discord_outbox (request_id, state, body, queued_at_ms, next_at_ms) \
             VALUES (?1, ?2, ?3, 1, 1)",
            rusqlite::params![id, state, body],
        )
    };
    let id = |n: u32| format!("req-{n:016}");
    assert!(insert(&id(1), "live", "a line").is_ok());
    // One row for each request id and state.
    assert!(insert(&id(1), "live", "again").is_err());
    assert!(insert(&id(1), "failed", "another state").is_ok());
    assert!(insert("short", "live", "x").is_err());
    assert!(insert("has_underscore_0123456789", "live", "x").is_err());
    assert!(insert(&id(2), "queued", "x").is_err());
    assert!(insert(&id(2), "refused", "x").is_err());
    assert!(insert(&id(2), "live", "").is_err());
    assert!(insert(&id(2), "live", &"x".repeat(2001)).is_err());
    assert!(insert(&id(2), "rolled_back", &"x".repeat(2000)).is_ok());
    let update = |sql: &str| c.execute(sql, []);
    assert!(update("UPDATE discord_outbox SET attempts = -1 WHERE id = 1").is_err());
    assert!(update("UPDATE discord_outbox SET outcome = 'other' WHERE id = 1").is_err());
    // A done row has a time and a pending row has none.
    assert!(update("UPDATE discord_outbox SET outcome = 'sent' WHERE id = 1").is_err());
    assert!(update("UPDATE discord_outbox SET done_at_ms = 5 WHERE id = 1").is_err());
    assert!(
        update("UPDATE discord_outbox SET outcome = 'given_up', done_at_ms = 5 WHERE id = 1")
            .is_ok()
    );
}

// ---- migration 10: the prereleases table ----

#[test]
fn the_prereleases_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_prereleases_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    let c40 = "ab".repeat(20);
    let insert = |id: &str, service: &str, commit: &str, version: &str, state: &str| {
        c.execute(
            "INSERT INTO prereleases (request_id, service, commit_id, version, state, \
             created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, 1, 1)",
            rusqlite::params![id, service, commit, version, state],
        )
    };
    let id = |n: u32| format!("req-{n:016}");
    assert!(insert(&id(1), "svc", &c40, "0.1.0", "refused").is_ok());
    assert!(insert(&id(1), "svc", &c40, "0.1.0", "refused").is_err());
    assert!(insert("short", "svc", &c40, "0.1.0", "refused").is_err());
    assert!(insert(&id(2), "", &c40, "0.1.0", "refused").is_err());
    assert!(insert(&id(2), "svc", &"AB".repeat(20), "0.1.0", "refused").is_err());
    assert!(insert(&id(2), "svc", &"ab".repeat(19), "0.1.0", "refused").is_err());
    assert!(insert(&id(2), "svc", &c40, "", "refused").is_err());
    assert!(insert(&id(2), "svc", &c40, &"1".repeat(65), "refused").is_err());
    assert!(insert(&id(2), "svc", &c40, "0.1.0", "done").is_err());
    for state in ["published", "not_published", "failed", "lost"] {
        assert!(
            insert(&id(3), "svc", &c40, "0.1.0", state).is_ok(),
            "{state}"
        );
        c.execute("DELETE FROM prereleases WHERE request_id = ?1", [id(3)])
            .unwrap();
    }
    // One live row for a service, in any of the four live states.
    assert!(insert(&id(4), "svc", &c40, "0.1.0", "waiting").is_ok());
    for state in ["dispatching", "queued", "waiting", "running"] {
        assert!(
            insert(&id(5), "svc", &c40, "0.1.0", state).is_err(),
            "{state}"
        );
    }
    assert!(insert(&id(5), "other", &c40, "0.1.0", "running").is_ok());
    let update = |sql: &str| c.execute(sql, []);
    assert!(update("UPDATE prereleases SET run_id = 0 WHERE request_id = 'x'").is_ok());
    assert!(update("UPDATE prereleases SET run_id = 0").is_err());
    assert!(update("UPDATE prereleases SET passes = -1").is_err());
    assert!(update("UPDATE prereleases SET misses = -1").is_err());
    assert!(update("UPDATE prereleases SET tag = ''").is_err());
    assert!(update("UPDATE prereleases SET prior_tag = ''").is_err());
    assert!(update("UPDATE prereleases SET run_commit_id = 'zz'").is_err());
    assert!(
        update(&format!(
            "UPDATE prereleases SET answer_body = '{}'",
            "x".repeat(1025)
        ))
        .is_err()
    );
}

#[test]
fn prerelease_rows_are_recovered_and_the_old_ones_pruned() {
    let db = Db::open(&common::test_dir("db_prereleases_prune").join("hub.sqlite3")).unwrap();
    let c40 = "ab".repeat(20);
    let id = |n: u32| format!("req-{n:016}");
    let new = |n: u32, now: u64| {
        db.prerelease_insert(&id(n), "svc", &c40, "0.1.0", None, None, now)
            .unwrap()
    };
    use hub::release::prerelease::PreInserted;
    assert!(matches!(new(1, 1_000), PreInserted::New));
    assert!(matches!(new(2, 1_001), PreInserted::Live));
    assert!(matches!(new(1, 1_002), PreInserted::Repeat(_)));
    assert_eq!(db.prerelease_recover(2_000).unwrap(), 1);
    let row = db.prerelease_get(&id(1)).unwrap().unwrap();
    assert_eq!(row.state, "lost");
    assert_eq!(row.answer_status, Some(502));
    assert!(db.prerelease_live().unwrap().is_empty());
    // A final row older than 90 days goes with the next insert.
    let later = 100 * 24 * 60 * 60 * 1000;
    assert!(matches!(new(3, later), PreInserted::New));
    assert!(db.prerelease_get(&id(1)).unwrap().is_none());
    assert_eq!(
        db.prerelease_latest("svc").unwrap().unwrap().request_id,
        id(3)
    );
}

// ---- migration 11: the bumps table ----

#[test]
fn the_bumps_table_refuses_rows_that_break_its_checks() {
    let dir = common::test_dir("db_bumps_checks");
    let path = dir.join("hub.sqlite3");
    Db::open(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    let c40 = "ab".repeat(20);
    let insert = |id: &str, service: &str, commit: &str, version: &str, state: &str| {
        c.execute(
            "INSERT INTO bumps (request_id, service, version, commit_id, branch, state, \
             created_at_ms, updated_at_ms) VALUES (?1, ?2, ?4, ?3, 'release-bump/v0.1.0', ?5, 1, 1)",
            rusqlite::params![id, service, commit, version, state],
        )
    };
    let id = |n: u32| format!("req-{n:016}");
    assert!(insert(&id(1), "svc", &c40, "0.1.0", "failed").is_ok());
    assert!(insert(&id(1), "svc", &c40, "0.1.0", "failed").is_err());
    assert!(insert("short", "svc", &c40, "0.1.0", "failed").is_err());
    assert!(insert(&id(2), "", &c40, "0.1.0", "failed").is_err());
    assert!(insert(&id(2), "svc", &"AB".repeat(20), "0.1.0", "failed").is_err());
    assert!(insert(&id(2), "svc", &c40, "0.1.0", "done").is_err());
    for state in ["merged", "closed", "failed", "lost"] {
        assert!(
            insert(&id(3), "svc", &c40, "0.1.0", state).is_ok(),
            "{state}"
        );
        c.execute("DELETE FROM bumps WHERE request_id = ?1", [id(3)])
            .unwrap();
    }
    // One row for a service that is being opened or open.
    assert!(insert(&id(4), "svc", &c40, "0.1.0", "open").is_ok());
    for state in ["opening", "open"] {
        assert!(
            insert(&id(5), "svc", &c40, "0.1.0", state).is_err(),
            "{state}"
        );
    }
    assert!(insert(&id(5), "other", &c40, "0.1.0", "opening").is_ok());
    let update = |sql: &str| c.execute(sql, []);
    assert!(update("UPDATE bumps SET pr_number = 0").is_err());
    assert!(update("UPDATE bumps SET failed_step = 'merge'").is_err());
    assert!(update("UPDATE bumps SET checks = 'green'").is_err());
    assert!(update("UPDATE bumps SET branch_left = 2").is_err());
    assert!(update("UPDATE bumps SET misses = -1").is_err());
    assert!(update("UPDATE bumps SET bump_commit_id = 'zz'").is_err());
    assert!(update("UPDATE bumps SET failed_step = 'compare', checks = 'passing'").is_ok());
    assert!(
        update(&format!(
            "UPDATE bumps SET answer_body = '{}'",
            "x".repeat(1025)
        ))
        .is_err()
    );
}

#[test]
fn bump_rows_are_recovered_and_the_old_ones_pruned() {
    use hub::release::bump::BumpInserted;
    let db = Db::open(&common::test_dir("db_bumps_prune").join("hub.sqlite3")).unwrap();
    let c40 = "ab".repeat(20);
    let id = |n: u32| format!("req-{n:016}");
    let new = |n: u32, now: u64| {
        db.bump_insert(
            &id(n),
            "svc",
            "0.1.0",
            &c40,
            "release-bump/v0.1.0",
            None,
            now,
        )
        .unwrap()
    };
    assert!(matches!(new(1, 1_000), BumpInserted::New));
    assert!(matches!(new(2, 1_001), BumpInserted::Live));
    assert!(matches!(new(1, 1_002), BumpInserted::Repeat(_)));
    assert_eq!(db.bump_recover(2_000).unwrap(), 1);
    let row = db.bump_get(&id(1)).unwrap().unwrap();
    assert_eq!(
        (row.state.as_str(), row.answer_status, row.branch_left),
        ("lost", Some(502), true)
    );
    assert!(row.answer_body.unwrap().contains("branch"));
    assert!(db.bump_open_rows().unwrap().is_empty());
    assert!(db.bump_live_for("svc").unwrap().is_none());
    // Only a row that is `opening` takes an answer, and only an `open` row is followed.
    assert!(
        db.bump_answered(&id(1), "open", Some(3), None, None, false, 201, "{}", 3_000)
            .is_err()
    );
    let later = 100 * 24 * 60 * 60 * 1000;
    assert!(matches!(new(3, later), BumpInserted::New));
    assert!(
        db.bump_get(&id(1)).unwrap().is_none(),
        "pruned after 90 days"
    );
    db.bump_answered(
        &id(3),
        "open",
        Some(3),
        Some(&c40),
        None,
        false,
        201,
        "{}",
        later + 1,
    )
    .unwrap();
    assert_eq!(db.bump_open_rows().unwrap().len(), 1);
    db.bump_follow(&id(3), "merged", Some("passing"), false, later + 2)
        .unwrap();
    db.bump_follow(&id(3), "closed", None, false, later + 3)
        .unwrap();
    let row = db.bump_latest("svc").unwrap().unwrap();
    assert_eq!(
        (row.state.as_str(), row.checks.as_deref()),
        ("merged", Some("passing"))
    );
}
