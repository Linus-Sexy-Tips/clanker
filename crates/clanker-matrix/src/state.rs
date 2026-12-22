// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::config::Matrix;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::Path;

const CLAIM_SECONDS: i64 = 30 * 86400;

pub struct State {
    db: Connection,
    _lock: std::fs::File,
}
impl State {
    pub fn open(path: &Path, init: bool) -> Result<Self> {
        let file = if init {
            std::fs::File::options()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(path)?
        } else {
            std::fs::File::options().read(true).write(true).open(path)?
        };
        file.try_lock()?;
        let db = if init {
            let db = Connection::open(path)?;
            db.execute_batch("CREATE TABLE IF NOT EXISTS binding(user_id TEXT, device_id TEXT, homeserver_url TEXT, fingerprint TEXT, key_backup INTEGER, next_batch TEXT);
 CREATE TABLE IF NOT EXISTS rooms(room TEXT PRIMARY KEY, joined INTEGER NOT NULL, peer TEXT);
 CREATE TABLE IF NOT EXISTS threads(room TEXT, root TEXT, PRIMARY KEY(room,root));
 CREATE TABLE IF NOT EXISTS claims(event TEXT PRIMARY KEY);")?;
            db
        } else {
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?
        };
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        if !db
            .prepare("SELECT * FROM claims")?
            .column_names()
            .any(|name| name == "claimed_at")
        {
            db.execute_batch("BEGIN IMMEDIATE; ALTER TABLE claims ADD COLUMN claimed_at INTEGER; UPDATE claims SET claimed_at=unixepoch(); COMMIT;")?;
        }
        db.execute_batch("CREATE INDEX IF NOT EXISTS claims_age ON claims(claimed_at);
        CREATE TABLE IF NOT EXISTS pending_joins(room TEXT PRIMARY KEY);
        CREATE TRIGGER IF NOT EXISTS new_room AFTER INSERT ON rooms BEGIN
            INSERT OR IGNORE INTO pending_joins VALUES(NEW.room);
        END;
        CREATE TABLE IF NOT EXISTS initializing(slot INTEGER PRIMARY KEY,account TEXT,device TEXT,origin TEXT,backup INTEGER,fingerprint TEXT);")?;
        Ok(Self { db, _lock: file })
    }
    pub fn initializing(&self, m: &Matrix) -> Result<bool> {
        if self
            .db
            .query_row("SELECT EXISTS(SELECT 1 FROM binding)", [], |r| {
                r.get::<_, bool>(0)
            })?
        {
            return Ok(false);
        }
        let args = params![m.user_id, m.device_id, m.homeserver_url, m.e2ee.key_backup];
        self.db.execute(
            "INSERT OR IGNORE INTO initializing VALUES(1,?,?,?,?,NULL)",
            args,
        )?;
        let matches=self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM initializing WHERE account=? AND device=? AND origin=? AND backup=?)",
            args,|r|r.get::<_,bool>(0)
        )?;
        ensure!(
            matches,
            clanker_core::Permanent("different pending Matrix identity".into())
        );
        Ok(true)
    }
    pub fn pending_key(&self) -> Result<Option<String>> {
        Ok(self.db.query_row(
            "SELECT fingerprint FROM initializing WHERE slot=1",
            [],
            |r| r.get(0),
        )?)
    }
    pub fn pin(&self, key: &str) -> Result<()> {
        let updated=self.db.execute(
            "UPDATE initializing SET fingerprint=?1 WHERE slot=1 AND (fingerprint IS NULL OR fingerprint=?1)",
            [key]
        )?;
        ensure!(
            updated == 1,
            clanker_core::Permanent("pending device mismatch".into())
        );
        Ok(())
    }
    pub fn prune(&self) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM claims WHERE claimed_at<unixepoch()-?",
            [CLAIM_SECONDS],
        )?)
    }
    pub fn bind(&self, m: &Matrix, key: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO binding VALUES(?,?,?,?,?,NULL)",
            params![
                m.user_id,
                m.device_id,
                m.homeserver_url,
                key,
                m.e2ee.key_backup
            ],
        )?;
        tx.execute("DELETE FROM initializing", [])?;
        tx.commit()?;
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
            clanker_core::Permanent("wrong account, device, backup mode or crypto store".into())
        );
        Ok(())
    }
    pub fn token(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT next_batch FROM binding", [], |r| r.get(0))?)
    }
    pub fn advance(&self, token: &str, joined: &[&str]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("UPDATE binding SET next_batch=?", [token])?;
        for room in joined {
            tx.execute("DELETE FROM pending_joins WHERE room=?", [room])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn pending_join(&self, room: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_joins WHERE room=?)",
            [room],
            |r| r.get(0),
        )?)
    }
    pub fn earliest_request(boundary: i64) -> i64 {
        boundary.max(clanker_core::now() - CLAIM_SECONDS * 1000)
    }
    pub fn joined(&self, room: &str, ts: i64, peer: Option<&str>) -> Result<i64> {
        // An invite can create the room before /sync reports the join.
        // Keep it pending until that sync's checkpoint commits.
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
        self.db
            .execute("DELETE FROM pending_joins WHERE room=?", [room])?;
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
            .execute("INSERT OR IGNORE INTO claims VALUES(?,unixepoch())", [id])?;
        Ok(!initial && inserted == 1)
    }
}
