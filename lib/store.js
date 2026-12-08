import { DatabaseSync } from 'node:sqlite';
import { mkdirSync } from 'node:fs';
import { dirname } from 'node:path';

export function openStore(path) {
  if (path !== ':memory:') mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const db = new DatabaseSync(path);
  db.exec(`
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
    );
  `);
  if (
    !db
      .prepare('PRAGMA table_info(accounts)')
      .all()
      .some((c) => c.name === 'profile_id')
  ) {
    db.exec('ALTER TABLE accounts ADD COLUMN profile_id TEXT');
  }
  if (
    !db
      .prepare('PRAGMA table_info(tracks)')
      .all()
      .some((c) => c.name === 'spotify_id')
  ) {
    db.exec('ALTER TABLE tracks ADD COLUMN spotify_id TEXT');
  }
  db.exec(
    'CREATE INDEX IF NOT EXISTS matched_tracks ON tracks(job,spotify_id) WHERE video IS NOT NULL AND reason IS NULL',
  );
  return {
    get: (sql, ...args) => db.prepare(sql).get(...args),
    all: (sql, ...args) => db.prepare(sql).all(...args),
    run: (sql, ...args) => db.prepare(sql).run(...args),
    atomic(fn) {
      db.exec('BEGIN IMMEDIATE');
      try {
        const value = fn();
        db.exec('COMMIT');
        return value;
      } catch (err) {
        db.exec('ROLLBACK');
        throw err;
      }
    },
    close: () => db.close(),
  };
}
