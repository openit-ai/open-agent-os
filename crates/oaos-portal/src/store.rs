//! SQLite storage. The schema is byte-for-byte the Python portal's, so either
//! implementation can open the same `portal.db` (P-03).

use std::fs::{self, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};

use crate::util::{clip, now};

pub const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS requests (
  id TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  name TEXT, email TEXT, org TEXT, purpose TEXT,
  state TEXT NOT NULL CHECK (state IN ('unverified','pending','approved','rejected','expired')),
  code_hash TEXT, code_expires INTEGER, code_attempts INTEGER NOT NULL DEFAULT 0,
  verified_at INTEGER, decided_at INTEGER,
  mattermost_user_id TEXT, allowlisted_at INTEGER,
  invite_mattermost TEXT, invite_outline TEXT,
  purged_at INTEGER
);
CREATE INDEX IF NOT EXISTS requests_state ON requests(state);
CREATE TABLE IF NOT EXISTS decisions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  request_id TEXT NOT NULL REFERENCES requests(id),
  decider_id TEXT NOT NULL, decision TEXT NOT NULL CHECK (decision IN ('approved','rejected')),
  decided_at INTEGER NOT NULL, reason TEXT
);
CREATE TABLE IF NOT EXISTS audit (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL,
  request_id TEXT, result TEXT NOT NULL, detail TEXT
);
CREATE TRIGGER IF NOT EXISTS audit_append_only_update BEFORE UPDATE ON audit
  BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END;
CREATE TRIGGER IF NOT EXISTS audit_append_only_delete BEFORE DELETE ON audit
  BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END;
CREATE TABLE IF NOT EXISTS rate (key TEXT NOT NULL, at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS rate_key ON rate(key, at);
";

/// One `requests` row.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub id: String,
    pub name: String,
    pub email: String,
    pub org: String,
    pub purpose: String,
    pub state: String,
    pub code_hash: String,
    pub code_expires: i64,
    pub code_attempts: i64,
    pub mattermost_user_id: String,
    pub invite_mattermost: String,
    pub invite_outline: String,
}

pub struct Store {
    db: Mutex<Connection>,
}

pub fn audit(
    tx: &Transaction<'_>,
    actor: &str,
    action: &str,
    request_id: Option<&str>,
    result: &str,
    detail: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO audit(at, actor, action, request_id, result, detail) VALUES (?,?,?,?,?,?)",
        params![now(), actor, action, request_id, result, clip(detail, 300)],
    )?;
    Ok(())
}

impl Store {
    /// Opens (creating) the database with directory 0700 and file 0600 (P-02).
    pub fn open(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let directory = path.parent().ok_or("database path has no directory")?;
        fs::create_dir_all(directory)?;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        if !path.exists() {
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA foreign_keys = ON;")?;
        db.execute_batch(SCHEMA)?;
        db.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES ('schema', ?)",
            params![SCHEMA_VERSION.to_string()],
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves SQLite consistent (transactions roll back).
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs `body` inside `BEGIN IMMEDIATE`; commits on `Ok`, rolls back on `Err`.
    pub fn tx<T, E: From<rusqlite::Error>>(
        &self,
        body: impl FnOnce(&Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = body(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn request(&self, id: &str) -> rusqlite::Result<Option<Request>> {
        request_in(&self.conn(), id)
    }

    /// Records one hit; true while KEY stays within LIMIT hits per hour (P-24).
    pub fn rate_hit(&self, key: &str, limit: i64) -> rusqlite::Result<bool> {
        self.tx(|tx| {
            tx.execute("DELETE FROM rate WHERE at < ?", params![now() - 3600])?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM rate WHERE key = ?",
                params![key],
                |r| r.get(0),
            )?;
            if count >= limit {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO rate(key, at) VALUES (?, ?)",
                params![key, now()],
            )?;
            Ok(true)
        })
    }

    pub fn ids(&self, sql: &str, args: impl rusqlite::Params) -> rusqlite::Result<Vec<String>> {
        let conn = self.conn();
        let mut statement = conn.prepare(sql)?;
        let rows = statement.query_map(args, |r| r.get::<_, String>(0))?;
        rows.collect()
    }

    pub fn pairs(
        &self,
        sql: &str,
        args: impl rusqlite::Params,
    ) -> rusqlite::Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut statement = conn.prepare(sql)?;
        let rows = statement.query_map(args, |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect()
    }
}

pub fn request_in(conn: &Connection, id: &str) -> rusqlite::Result<Option<Request>> {
    conn.query_row(
        "SELECT id, COALESCE(name,''), COALESCE(email,''), COALESCE(org,''), COALESCE(purpose,''), state,
                COALESCE(code_hash,''), COALESCE(code_expires,0), code_attempts,
                COALESCE(mattermost_user_id,''), COALESCE(invite_mattermost,''), COALESCE(invite_outline,'')
         FROM requests WHERE id = ?",
        params![id],
        |r| {
            Ok(Request {
                id: r.get(0)?,
                name: r.get(1)?,
                email: r.get(2)?,
                org: r.get(3)?,
                purpose: r.get(4)?,
                state: r.get(5)?,
                code_hash: r.get(6)?,
                code_expires: r.get(7)?,
                code_attempts: r.get(8)?,
                mattermost_user_id: r.get(9)?,
                invite_mattermost: r.get(10)?,
                invite_outline: r.get(11)?,
            })
        },
    )
    .optional()
}
