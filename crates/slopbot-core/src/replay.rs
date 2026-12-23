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
        &hex::encode(Sha256::digest(format!("slopbot:{root}")))[..24]
    )
}
#[derive(Clone)]
pub struct Chain {
    pub messages: Vec<V>,
    pub ids: Vec<String>,
    pub authors: Vec<String>,
    /// Authors whose access granted URL or media permissions.
    pub sources: Vec<String>,
    pub tokens: usize,
    pub images: usize,
    pub session: String,
    pub replayed: bool,
    /// Lifetime origin. Carried over when a cached chain is extended.
    pub created: Instant,
    /// When this turn's own content was read. Never carried over.
    pub built: Instant,
    pub user_urls: Vec<String>,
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
            sources: vec![],
            tokens: 0,
            images: 0,
            session: String::new(),
            replayed: false,
            user_urls: vec![],
            search_urls: vec![],
            anchor: None,
        }
    }
}
impl Chain {
    pub fn author(&mut self, author: &str, source: bool) {
        if !self.authors.iter().any(|a| a == author) {
            self.authors.push(author.into());
        }
        if source && !self.sources.iter().any(|a| a == author) {
            self.sources.push(author.into());
        }
    }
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
    changed: HashMap<String, (Instant, bool)>,
    overflow: Option<Instant>,
    bytes: usize,
}
// Charge allocated capacities, including both copies of the answer IDs.
// Allow space for the ordered map's hash table as well as its entries.
pub(crate) fn retained_value(v: &V) -> Option<usize> {
    match v {
        V::String(s) => Some(s.capacity()),
        V::Number(n) => Some(n.as_str().len()),
        V::Array(a) => a
            .iter()
            .try_fold(a.capacity().checked_mul(size_of::<V>())?, |n, v| {
                n.checked_add(retained_value(v)?)
            }),
        V::Object(o) => o.iter().try_fold(
            o.len()
                .max(4)
                .checked_mul(2 * size_of::<(String, V, usize)>())?,
            |n, (k, v)| n.checked_add(k.capacity())?.checked_add(retained_value(v)?),
        ),
        _ => Some(0),
    }
}

fn retained(entry: &Entry) -> Option<usize> {
    use std::mem::size_of;
    let c = &entry.chain;
    let mut n = size_of::<Entry>() + size_of::<Chain>() + 2 * size_of::<usize>();
    for v in [
        &c.ids,
        &c.authors,
        &c.sources,
        &c.user_urls,
        &c.search_urls,
        &entry.answers,
    ] {
        n = n.checked_add(v.capacity().checked_mul(size_of::<String>())?)?;
        for s in v {
            n = n.checked_add(s.capacity())?;
        }
    }
    n = n
        .checked_add(c.session.capacity())?
        .checked_add(entry.fingerprint.capacity())?
        .checked_add(c.anchor.as_ref().map_or(0, String::capacity))?;
    n = n.checked_add(c.messages.capacity().checked_mul(size_of::<V>())?)?;
    c.messages
        .iter()
        .try_fold(n, |n, v| n.checked_add(retained_value(v)?))
}
impl Replay {
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn changed_since(&self, id: &str, at: Instant) -> bool {
        self.overflow.is_some_and(|t| t >= at)
            || self.changed.get(id).is_some_and(|(t, _)| *t >= at)
    }
    pub fn deleted(&self, id: &str) -> bool {
        self.changed.get(id).is_some_and(|(_, deleted)| *deleted)
    }
    pub fn delete(&mut self, id: &str) {
        self.change(id, true);
    }
    pub fn invalidate(&mut self, id: &str) {
        self.change(id, self.deleted(id));
    }
    fn change(&mut self, id: &str, deleted: bool) {
        let now = Instant::now();
        if self.changed.len() >= 16384 {
            self.changed.clear();
            self.overflow = Some(now);
        }
        self.changed.insert(id.to_owned(), (now, deleted));
        self.evict(id)
    }
    pub fn evict(&mut self, id: &str) {
        self.remove_where(|chain| chain.ids.iter().any(|i| i == id))
    }
    pub fn block(&mut self, author: &str) {
        self.remove_where(|chain| chain.authors.iter().any(|a| a == author))
    }
    fn remove_where(&mut self, remove: impl Fn(&Chain) -> bool) {
        self.items.retain(|e| {
            if remove(&e.chain) {
                self.bytes -= e.bytes;
                false
            } else {
                true
            }
        })
    }
    pub fn sweep(&mut self, c: &Cache) {
        self.changed
            .retain(|_, (t, _)| t.elapsed().as_secs() < 3600);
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
                .any(|id| self.changed.get(id).is_some_and(|(t, _)| *t >= chain.built))
        {
            return;
        }
        chain.ids.extend(answers.iter().cloned());
        chain.replayed = true;
        let mut entry = Entry {
            chain: Arc::new(chain),
            answers,
            fingerprint,
            last: Instant::now(),
            bytes: 0,
        };
        let Some(bytes) = retained(&entry) else {
            return;
        };
        let Some(max) = c.replay_max_mb.checked_mul(1024 * 1024) else {
            return;
        };
        if bytes > max {
            return;
        }
        self.sweep(c);
        while self.bytes > max - bytes || self.items.len() >= 2000 {
            self.bytes -= self.items.pop_front().unwrap().bytes;
        }
        entry.bytes = bytes;
        self.bytes += bytes;
        self.items.push_back(entry)
    }
}

#[test]
fn overflow_rejects_only_chains_built_before_invalidation() {
    let c = Cache::default();
    let mut cache = Replay::default();
    let old = Chain::default();
    for i in 0..=16384 {
        cache.invalidate(&i.to_string());
    }
    cache.put(&c, old, vec!["old".into()], "fp".into());
    assert!(cache.get(&c, "old", "fp").is_none());
    cache.put(&c, Chain::default(), vec!["fresh".into()], "fp".into());
    assert!(cache.get(&c, "fresh", "fp").is_some());
}
#[test]
fn replay_charges_owned_metadata_and_duplicate_answer_ids() {
    let c = Cache {
        replay_max_mb: 1,
        ..Default::default()
    };
    let mut cache = Replay::default();
    let mut chain = Chain::default();
    chain.authors.push("a".repeat(200_000));
    chain.user_urls.push("u".repeat(200_000));
    chain.search_urls.push("s".repeat(200_000));
    chain.anchor = Some("k".repeat(100_000));
    chain.session = "s".repeat(100_000);
    cache.put(&c, chain, vec!["x".repeat(100_000)], "f".repeat(100_000));
    assert_eq!(cache.bytes, 0);
}
