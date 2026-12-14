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
