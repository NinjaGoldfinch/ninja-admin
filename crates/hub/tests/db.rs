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
