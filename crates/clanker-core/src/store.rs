// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{config::Config, now, spend::Usage};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
};

#[derive(Default)]
pub struct Row {
    pub ts: i64,
    pub user: String,
    pub guild: Option<String>,
    pub model: String,
    pub day: String,
    pub usage: Usage,
}
pub struct Store {
    db: Connection,
    pending: VecDeque<Row>,
    pub unknown_month: Option<String>,
}
#[derive(Default)]
pub struct Policy {
    pub admins: BTreeSet<String>,
    pub blocked: BTreeSet<String>,
    pub users: BTreeMap<String, bool>,
    pub roles: BTreeMap<String, bool>,
    pub pro_users: BTreeMap<String, bool>,
    pub pro_roles: BTreeMap<String, bool>,
}
impl Policy {
    pub fn allowed(&self, c: &Config, user: &str, guild: Option<&str>, roles: &[String]) -> bool {
        if user == c.owner_id {
            return true;
        }
        if self.blocked.contains(user) {
            return false;
        }
        if self.admins.contains(user) || self.users.get(user) == Some(&true) {
            return true;
        }
        let Some(g) = guild else { return false };
        let Some(group) = c.guilds.get(g) else {
            return false;
        };
        let allows = |r: &str| {
            self.roles
                .get(r)
                .copied()
                .unwrap_or_else(|| (r == g && group.everyone) || group.roles.iter().any(|x| x == r))
        };
        allows(g) || roles.iter().any(|r| allows(r))
    }
    pub fn pro(&self, c: &Config, user: &str, roles: &[String]) -> bool {
        c.pro.enabled
            && self
                .pro_users
                .get(user)
                .copied()
                .unwrap_or_else(|| roles.iter().any(|r| self.pro_roles.get(r) == Some(&true)))
    }
}
impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.execute_batch("PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        let tx = db.transaction()?;
        let v: u32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(v <= 4, "newer ledger");
        for (i, sql) in [
            include_str!("v1.sql"),
            include_str!("v2.sql"),
            include_str!("v3.sql"),
            include_str!("v4.sql"),
        ]
        .iter()
        .enumerate()
        .skip(v as usize)
        {
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", i as u32 + 1)?;
        }
        tx.commit()?;
        let mut s = Self {
            db,
            pending: VecDeque::new(),
            unknown_month: None,
        };
        s.unknown_month = s.setting("unpriced_month")?;
        Ok(s)
    }
    pub fn setting(&self, k: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM settings WHERE key=?", [k], |r| r.get(0))
            .optional()?)
    }
    pub fn set(&self, k: &str, v: Option<&str>) -> Result<()> {
        if let Some(v) = v {
            self.db.execute(
                "INSERT OR REPLACE INTO settings VALUES(?,?,?)",
                params![k, v, now()],
            )?;
        } else {
            self.db.execute("DELETE FROM settings WHERE key=?", [k])?;
        }
        Ok(())
    }
    pub fn mark(&self, kind: &str, key: &str, period: &str) -> Result<bool> {
        Ok(self.db.execute(
            "INSERT OR IGNORE INTO marks VALUES(?,?,?,?)",
            params![kind, key, period, now()],
        )? == 1)
    }
    pub fn reset(&self, user: &str, day: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO daily_resets VALUES(?,?)",
            params![user, now()],
        )?;
        tx.execute(
            "DELETE FROM marks WHERE kind='notice:daily' AND subject=? AND period=?",
            [user, day],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn policy(&self, c: &Config) -> Result<Policy> {
        let init = |users: &[String]| users.iter().map(|id| (id.clone(), true)).collect();
        let mut p = Policy {
            admins: c.admins.iter().cloned().collect(),
            users: init(&c.access.users),
            blocked: c.access.blocked_users.iter().cloned().collect(),
            pro_users: init(&c.pro.users),
            pro_roles: init(&c.pro.roles),
            ..Default::default()
        };
        for (table, set) in [("admins", &mut p.admins), ("blocked_users", &mut p.blocked)] {
            for id in self
                .db
                .prepare_cached(&format!("SELECT user_id FROM {table}"))?
                .query_map([], |r| r.get::<_, String>(0))?
            {
                set.insert(id?);
            }
        }
        for (table, users, roles) in [
            ("access_overrides", &mut p.users, &mut p.roles),
            ("pro_overrides", &mut p.pro_users, &mut p.pro_roles),
        ] {
            let mut stmt = self
                .db
                .prepare_cached(&format!("SELECT kind,id,state FROM {table}"))?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let map = if r.get::<_, String>(0)? == "user" {
                    &mut *users
                } else {
                    &mut *roles
                };
                map.insert(
                    r.get(1)?,
                    matches!(r.get::<_, String>(2)?.as_str(), "grant" | "add"),
                );
            }
        }
        Ok(p)
    }
    pub fn change(&self, op: &str, kind: &str, id: &str) -> Result<()> {
        let ts = now();
        match op {
            "block" | "admin-add" => {
                self.db.execute(
                    if op == "block" {
                        "INSERT OR IGNORE INTO blocked_users VALUES(?,?)"
                    } else {
                        "INSERT OR IGNORE INTO admins VALUES(?,?)"
                    },
                    params![id, ts],
                )?;
            }
            "unblock" | "admin-remove" => {
                self.db.execute(
                    if op == "unblock" {
                        "DELETE FROM blocked_users WHERE user_id=?"
                    } else {
                        "DELETE FROM admins WHERE user_id=?"
                    },
                    [id],
                )?;
            }
            _ => {
                let sql = if matches!(op, "grant" | "revoke") {
                    "INSERT OR REPLACE INTO access_overrides VALUES(?,?,?,?)"
                } else {
                    "INSERT OR REPLACE INTO pro_overrides VALUES(?,?,?,?)"
                };
                self.db.execute(
                    sql,
                    params![if kind == "community" { "role" } else { kind }, id, op, ts],
                )?;
            }
        }
        Ok(())
    }
    /// Charge each Exa operation to its originating model call, even if other
    /// users wrote rows between the model response and the web response.
    pub fn web_charge(&self, id: i64, day: &str, u: &Usage) -> Result<bool> {
        Ok(self.db.execute("UPDATE usage SET cost=cost+?, web_searches=web_searches+?, web_fetches=web_fetches+? WHERE id=? AND day=?",params![u.cost,u.search,u.fetch,id,day])?==1)
    }
    pub fn write(&mut self, row: Row) -> Result<i64> {
        self.pending.push_back(row);
        while let Some(r) = self.pending.front() {
            let u = &r.usage;
            self.db.execute("INSERT INTO usage(ts,user_id,guild_id,model,input_tokens,output_tokens,cache_write_5m_tokens,cache_write_1h_tokens,cache_read_tokens,web_searches,web_fetches,cost,day,month) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![r.ts,r.user,r.guild,r.model,u.input,u.output,u.short,u.long,u.read,u.search,u.fetch,u.cost,r.day,&r.day[..7]])?;
            self.pending.pop_front();
        }
        Ok(self.db.last_insert_rowid())
    }
    pub fn totals(&self, user: &str, day: &str) -> Result<(i64, i64)> {
        let month = &day[..7];
        let reset = self
            .db
            .query_row("SELECT ts FROM daily_resets WHERE user_id=?", [user], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .unwrap_or(0);
        let mut today: i64 = self.db.query_row(
            "SELECT coalesce(sum(cost),0) FROM usage WHERE user_id=? AND day=? AND ts>?",
            params![user, day, reset],
            |r| r.get(0),
        )?;
        let mut total: i64 = self.db.query_row(
            "SELECT coalesce(sum(cost),0) FROM usage WHERE month=?",
            [month],
            |r| r.get(0),
        )?;
        for r in &self.pending {
            if r.day.starts_with(month) {
                total += r.usage.cost;
                if r.user == user && r.day == day && r.ts > reset {
                    today += r.usage.cost
                }
            }
        }
        Ok((today, total))
    }
    pub fn stats(&self, day: &str) -> Result<[i64; 6]> {
        Ok(self.db.query_row("SELECT count(*),sum(cost),sum(input_tokens+cache_read_tokens+cache_write_1h_tokens+cache_write_5m_tokens),sum(cache_read_tokens),sum(web_searches),sum(web_fetches) FROM usage WHERE day=?",[day],|r|{let mut a=[0;6];for(i,x)in a.iter_mut().enumerate(){*x=r.get::<_,Option<i64>>(i)?.unwrap_or(0)}Ok(a)})?)
    }
    pub fn per_user(&self, day: &str) -> Result<Vec<(String, i64, i64)>> {
        Ok(self.db.prepare("SELECT u.user_id,sum(CASE WHEN day=? AND u.ts>coalesce(r.ts,0) THEN cost ELSE 0 END), sum(cost) FROM usage u LEFT JOIN daily_resets r ON u.user_id=r.user_id WHERE month=? GROUP BY u.user_id ORDER BY 3 DESC,1")?.query_map([day,&day[..7]],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?.collect::<rusqlite::Result<_>>()?)
    }
}
