// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::config::Matrix;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::Path;

pub struct State {
    db: Connection,
    _lock: std::fs::File,
}
impl State {
    pub fn open(path: &Path, init: bool) -> Result<Self> {
        let file = if init {
            std::fs::File::create_new(path)?
        } else {
            std::fs::File::options().read(true).write(true).open(path)?
        };
        file.try_lock()?;
        let db = if init {
            let db = Connection::open(path)?;
            db.execute_batch("CREATE TABLE binding(user_id TEXT, device_id TEXT, homeserver_url TEXT, fingerprint TEXT, key_backup INTEGER, next_batch TEXT);
 CREATE TABLE rooms(room TEXT PRIMARY KEY, joined INTEGER NOT NULL, peer TEXT);
 CREATE TABLE threads(room TEXT, root TEXT, PRIMARY KEY(room,root));
 CREATE TABLE claims(event TEXT PRIMARY KEY);")?;
            db
        } else {
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?
        };
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        Ok(Self { db, _lock: file })
    }
    pub fn bind(&self, m: &Matrix, key: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO binding VALUES(?,?,?,?,?,NULL)",
            params![
                m.user_id,
                m.device_id,
                m.homeserver_url,
                key,
                m.e2ee.key_backup
            ],
        )?;
        Ok(())
    }
    pub fn check(&self, m: &Matrix, key: &str) -> Result<()> {
        let matched=self.db.query_row(
            "SELECT count(*) FROM binding WHERE user_id=? AND device_id=? AND homeserver_url=? AND fingerprint=? AND key_backup=?",
            params![m.user_id,m.device_id,m.homeserver_url,key,m.e2ee.key_backup],
            |r|r.get::<_,usize>(0)
        )?;
        ensure!(
            matched == 1,
            "wrong account, device, backup mode or crypto store"
        );
        Ok(())
    }
    pub fn token(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT next_batch FROM binding", [], |r| r.get(0))?)
    }
    pub fn advance(&self, token: &str) -> Result<()> {
        self.db
            .execute("UPDATE binding SET next_batch=?", [token])?;
        Ok(())
    }
    pub fn joined(&self, room: &str, ts: i64, peer: Option<&str>) -> Result<i64> {
        self.db.execute(
            "INSERT INTO rooms VALUES(?,?,?) ON CONFLICT(room) DO UPDATE SET peer=excluded.peer, joined=min(joined,excluded.joined) WHERE excluded.peer IS NOT NULL",
            params![room, ts, peer],
        )?;
        Ok(self
            .db
            .query_row("SELECT joined FROM rooms WHERE room=?", [room], |r| {
                r.get(0)
            })?)
    }
    pub fn peer(&self, room: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT peer FROM rooms WHERE room=?", [room], |r| r.get(0))
            .optional()?
            .flatten())
    }
    pub fn left(&self, room: &str) -> Result<()> {
        self.db.execute("DELETE FROM rooms WHERE room=?", [room])?;
        self.db
            .execute("DELETE FROM threads WHERE room=?", [room])?;
        Ok(())
    }
    pub fn remember(&self, room: &str, root: &str) -> Result<()> {
        self.db
            .execute("INSERT OR IGNORE INTO threads VALUES(?,?)", [room, root])?;
        Ok(())
    }
    pub fn known(&self, room: &str, root: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM threads WHERE room=? AND root=?)",
            [room, root],
            |r| r.get(0),
        )?)
    }
    pub fn claim(&self, id: &str, ts: i64, boundary: i64, initial: bool) -> Result<bool> {
        if ts < boundary || id.is_empty() {
            return Ok(false);
        }
        let inserted = self
            .db
            .execute("INSERT OR IGNORE INTO claims VALUES(?)", [id])?;
        Ok(!initial && inserted == 1)
    }
}
