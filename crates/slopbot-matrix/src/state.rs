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
        let file = slopbot_core::private_file(path, init)?;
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
        if !db
            .prepare("SELECT * FROM threads")?
            .column_names()
            .any(|n| n == "active")
        {
            db.execute_batch("BEGIN IMMEDIATE; ALTER TABLE threads ADD COLUMN active INTEGER; UPDATE threads SET active=unixepoch(); COMMIT;")?;
        }
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS threads_age ON threads(active);
        CREATE TABLE IF NOT EXISTS generations(room TEXT PRIMARY KEY, epoch INTEGER NOT NULL);
        INSERT OR IGNORE INTO generations SELECT room,random() FROM rooms;
        CREATE TRIGGER IF NOT EXISTS joined_epoch AFTER INSERT ON rooms BEGIN
            INSERT OR REPLACE INTO generations VALUES(NEW.room,random());
        END;
        CREATE TRIGGER IF NOT EXISTS left_epoch AFTER DELETE ON rooms BEGIN
            DELETE FROM generations WHERE room=OLD.room;
        END;",
        )?;
        Ok(Self { db, _lock: file })
    }
    pub fn unbound(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM binding) AND NOT EXISTS(SELECT 1 FROM initializing)",
            [],
            |r| r.get(0),
        )?)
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
            slopbot_core::Permanent("different pending Matrix identity".into())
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
            slopbot_core::Permanent("pending device mismatch".into())
        );
        Ok(())
    }
    pub fn generation(&self, room: &str) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row("SELECT epoch FROM generations WHERE room=?", [room], |r| {
                r.get(0)
            })
            .optional()?)
    }
    pub fn prune(&self) -> Result<usize> {
        self.db.execute(
            "DELETE FROM threads WHERE active<unixepoch()-?",
            [CLAIM_SECONDS],
        )?;
        Ok(self.db.execute(
            "DELETE FROM claims WHERE claimed_at<unixepoch()-?-300",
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
        let origin=self.db.query_row(
            "SELECT homeserver_url FROM binding WHERE user_id=? AND device_id=? AND fingerprint=? AND key_backup=? AND (SELECT count(*) FROM binding)=1",
            params![m.user_id,m.device_id,key,m.e2ee.key_backup],|r|r.get::<_,String>(0)
        ).optional()?;
        let matched = origin
            .and_then(|s| url::Url::parse(&s).ok())
            .is_some_and(|u| url::Url::parse(&m.homeserver_url).is_ok_and(|v| u == v));
        ensure!(
            matched,
            slopbot_core::Permanent("wrong account, device, backup mode or crypto store".into())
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
        boundary.max(slopbot_core::now() - CLAIM_SECONDS * 1000)
    }
    pub fn joined(&self, room: &str, ts: i64, peer: Option<&str>) -> Result<i64> {
        // An invite can create the room before /sync reports the join.
        // Keep it pending until that sync's checkpoint commits.
        if let Some(peer) = peer {
            ensure!(
                self.peer(room)?.is_none_or(|old| old == peer),
                "DM peer changed"
            );
        }
        self.db.execute(
            "INSERT INTO rooms VALUES(?,?,?) ON CONFLICT(room) DO UPDATE SET peer=excluded.peer WHERE excluded.peer IS NOT NULL AND rooms.peer IS NULL",
            params![room, ts, peer],
        )?;
        Ok(self
            .db
            .query_row("SELECT joined FROM rooms WHERE room=?", [room], |r| {
                r.get(0)
            })?)
    }
    pub fn bind_peer(&self, room: &str, peer: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE rooms SET peer=?1 WHERE room=?2 AND (peer IS NULL OR peer=?1)",
            [peer, room],
        )? == 1)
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
        self.db.execute(
            "INSERT OR REPLACE INTO threads VALUES(?,?,unixepoch())",
            [room, root],
        )?;
        Ok(())
    }
    pub fn known(&self, room: &str, root: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE threads SET active=unixepoch() WHERE room=? AND root=?",
            [room, root],
        )? == 1)
    }
    pub fn claim(&self, id: &str, ts: i64, boundary: i64, initial: bool) -> Result<bool> {
        if ts < boundary || ts > slopbot_core::now() + 300_000 || id.is_empty() {
            return Ok(false);
        }
        let inserted = self
            .db
            .execute("INSERT OR IGNORE INTO claims VALUES(?,unixepoch())", [id])?;
        Ok(!initial && inserted == 1)
    }
}
