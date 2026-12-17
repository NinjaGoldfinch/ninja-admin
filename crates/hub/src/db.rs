//! One SQLite file with numbered migrations.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;
use tokio::sync::watch;

/// Never edit an entry that has shipped: only append. Version N is entry N-1.
pub const MIGRATIONS: &[&str] = &[
    "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;",
    // The last value of each source, with when it was fetched. A source that
    // has never answered has a row with an error and no body. Times are
    // milliseconds since the epoch.
    "CREATE TABLE snapshots (source TEXT NOT NULL, key TEXT NOT NULL, body TEXT, \
     fetched_at_ms INTEGER, error TEXT, error_at_ms INTEGER, PRIMARY KEY (source, key), \
     CHECK ((body IS NULL) = (fetched_at_ms IS NULL)), \
     CHECK ((error IS NULL) = (error_at_ms IS NULL)), \
     CHECK (body IS NOT NULL OR error IS NOT NULL)) STRICT;",
    // Sign-in (P1-07). A passkey holds the public half only. A session row holds
    // the SHA-256 of the session id, never the id. Times are milliseconds.
    "CREATE TABLE passkeys (id INTEGER PRIMARY KEY, \
     credential_id BLOB NOT NULL UNIQUE CHECK (length(credential_id) BETWEEN 1 AND 1023), \
     public_key BLOB NOT NULL CHECK (length(public_key) = 65), \
     sign_count INTEGER NOT NULL CHECK (sign_count >= 0), \
     created_at_ms INTEGER NOT NULL, last_used_at_ms INTEGER) STRICT; \
     CREATE TABLE sessions (id_hash BLOB PRIMARY KEY CHECK (length(id_hash) = 32), \
     passkey_id INTEGER NOT NULL REFERENCES passkeys (id) ON DELETE CASCADE, \
     created_at_ms INTEGER NOT NULL, last_seen_at_ms INTEGER NOT NULL, \
     step_up_at_ms INTEGER NOT NULL) STRICT;",
    // The audit log (P2-01). `who` is a passkey row id with no foreign key, so a
    // row outlives `--forget-passkeys`. Ids are never reused (AUTOINCREMENT).
    // A row's kind is (action, outcome, who IS NULL); each kind is pruned to its
    // newest rows by `audit.rs`.
    "CREATE TABLE audit (id INTEGER PRIMARY KEY AUTOINCREMENT, at_ms INTEGER NOT NULL, \
     who INTEGER, \
     route TEXT NOT NULL CHECK (length(route) BETWEEN 1 AND 64), \
     action TEXT NOT NULL CHECK (length(action) BETWEEN 1 AND 64), \
     outcome TEXT NOT NULL CHECK (outcome IN ('allowed','refused','unfinished')), \
     reason TEXT CHECK (reason IS NULL OR (length(reason) BETWEEN 1 AND 32 \
     AND reason NOT GLOB '*[^a-z_]*')), \
     status INTEGER CHECK (status IS NULL OR status BETWEEN 100 AND 599), \
     summary TEXT NOT NULL CHECK (length(summary) <= 512), \
     CHECK ((outcome = 'refused') = (reason IS NOT NULL))) STRICT; \
     CREATE INDEX audit_kind ON audit (action, outcome, (who IS NULL), id);",
    // Deploy dispatches (P2-03), keyed by the caller's request id so a repeat
    // starts nothing new. The unique index allows one live dispatch for each
    // service and environment. No token and no break-glass reason is stored.
    "CREATE TABLE dispatches (request_id TEXT PRIMARY KEY \
     CHECK (length(request_id) BETWEEN 16 AND 64 AND request_id NOT GLOB '*[^A-Za-z0-9-]*'), \
     service TEXT NOT NULL CHECK (length(service) BETWEEN 1 AND 63), \
     env TEXT NOT NULL CHECK (env IN ('staging','prod')), \
     version TEXT NOT NULL CHECK (length(version) BETWEEN 1 AND 64), \
     who INTEGER, \
     state TEXT NOT NULL CHECK (state IN ('dispatching','queued','waiting','deploying','live',\
     'failed','rolled_back','refused','lost')), \
     run_id INTEGER CHECK (run_id IS NULL OR run_id > 0), \
     answer_status INTEGER, \
     answer_body TEXT CHECK (answer_body IS NULL OR length(answer_body) <= 1024), \
     created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, finished_at_ms INTEGER) STRICT; \
     CREATE UNIQUE INDEX dispatches_one_live ON dispatches (service, env) \
     WHERE state IN ('dispatching','queued','waiting','deploying');",
    // Discord lines (P2-05). One line for each final state of a dispatch the
    // panel started, queued in the transaction that changes the state. `body`
    // is the rendered line only: the webhook URL is never stored. Times are
    // milliseconds.
    "CREATE TABLE discord_outbox (id INTEGER PRIMARY KEY AUTOINCREMENT, \
     request_id TEXT NOT NULL \
     CHECK (length(request_id) BETWEEN 16 AND 64 AND request_id NOT GLOB '*[^A-Za-z0-9-]*'), \
     state TEXT NOT NULL CHECK (state IN ('live','failed','rolled_back')), \
     body TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 2000), \
     queued_at_ms INTEGER NOT NULL, \
     attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0), \
     next_at_ms INTEGER NOT NULL, \
     outcome TEXT NOT NULL DEFAULT 'pending' CHECK (outcome IN ('pending','sent','given_up')), \
     done_at_ms INTEGER, \
     CHECK ((outcome = 'pending') = (done_at_ms IS NULL)), \
     UNIQUE (request_id, state)) STRICT; \
     CREATE INDEX discord_outbox_pending ON discord_outbox (outcome, id);",
    // Storage rollups (P4-02). One row for each bucket and each UTC hour, and
    // one for each bucket and UTC day made from its hours. `bytes` and `objects`
    // are NULL when Cloudflare sent no size for that hour. `operations` is a
    // JSON object of action type to count. Times are milliseconds.
    "CREATE TABLE storage_rollups (provider TEXT NOT NULL CHECK (provider IN ('r2')), \
     bucket TEXT NOT NULL CHECK (length(bucket) BETWEEN 3 AND 80 AND bucket NOT GLOB '*[^a-z0-9_-]*'), \
     grain TEXT NOT NULL CHECK (grain IN ('hour','day')), \
     start_ms INTEGER NOT NULL CHECK (start_ms >= 0), \
     end_ms INTEGER NOT NULL CHECK (end_ms > start_ms), \
     hours INTEGER NOT NULL CHECK (hours BETWEEN 1 AND 24), \
     bytes INTEGER CHECK (bytes IS NULL OR bytes >= 0), \
     objects INTEGER CHECK (objects IS NULL OR objects >= 0), \
     download_bytes INTEGER NOT NULL CHECK (download_bytes >= 0), \
     upload_bytes INTEGER NOT NULL CHECK (upload_bytes >= 0), \
     operations TEXT NOT NULL CHECK (length(operations) BETWEEN 2 AND 16384), \
     updated_at_ms INTEGER NOT NULL, \
     CHECK ((bytes IS NULL) = (objects IS NULL)), \
     CHECK (grain = 'day' OR hours = 1), \
     PRIMARY KEY (provider, bucket, grain, start_ms)) STRICT; \
     CREATE INDEX storage_rollups_age ON storage_rollups (grain, start_ms);",
    // Traffic rollups (P4-03). One row for each zone and each UTC hour, and one
    // for each zone and UTC day made from its hours. The status columns count
    // requests by the class of the status the edge returned; `status_other`
    // holds any status outside 100 to 599. Times are milliseconds.
    "CREATE TABLE traffic_rollups (zone TEXT NOT NULL CHECK (length(zone) = 32 AND zone NOT GLOB '*[^0-9a-f]*'), \
     grain TEXT NOT NULL CHECK (grain IN ('hour','day')), \
     start_ms INTEGER NOT NULL CHECK (start_ms >= 0), \
     end_ms INTEGER NOT NULL CHECK (end_ms > start_ms), \
     hours INTEGER NOT NULL CHECK (hours BETWEEN 1 AND 24), \
     requests INTEGER NOT NULL CHECK (requests >= 0), \
     bytes INTEGER NOT NULL CHECK (bytes >= 0), \
     status_1xx INTEGER NOT NULL CHECK (status_1xx >= 0), \
     status_2xx INTEGER NOT NULL CHECK (status_2xx >= 0), \
     status_3xx INTEGER NOT NULL CHECK (status_3xx >= 0), \
     status_4xx INTEGER NOT NULL CHECK (status_4xx >= 0), \
     status_5xx INTEGER NOT NULL CHECK (status_5xx >= 0), \
     status_other INTEGER NOT NULL CHECK (status_other >= 0), \
     updated_at_ms INTEGER NOT NULL, \
     CHECK (grain = 'day' OR hours = 1), \
     PRIMARY KEY (zone, grain, start_ms)) STRICT; \
     CREATE INDEX traffic_rollups_age ON traffic_rollups (grain, start_ms);",
    // Releases made from the panel (P3-03), keyed by the caller's request id so
    // a repeat makes nothing new. One row for each service may be `tagging` or
    // `unconfirmed` at a time. `notes` is the owner's text for the GitHub
    // release; it is never logged and never put in an audit row. No token and
    // no key is stored. Times are milliseconds.
    "CREATE TABLE releases (request_id TEXT PRIMARY KEY \
     CHECK (length(request_id) BETWEEN 16 AND 64 AND request_id NOT GLOB '*[^A-Za-z0-9-]*'), \
     service TEXT NOT NULL CHECK (length(service) BETWEEN 1 AND 63), \
     tag TEXT NOT NULL CHECK (length(tag) BETWEEN 1 AND 64), \
     commit_id TEXT NOT NULL CHECK (length(commit_id) IN (40, 64) AND commit_id NOT GLOB '*[^0-9a-f]*'), \
     who INTEGER, \
     state TEXT NOT NULL CHECK (state IN ('tagging','tagged','refused','unconfirmed','lost')), \
     tag_object TEXT CHECK (tag_object IS NULL OR (length(tag_object) IN (40, 64) \
     AND tag_object NOT GLOB '*[^0-9a-f]*')), \
     notes TEXT CHECK (notes IS NULL OR length(notes) <= 8000), \
     notes_state TEXT NOT NULL DEFAULT 'none' CHECK (notes_state IN ('none','pending','added','given_up')), \
     notes_attempts INTEGER NOT NULL DEFAULT 0 CHECK (notes_attempts >= 0), \
     notes_next_at_ms INTEGER NOT NULL DEFAULT 0, \
     passes INTEGER NOT NULL DEFAULT 0 CHECK (passes >= 0), \
     answer_status INTEGER, \
     answer_body TEXT CHECK (answer_body IS NULL OR length(answer_body) <= 1024), \
     created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, finished_at_ms INTEGER) STRICT; \
     CREATE UNIQUE INDEX releases_one_live ON releases (service) \
     WHERE state IN ('tagging','unconfirmed');",
    // Alpha builds asked for from the panel, keyed by the caller's request id
    // so a repeat starts nothing new. One row for each service may be live
    // (`dispatching`, `queued`, `waiting` or `running`) at a time. `version` is
    // the declared version written again from its three numbers; `tag` is a
    // tag name that passed the pre-release tag shape. No token, no key and no
    // text from GitHub is stored. Times are milliseconds.
    "CREATE TABLE prereleases (request_id TEXT PRIMARY KEY \
     CHECK (length(request_id) BETWEEN 16 AND 64 AND request_id NOT GLOB '*[^A-Za-z0-9-]*'), \
     service TEXT NOT NULL CHECK (length(service) BETWEEN 1 AND 63), \
     commit_id TEXT NOT NULL CHECK (length(commit_id) IN (40, 64) AND commit_id NOT GLOB '*[^0-9a-f]*'), \
     run_commit_id TEXT CHECK (run_commit_id IS NULL OR (length(run_commit_id) IN (40, 64) \
     AND run_commit_id NOT GLOB '*[^0-9a-f]*')), \
     version TEXT NOT NULL CHECK (length(version) BETWEEN 1 AND 64), \
     who INTEGER, \
     state TEXT NOT NULL CHECK (state IN ('dispatching','queued','waiting','running','published',\
     'not_published','failed','refused','lost')), \
     run_id INTEGER CHECK (run_id IS NULL OR run_id > 0), \
     tag TEXT CHECK (tag IS NULL OR length(tag) BETWEEN 1 AND 64), \
     prior_tag TEXT CHECK (prior_tag IS NULL OR length(prior_tag) BETWEEN 1 AND 64), \
     passes INTEGER NOT NULL DEFAULT 0 CHECK (passes >= 0), \
     misses INTEGER NOT NULL DEFAULT 0 CHECK (misses >= 0), \
     answer_status INTEGER, \
     answer_body TEXT CHECK (answer_body IS NULL OR length(answer_body) <= 1024), \
     created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, finished_at_ms INTEGER) STRICT; \
     CREATE UNIQUE INDEX prereleases_one_live ON prereleases (service) \
     WHERE state IN ('dispatching','queued','waiting','running');",
    // Version-bump pull requests opened from the panel (P3-05), keyed by the
    // caller's request id so a repeat opens nothing new. One row for each
    // service may be live (`opening` or `open`) at a time. `version` is written
    // again from its three numbers and `branch` is built from it. `checks` is
    // the last judgement of the checks on the pull request's head. No token,
    // no file content and no text from GitHub is stored. Times are
    // milliseconds.
    "CREATE TABLE bumps (request_id TEXT PRIMARY KEY \
     CHECK (length(request_id) BETWEEN 16 AND 64 AND request_id NOT GLOB '*[^A-Za-z0-9-]*'), \
     service TEXT NOT NULL CHECK (length(service) BETWEEN 1 AND 63), \
     version TEXT NOT NULL CHECK (length(version) BETWEEN 5 AND 64), \
     commit_id TEXT NOT NULL CHECK (length(commit_id) IN (40, 64) AND commit_id NOT GLOB '*[^0-9a-f]*'), \
     branch TEXT NOT NULL CHECK (length(branch) BETWEEN 1 AND 100), \
     who INTEGER, \
     state TEXT NOT NULL CHECK (state IN ('opening','open','merged','closed','failed','lost')), \
     pr_number INTEGER CHECK (pr_number IS NULL OR pr_number > 0), \
     bump_commit_id TEXT CHECK (bump_commit_id IS NULL OR (length(bump_commit_id) IN (40, 64) \
     AND bump_commit_id NOT GLOB '*[^0-9a-f]*')), \
     failed_step TEXT CHECK (failed_step IS NULL OR failed_step IN ('token','token_scope','blob',\
     'tree','commit','branch','compare','pull')), \
     branch_left INTEGER NOT NULL DEFAULT 0 CHECK (branch_left IN (0, 1)), \
     checks TEXT CHECK (checks IS NULL OR checks IN ('pending','passing','failing')), \
     head_changed INTEGER NOT NULL DEFAULT 0 CHECK (head_changed IN (0, 1)), \
     misses INTEGER NOT NULL DEFAULT 0 CHECK (misses >= 0), \
     answer_status INTEGER, \
     answer_body TEXT CHECK (answer_body IS NULL OR length(answer_body) <= 1024), \
     created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, finished_at_ms INTEGER) STRICT; \
     CREATE UNIQUE INDEX bumps_one_live ON bumps (service) \
     WHERE state IN ('opening','open');",
];

/// One row of the `snapshots` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub source: String,
    pub key: String,
    /// JSON text. `None` while the source has never answered.
    pub body: Option<String>,
    pub fetched_at_ms: Option<i64>,
    /// The last failure, cleared by the next good answer.
    pub error: Option<String>,
    pub error_at_ms: Option<i64>,
}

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
    /// A counter bumped after each real change to `snapshots`, for the stream.
    changes: Arc<watch::Sender<u64>>,
    /// A counter bumped when a session is revoked or swept, for open streams.
    sessions_changed: Arc<watch::Sender<u64>>,
}

/// One row of `sessions`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SessionRow {
    pub passkey_id: i64,
    pub created_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub step_up_at_ms: i64,
}

/// One row of `passkeys`, without its times.
#[derive(Clone, PartialEq, Eq)]
pub struct PasskeyRow {
    pub id: i64,
    pub public_key: Vec<u8>,
    pub sign_count: i64,
}

/// The `meta` key that holds the last event id the stream handed out.
pub const LAST_EVENT_ID_KEY: &str = "stream.last_event_id";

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
            changes: Arc::new(watch::channel(0).0),
            sessions_changed: Arc::new(watch::channel(0).0),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A receiver that wakes after each real change to `snapshots`: a body that
    /// differs from the stored one, or a prune that deleted a row.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn bump(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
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

    /// Stores a good answer: sets the body and fetch time and clears the error.
    /// It returns whether the body differs from the one stored before (a first
    /// body counts as a difference).
    pub fn put_snapshot(
        &self,
        source: &str,
        key: &str,
        body: &str,
        fetched_at_ms: i64,
    ) -> Result<bool, String> {
        let changed = {
            let mut conn = self.lock();
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            let before: Option<Option<String>> = tx
                .query_row(
                    "SELECT body FROM snapshots WHERE source = ?1 AND key = ?2",
                    (source, key),
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })
                .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO snapshots (source, key, body, fetched_at_ms, error, error_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, NULL, NULL) \
                 ON CONFLICT (source, key) DO UPDATE SET body = excluded.body, \
                 fetched_at_ms = excluded.fetched_at_ms, error = NULL, error_at_ms = NULL",
                (source, key, body, fetched_at_ms),
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            before.flatten().as_deref() != Some(body)
        };
        if changed {
            self.bump();
        }
        Ok(changed)
    }

    /// Records a failed fetch. With no row it inserts one with the error and no
    /// body; with a row it changes only the error and its time.
    pub fn snapshot_failed(
        &self,
        source: &str,
        key: &str,
        error: &str,
        at_ms: i64,
    ) -> Result<(), String> {
        self.lock()
            .execute(
                "INSERT INTO snapshots (source, key, body, fetched_at_ms, error, error_at_ms) \
                 VALUES (?1, ?2, NULL, NULL, ?3, ?4) \
                 ON CONFLICT (source, key) DO UPDATE SET error = excluded.error, \
                 error_at_ms = excluded.error_at_ms",
                (source, key, error, at_ms),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// One row, if there is one.
    pub fn snapshot(&self, source: &str, key: &str) -> Result<Option<Snapshot>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT source, key, body, fetched_at_ms, error, error_at_ms \
                 FROM snapshots WHERE source = ?1 AND key = ?2",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map((source, key), Self::snapshot_row)
            .map_err(|e| e.to_string())?;
        rows.next().transpose().map_err(|e| e.to_string())
    }

    fn snapshot_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Snapshot> {
        Ok(Snapshot {
            source: r.get(0)?,
            key: r.get(1)?,
            body: r.get(2)?,
            fetched_at_ms: r.get(3)?,
            error: r.get(4)?,
            error_at_ms: r.get(5)?,
        })
    }

    /// Every row of one source, ordered by key.
    pub fn snapshots(&self, source: &str) -> Result<Vec<Snapshot>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT source, key, body, fetched_at_ms, error, error_at_ms \
                 FROM snapshots WHERE source = ?1 ORDER BY key",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map([source], Self::snapshot_row)
            .and_then(|rows| rows.collect())
            .map_err(|e| e.to_string())
    }

    /// Every row of every source, ordered by source then key.
    pub fn all_snapshots(&self) -> Result<Vec<Snapshot>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT source, key, body, fetched_at_ms, error, error_at_ms \
                 FROM snapshots ORDER BY source, key",
            )
            .map_err(|e| e.to_string())?;
        stmt.query_map([], Self::snapshot_row)
            .and_then(|rows| rows.collect())
            .map_err(|e| e.to_string())
    }

    /// Reserves `n` stream event ids in one transaction and returns the first.
    /// The counter lives in `meta`, so ids only grow, across restarts too.
    pub fn take_event_ids(&self, n: u64) -> Result<u64, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let stored: Option<String> = tx
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [LAST_EVENT_ID_KEY],
                |r| r.get(0),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .map_err(|e| e.to_string())?;
        let last = match stored {
            None => 0,
            Some(text) => text
                .parse::<u64>()
                .map_err(|_| format!("meta key {LAST_EVENT_ID_KEY} is not a number"))?,
        };
        let new_last = last
            .checked_add(n)
            .ok_or_else(|| format!("meta key {LAST_EVENT_ID_KEY} would overflow"))?;
        let first = last
            .checked_add(1)
            .ok_or_else(|| format!("meta key {LAST_EVENT_ID_KEY} would overflow"))?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            (LAST_EVENT_ID_KEY, new_last.to_string()),
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(first)
    }

    /// Deletes the rows of `source` whose key is not in `keep`. It returns how
    /// many it deleted.
    pub fn prune_snapshots(&self, source: &str, keep: &[String]) -> Result<usize, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let keys: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT key FROM snapshots WHERE source = ?1")
                .map_err(|e| e.to_string())?;
            stmt.query_map([source], |r| r.get(0))
                .and_then(|rows| rows.collect())
                .map_err(|e| e.to_string())?
        };
        let mut gone = 0;
        for key in keys.iter().filter(|k| !keep.contains(k)) {
            gone += tx
                .execute(
                    "DELETE FROM snapshots WHERE source = ?1 AND key = ?2",
                    (source, key),
                )
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn);
        if gone > 0 {
            self.bump();
        }
        Ok(gone)
    }

    pub fn schema_version(&self) -> Result<i64, String> {
        self.lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| e.to_string())
    }

    // ---- sign-in: passkeys, sessions and the user handle ----

    /// A receiver that wakes after a session is revoked or swept.
    pub fn subscribe_sessions(&self) -> watch::Receiver<u64> {
        self.sessions_changed.subscribe()
    }

    pub fn bump_sessions(&self) {
        self.sessions_changed
            .send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Read from the database each time, never cached.
    pub fn passkey_count(&self) -> Result<i64, String> {
        self.lock()
            .query_row("SELECT count(*) FROM passkeys", [], |r| r.get(0))
            .map_err(|e| e.to_string())
    }

    pub fn passkey_credential_ids(&self) -> Result<Vec<Vec<u8>>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT credential_id FROM passkeys ORDER BY id")
            .map_err(|e| e.to_string())?;
        stmt.query_map([], |r| r.get(0))
            .and_then(|rows| rows.collect())
            .map_err(|e| e.to_string())
    }

    /// Stores a passkey when fewer than `max` exist (`max` is 1 for the first
    /// run), in one statement, so two racing callers cannot both succeed. A
    /// repeated credential id is a failure too.
    pub fn insert_passkey(
        &self,
        credential_id: &[u8],
        public_key: &[u8],
        sign_count: i64,
        now_ms: i64,
        max: i64,
    ) -> Result<bool, String> {
        let conn = self.lock();
        match conn.execute(
            "INSERT INTO passkeys (credential_id, public_key, sign_count, created_at_ms) \
             SELECT ?1, ?2, ?3, ?4 WHERE (SELECT count(*) FROM passkeys) < ?5",
            (credential_id, public_key, sign_count, now_ms, max),
        ) {
            Ok(n) => Ok(n == 1),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Ok(false)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn passkey_by_credential(
        &self,
        credential_id: &[u8],
    ) -> Result<Option<PasskeyRow>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, public_key, sign_count FROM passkeys WHERE credential_id = ?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([credential_id], |r| {
                Ok(PasskeyRow {
                    id: r.get(0)?,
                    public_key: r.get(1)?,
                    sign_count: r.get(2)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.next().transpose().map_err(|e| e.to_string())
    }

    /// Stores the counter and the time of a good sign-in, and a new session
    /// that is deleted from the oldest when `max_sessions` would be passed. It
    /// is one transaction.
    pub fn sign_in(
        &self,
        passkey_id: i64,
        sign_count: i64,
        id_hash: &[u8],
        now_ms: i64,
        max_sessions: i64,
    ) -> Result<(), String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE passkeys SET sign_count = ?2, last_used_at_ms = ?3 WHERE id = ?1",
            (passkey_id, sign_count, now_ms),
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM sessions WHERE id_hash IN (SELECT id_hash FROM sessions \
             ORDER BY created_at_ms DESC, rowid DESC LIMIT -1 OFFSET ?1)",
            [max_sessions - 1],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO sessions (id_hash, passkey_id, created_at_ms, last_seen_at_ms, \
             step_up_at_ms) VALUES (?1, ?2, ?3, ?3, ?3)",
            (id_hash, passkey_id, now_ms),
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn session(&self, id_hash: &[u8]) -> Result<Option<SessionRow>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT passkey_id, created_at_ms, last_seen_at_ms, step_up_at_ms \
                 FROM sessions WHERE id_hash = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id_hash], |r| {
                Ok(SessionRow {
                    passkey_id: r.get(0)?,
                    created_at_ms: r.get(1)?,
                    last_seen_at_ms: r.get(2)?,
                    step_up_at_ms: r.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.next().transpose().map_err(|e| e.to_string())
    }

    /// Moves `last_seen_at_ms` forward, never back.
    pub fn touch_session(&self, id_hash: &[u8], now_ms: i64) -> Result<(), String> {
        self.lock()
            .execute(
                "UPDATE sessions SET last_seen_at_ms = max(last_seen_at_ms, ?2) WHERE id_hash = ?1",
                (id_hash, now_ms),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Deletes one session and wakes the open streams.
    pub fn delete_session(&self, id_hash: &[u8]) -> Result<bool, String> {
        let n = self
            .lock()
            .execute("DELETE FROM sessions WHERE id_hash = ?1", [id_hash])
            .map_err(|e| e.to_string())?;
        self.bump_sessions();
        Ok(n > 0)
    }

    pub fn delete_all_sessions(&self) -> Result<usize, String> {
        let n = self
            .lock()
            .execute("DELETE FROM sessions", [])
            .map_err(|e| e.to_string())?;
        self.bump_sessions();
        Ok(n)
    }

    /// Deletes the sessions past the idle limit or the absolute cap, and wakes
    /// the open streams whether or not it deleted any.
    pub fn sweep_sessions(&self, now_ms: i64, idle_ms: i64, cap_ms: i64) -> Result<usize, String> {
        let n = self
            .lock()
            .execute(
                "DELETE FROM sessions WHERE ?1 >= last_seen_at_ms + ?2 OR ?1 >= created_at_ms + ?3",
                (now_ms, idle_ms, cap_ms),
            )
            .map_err(|e| e.to_string())?;
        self.bump_sessions();
        Ok(n)
    }

    /// Deletes every session and every passkey in one transaction. It returns
    /// how many passkeys and sessions there were.
    pub fn forget_passkeys(&self) -> Result<(usize, usize), String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let sessions = tx
            .execute("DELETE FROM sessions", [])
            .map_err(|e| e.to_string())?;
        let passkeys = tx
            .execute("DELETE FROM passkeys", [])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok((passkeys, sessions))
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>, String> {
        self.lock()
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .map_err(|e| e.to_string())
    }

    /// Sets `key` only when it has no value. It returns the value then stored.
    pub fn meta_init(&self, key: &str, value: &str) -> Result<String, String> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO NOTHING",
            (key, value),
        )
        .map_err(|e| e.to_string())?;
        conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .map_err(|e| e.to_string())
    }
}
