// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{V, config::Cache};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

pub fn session(root: &str) -> String {
    format!(
        "ses_{}",
        &hex::encode(Sha256::digest(format!("clanker:{root}")))[..24]
    )
}
#[derive(Clone)]
pub struct Chain {
    pub messages: Vec<V>,
    pub ids: Vec<String>,
    pub authors: Vec<String>,
    pub tokens: usize,
    pub images: usize,
    pub session: String,
    pub replayed: bool,
    /// Lifetime origin. Carried over when a cached chain is extended.
    pub created: Instant,
    /// When this turn's own content was read. Never carried over.
    pub built: Instant,
    pub search_urls: Vec<String>,
    pub anchor: Option<String>,
}
impl Default for Chain {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            created: now,
            built: now,
            messages: vec![],
            ids: vec![],
            authors: vec![],
            tokens: 0,
            images: 0,
            session: String::new(),
            replayed: false,
            search_urls: vec![],
            anchor: None,
        }
    }
}
impl Chain {
    /// Extend a cached prefix while keeping this turn's invalidation cutoff.
    pub fn resume(&mut self, prefix: &Self, anchor: &str) {
        *self = Self {
            built: self.built,
            anchor: Some(anchor.to_owned()),
            ..prefix.clone()
        };
    }
}
struct Entry {
    chain: Arc<Chain>,
    answers: Vec<String>,
    fingerprint: String,
    last: Instant,
    bytes: usize,
}
#[derive(Default)]
pub struct Replay {
    items: VecDeque<Entry>,
    changed: HashMap<String, Instant>,
    overflow: Option<Instant>,
    bytes: usize,
}
impl Replay {
    pub fn invalidate(&mut self, id: &str) {
        let now = Instant::now();
        if self.changed.len() >= 16384 {
            self.changed.clear();
            self.overflow = Some(now);
        }
        self.changed.insert(id.to_owned(), now);
        self.evict(id)
    }
    pub fn evict(&mut self, id: &str) {
        self.items.retain(|e| {
            if e.chain.ids.iter().any(|i| i == id) {
                self.bytes -= e.bytes;
                false
            } else {
                true
            }
        })
    }
    pub fn sweep(&mut self, c: &Cache) {
        self.changed.retain(|_, t| t.elapsed().as_secs() < 3600);
        let ttl = Duration::from_secs(c.replay_ttl_seconds as u64);
        self.items.retain(|e| {
            if e.last.elapsed() >= ttl || e.chain.created.elapsed() >= ttl * 4 {
                self.bytes -= e.bytes;
                false
            } else {
                true
            }
        })
    }
    pub fn get(&mut self, c: &Cache, answer: &str, fp: &str) -> Option<Arc<Chain>> {
        self.sweep(c);
        let i = self
            .items
            .iter()
            .position(|e| e.fingerprint == fp && e.answers.iter().any(|a| a == answer))?;
        let mut e = self.items.remove(i)?;
        e.last = Instant::now();
        let chain = e.chain.clone();
        self.items.push_back(e);
        Some(chain)
    }
    pub fn put(&mut self, c: &Cache, mut chain: Chain, answers: Vec<String>, fingerprint: String) {
        if c.replay_ttl_seconds == 0
            || answers.is_empty()
            || chain.created.elapsed() >= Duration::from_secs(c.replay_ttl_seconds as u64) * 4
            || self.overflow.is_some_and(|t| t >= chain.built)
            || chain
                .ids
                .iter()
                .chain(&answers)
                .any(|id| self.changed.get(id).is_some_and(|t| *t >= chain.built))
        {
            return;
        }
        let bytes = serde_json::to_vec(&chain.messages).unwrap().len()
            + chain.ids.iter().map(String::len).sum::<usize>();
        let max = c.replay_max_mb * 1024 * 1024;
        if bytes > max {
            return;
        }
        self.sweep(c);
        while self.bytes + bytes > max || self.items.len() >= 2000 {
            self.bytes -= self.items.pop_front().unwrap().bytes
        }

        chain.ids.extend(answers.clone());
        chain.replayed = true;
        let now = Instant::now();
        self.bytes += bytes;
        self.items.push_back(Entry {
            chain: Arc::new(chain),
            answers,
            fingerprint,
            bytes,
            last: now,
        })
    }
}
