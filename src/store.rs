use crate::providers::Problem;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Params, Row};
use serde_json::{Map, Value};
use std::sync::{Mutex, MutexGuard};

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS app_keys (
  session TEXT, provider TEXT, client_id TEXT, client_secret TEXT, PRIMARY KEY(session,provider)
);
CREATE TABLE IF NOT EXISTS pending_auth (
  state TEXT PRIMARY KEY, session TEXT, provider TEXT, expires INTEGER
);
CREATE TABLE IF NOT EXISTS accounts (
  session TEXT, provider TEXT, identity TEXT, name TEXT, access TEXT, refresh TEXT,
  expires INTEGER, profile_id TEXT, PRIMARY KEY(session,provider)
);
CREATE TABLE IF NOT EXISTS jobs (
  id TEXT PRIMARY KEY, session TEXT NOT NULL, source TEXT NOT NULL,
  spotify_user TEXT, youtube_user TEXT, name TEXT, snapshot TEXT, status TEXT,
  stage TEXT DEFAULT 'read', loaded INTEGER DEFAULT 0, total INTEGER DEFAULT 0,
  cursor INTEGER DEFAULT 0, added INTEGER DEFAULT 0, skipped INTEGER DEFAULT 0,
  retry_at INTEGER DEFAULT 0, message TEXT DEFAULT '', created INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS active_source ON jobs(session,source) WHERE status!='complete';
CREATE TABLE IF NOT EXISTS tracks (
  job TEXT, pos INTEGER, title TEXT, artists TEXT, video TEXT, reason TEXT,
  writing INTEGER DEFAULT 0, spotify_id TEXT, PRIMARY KEY(job,pos)
);
CREATE TABLE IF NOT EXISTS parts (
  job TEXT, num INTEGER, playlist TEXT, amount INTEGER DEFAULT 0,
  creating INTEGER DEFAULT 0, PRIMARY KEY(job,num)
);";

/// The SQLite store. One connection; statements are compiled once and cached.
pub struct Db(Mutex<Connection>);

impl Db {
    pub fn open(path: &str) -> rusqlite::Result<Db> {
        if path != ":memory:" {
            let dir = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty());
            if let Some(dir) = dir {
                use std::os::unix::fs::DirBuilderExt;
                let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
            }
        }
        let c = Connection::open(path)?;
        c.set_prepared_statement_cache_capacity(64);
        c.execute_batch(SCHEMA)?;
        for (table, column) in [("accounts", "profile_id"), ("tracks", "spotify_id")] {
            let has: bool = c.query_row(
                &format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name='{column}'"),
                [],
                |r| r.get(0),
            )?;
            if !has {
                c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
            }
        }
        c.execute_batch("CREATE INDEX IF NOT EXISTS matched_tracks ON tracks(job,spotify_id) WHERE video IS NOT NULL AND reason IS NULL")?;
        Ok(Db(Mutex::new(c)))
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn run(&self, sql: &str, p: impl Params) -> Result<usize, Problem> {
        Ok(self.conn().prepare_cached(sql)?.execute(p)?)
    }

    pub fn get<T>(&self, sql: &str, p: impl Params, f: impl FnOnce(&Row) -> rusqlite::Result<T>) -> Result<Option<T>, Problem> {
        let c = self.conn();
        let mut s = c.prepare_cached(sql)?;
        let mut rows = s.query(p)?;
        Ok(rows.next()?.map(f).transpose()?)
    }

    /// Rows as JSON objects keyed by column name, as node:sqlite returns them.
    pub fn json(&self, sql: &str, p: impl Params) -> Result<Vec<Value>, Problem> {
        let c = self.conn();
        let mut s = c.prepare_cached(sql)?;
        let names: Vec<String> = s.column_names().into_iter().map(String::from).collect();
        let rows = s.query_map(p, |r| {
            let mut o = Map::new();
            for (i, n) in names.iter().enumerate() {
                o.insert(
                    n.clone(),
                    match r.get_ref(i)? {
                        ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                        ValueRef::Integer(v) => v.into(),
                        ValueRef::Real(v) => v.into(),
                        ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
                    },
                );
            }
            Ok(Value::Object(o))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Runs `f` inside BEGIN IMMEDIATE … COMMIT.
    pub fn atomic<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, Problem> {
        let mut c = self.conn();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let v = f(&tx)?;
        tx.commit()?;
        Ok(v)
    }
}
