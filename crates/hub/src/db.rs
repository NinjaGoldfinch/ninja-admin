//! One SQLite file with numbered migrations.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;

/// Never edit an entry that has shipped: only append. Version N is entry N-1.
pub const MIGRATIONS: &[&str] =
    &["CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;"];

/// Applies the pending migrations of `migrations`, each in its own transaction
/// that also sets `user_version`.
pub fn migrate_with(conn: &mut Connection, migrations: &[&str]) -> Result<(), String> {
    let current: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| format!("cannot read schema version: {e}"))?;
    let have = migrations.len() as i64;
    if current < 0 {
        return Err(format!(
            "database schema version {current} is not valid (it must not be negative)"
        ));
    }
    if current > have {
        return Err(format!(
            "database schema version {current} is newer than this binary ({have})"
        ));
    }
    for (i, sql) in migrations.iter().enumerate().skip(current as usize) {
        let version = i + 1;
        let tx = conn
            .transaction()
            .map_err(|e| format!("migration {version}: {e}"))?;
        tx.execute_batch(sql)
            .map_err(|e| format!("migration {version}: {e}"))?;
        tx.execute_batch(&format!("PRAGMA user_version = {version};"))
            .map_err(|e| format!("migration {version}: {e}"))?;
        tx.commit()
            .map_err(|e| format!("migration {version}: {e}"))?;
        tracing::info!(version, "applied migration");
    }
    Ok(())
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    started_at: String,
}

impl Db {
    /// Opens the file (it creates the file, not its directory) and migrates.
    pub fn open(path: &Path) -> Result<Db, String> {
        let name = path.display();
        let mut conn =
            Connection::open(path).map_err(|e| format!("cannot open database {name}: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| format!("database {name}: {e}"))?;
        migrate_with(&mut conn, MIGRATIONS).map_err(|e| format!("database {name}: {e}"))?;
        let started_at: String = conn
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ','now')", [], |r| {
                r.get(0)
            })
            .map_err(|e| format!("database {name}: {e}"))?;
        Ok(Db {
            conn: Arc::new(Mutex::new(conn)),
            started_at,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn started_at(&self) -> &str {
        &self.started_at
    }

    pub fn ping(&self) -> Result<(), String> {
        self.lock()
            .query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn schema_version(&self) -> Result<i64, String> {
        self.lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| e.to_string())
    }
}
