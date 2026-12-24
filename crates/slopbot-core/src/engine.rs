// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    commands::{self, Command},
    config::{Settings, Tier},
    now,
    provider::{Billing, Frame, Outcome, Providers, turn_timeout},
    replay::{Chain, Replay},
    spend::{self, Usage, day, fmt, usd},
    store::{Row, Store},
};
use anyhow::Result;
use async_trait::async_trait;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};

pub struct Turn {
    pub user: String,
    pub guild: Option<String>,
    pub channel: String,
    pub roles: Vec<String>,
    pub command: Option<Command>,
    pub batch: bool,
}
#[async_trait]
pub trait Platform: Sync {
    /// Refresh platform membership after a queue wait and before any paid work.
    async fn authorize(&self, turn: &Turn) -> Result<Option<Vec<String>>>;
    async fn history(&self, tier: &Tier, replay: bool) -> Result<Option<Chain>>;
    async fn stream(&self, frames: watch::Receiver<Frame>);
    async fn finish(&self, text: &str, notice: bool) -> Result<Vec<String>>;
    async fn react(&self, emoji: &str);
    async fn dm(&self, user: &str, text: &str) -> Result<()>;
    async fn presence(&self, text: String);
    fn state(&self) -> String;
    fn group_names(&self) -> HashMap<String, String> {
        HashMap::new()
    }
    fn customize(&self, _tier: &mut Tier) {}
}
pub struct Engine {
    pub settings: Settings,
    pub store: Mutex<Store>,
    pub replay: Mutex<Replay>,
    pub notices: Mutex<HashMap<String, Instant>>,
    providers: Providers,
    slots: Semaphore,
    capacity: Semaphore,
    users: Mutex<HashMap<String, Arc<Semaphore>>>,
    times: Mutex<HashMap<String, Instant>>,
    started: Instant,
    failed: AtomicUsize,
    stopping: AtomicBool,
    write_error: AtomicBool,
}
struct Account<'a> {
    platform: Option<&'a dyn Platform>,
    engine: &'a Engine,
    turn: &'a Turn,
    tier: &'a Tier,
    deadline: tokio::time::Instant,
    cap: i64,
    alerts: Mutex<Vec<String>>,
    model_row: Mutex<Option<i64>>,
}
impl Account<'_> {
    fn check(&self) -> Result<Option<&'static str>> {
        let s = &self.engine.settings;
        let mut db = self
            .engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.flush()?;
        self.engine.write_error.store(false, Relaxed);
        spend::blocked(&db, &s.config, &self.turn.user, &day(&s.zone), self.cap)
    }
    fn alert(&self, text: String) {
        self.alerts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(text)
    }
}
#[async_trait]
impl Billing for Account<'_> {
    async fn authorized(&self, authors: &[String]) -> Result<bool> {
        let Some(p) = self.platform else {
            return Ok(true);
        };
        let Some(roles) = tokio::time::timeout_at(self.deadline, p.authorize(self.turn)).await??
        else {
            return Ok(false);
        };
        // The asker can still receive an answer, but we can no longer use
        // this turn's original tier, spending allowance or history.
        anyhow::ensure!(
            roles == self.turn.roles && !self.engine.any_blocked(authors)?,
            "turn permissions changed"
        );
        Ok(true)
    }
    fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }
    fn stop_reason(&self) -> Option<&'static str> {
        if self.engine.stopping.load(Relaxed) {
            return Some("I'm shutting down. Please try again in a minute.");
        }
        match self.check() {
            Ok(None) => None,
            Ok(Some(_)) => Some("I stopped here: the spending limit was reached."),
            Err(_) => Some("I couldn't check the spending limit. Please try again later."),
        }
    }
    fn record(&self, provider: &str, mut usage: Usage, cost: Option<i64>) {
        let s = &self.engine.settings;
        let mut db = self
            .engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let d = day(&s.zone);
        let month = &d[..7];
        if let Some(cost) = cost {
            usage.cost = cost
        } else {
            tracing::warn!(provider, "missing cost metadata");
            {
                db.unknown_month = Some(month.into());
                if db.set("unpriced_month", Some(month)).is_err() {
                    tracing::error!("cannot persist missing cost warning")
                }
            }
            if db.mark("unpriced", provider, &d).unwrap_or(false) {
                self.alert(format!(
                    "{provider} omitted cost metadata. Totals include only known charges."
                ))
            }
        }
        tracing::info!(
            provider,
            cost_micros = usage.cost,
            input = usage.input,
            output = usage.output,
            "usage"
        );
        let mut row = self
            .model_row
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let written = if provider == "exa"
            && row.is_some_and(|id| db.web_charge(id, &d, &usage).unwrap_or(false))
        {
            true
        } else {
            let inserted = db.write(Row {
                ts: now(),
                user: self.turn.user.clone(),
                guild: self.turn.guild.clone(),
                model: self.tier.model.clone(),
                day: d.clone(),
                usage,
            });
            if provider != "exa" {
                *row = inserted.as_ref().ok().copied()
            }
            inserted.is_ok()
        };
        if !self.engine.write_error.swap(!written, Relaxed) && !written {
            self.alert(
                "Ledger write failed. Costs are held in memory until the next successful write."
                    .into(),
            )
        }
        if let Ok((_, total)) = db.totals(&self.turn.user, &d)
            && let Ok(Some(pct)) = spend::percent(&db, &s.config, &d, total)
        {
            self.alert(format!(
                "Monthly spend reached {pct}% of the cap ({}).",
                fmt(total)
            ))
        }
    }
    fn fault(&self, provider: &str, status: u16, detail: Option<&str>) {
        if !matches!(status, 401..=403) {
            return;
        }
        let (kind, message) = match (status, detail) {
            (402, _) => (
                "spend limit",
                format!("{provider} reported a spend limit. Check the account and billing."),
            ),
            (403, Some(tag @ ("PROHIBITED_CONTENT" | "CONTENT_FILTER_ERROR"))) => (
                tag,
                format!(
                    "{provider} refused a request ({tag}). Web tools were stopped for that turn; check the {provider} dashboard for warnings."
                ),
            ),
            (403, Some(tag @ "TEAM_BLOCKED")) => (
                tag,
                format!("{provider} blocked API access ({tag}). Check the {provider} dashboard."),
            ),
            (403, Some(tag)) => (
                tag,
                format!(
                    "{provider} returned HTTP 403 ({tag}). Check the account, plan, and API key."
                ),
            ),
            (403, None) => (
                "forbidden",
                format!(
                    "{provider} returned HTTP 403 (forbidden). Check the account, permissions, and API key."
                ),
            ),
            _ => (
                "authentication failure",
                format!(
                    "{provider} reported an authentication failure (HTTP {status}). Check the account and API key."
                ),
            ),
        };
        if self
            .engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mark(kind, provider, &day(&self.engine.settings.zone))
            .unwrap_or(true)
        {
            self.alert(message)
        }
    }
}
impl Engine {
    pub fn new(settings: Settings, store: Store, providers: Providers) -> Self {
        let c = &settings.config;
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            platform = if c.matrix { "matrix" } else { "fluxer" },
            provider = c.model.provider,
            model = c.model.name,
            pro_provider = c.pro.provider.as_deref().filter(|_| c.pro.enabled),
            pro_model = c.pro.model.as_deref().filter(|_| c.pro.enabled),
            tools = c.tools.provider,
            rooms_or_guilds = c.guilds.len(),
            "starting SlopBot"
        );
        let l = &settings.config.limits;
        Self {
            slots: Semaphore::new(l.max_concurrent),
            capacity: Semaphore::new(l.max_concurrent + l.max_queue),
            settings,
            store: Mutex::new(store),
            providers,
            replay: Default::default(),
            notices: Default::default(),
            times: Default::default(),
            users: Default::default(),
            started: Instant::now(),
            failed: AtomicUsize::new(0),
            stopping: AtomicBool::new(false),
            write_error: AtomicBool::new(false),
        }
    }
    pub fn shutdown(&self) {
        self.stopping.store(true, Relaxed);
    }
    pub fn due(&self, key: String, secs: usize) -> bool {
        let mut map = self
            .times
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let interval = Duration::from_secs(secs as u64);
        if map.get(&key).is_some_and(|t| t.elapsed() < interval) {
            return false;
        }
        if map.len() >= 16384 && !map.contains_key(&key) {
            return false;
        }
        map.insert(key, Instant::now());
        true
    }
    pub fn heartbeat(&self, client: &reqwest::Client, tasks: &mut tokio::task::JoinSet<()>) {
        if std::fs::write(&self.settings.heartbeat, []).is_err() {
            tracing::warn!("heartbeat unavailable")
        }
        self.sweep();
        let url = &self.settings.config.health.ping_url;
        if !url.is_empty() && self.due("ping".into(), 300) {
            let req = client.get(url).timeout(Duration::from_secs(10));
            tasks.spawn(async move {
                let _ = req.send().await;
            });
        }
    }
    pub fn sweep(&self) {
        self.times
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, t| t.elapsed().as_secs() < 3600);
        self.notices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, t| t.elapsed().as_secs() < 86400);
        self.replay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sweep(&self.settings.config.cache);
        self.users
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, s| Arc::strong_count(s) > 1)
    }
    pub fn replay_for(&self, answer: &str, fingerprint: &str) -> Result<Option<Arc<Chain>>> {
        let hit = self
            .replay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&self.settings.config.cache, answer, fingerprint);
        if let Some(chain) = &hit
            && self.any_blocked(&chain.authors)?
        {
            self.replay
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .evict(answer);
            return Ok(None);
        }
        Ok(hit)
    }
    fn any_blocked(&self, authors: &[String]) -> Result<bool> {
        let policy = self
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .policy(&self.settings.config)?;
        Ok(authors.iter().any(|a| policy.blocked.contains(a)))
    }
    pub fn notice(&self, id: String) {
        let mut notices = self
            .notices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if notices.len() >= 16384
            && let Some(old) = notices
                .iter()
                .min_by_key(|(_, t)| **t)
                .map(|(id, _)| id.clone())
        {
            notices.remove(&old);
        }
        notices.insert(id, Instant::now());
    }
    pub async fn run(&self, p: &dyn Platform, mut r: Turn) -> Result<()> {
        let s = &self.settings;
        let c = &s.config;
        let l = &c.limits;
        let user = &r.user;
        if !self.due(format!("user:{user}"), l.cooldown_seconds) {
            if self.due(format!("slow:{user}"), 60) {
                p.react("🐢").await
            }
            return Ok(());
        }
        if r.command.is_some() {
            let Some(roles) = p.authorize(&r).await? else {
                return Ok(());
            };
            let Some(cmd) = r.command.take() else {
                return Ok(());
            };
            let active = l.max_concurrent - self.slots.available_permits();
            let queued = l.max_queue + l.max_concurrent - self.capacity.available_permits();
            let replay_entries = self
                .replay
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();
            let status = commands::StatusContext {
                connection: p.state(),
                uptime_secs: self.started.elapsed().as_secs(),
                active,
                queued: queued.saturating_sub(active),
                replay_entries,
                group_names: p.group_names(),
            };
            let a = commands::execute(
                s,
                &self
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                user,
                &roles,
                cmd,
                &status,
            )?;
            if let Some(author) = a.blocked {
                self.replay
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .block(&author);
            }
            if let Some(v) = a.presence {
                p.presence(v).await
            }
            if a.audit {
                let _ = p
                    .dm(
                        &c.owner_id,
                        &format!("Admin {user} made a change. {}", a.text),
                    )
                    .await;
            }
            p.finish(&a.text, true).await?;
            return Ok(());
        }
        let sem = self
            .users
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(user.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone();
        let mut retries = if r.batch { 3 } else { 0 };
        let (_user, _capacity, _slot) = loop {
            if let Ok(u) = sem.try_acquire() {
                if let Ok(q) = self.capacity.try_acquire()
                    && let Ok(Ok(slot)) =
                        tokio::time::timeout(Duration::from_secs(60), self.slots.acquire()).await
                {
                    break (u, q, slot);
                }
                if retries == 0 {
                    if self.due(format!("busy:{}", r.channel), 60) {
                        p.finish(
                            "I'm busy with other requests right now. Please try again in a minute.",
                            true,
                        )
                        .await?;
                    }
                    return Ok(());
                }
            } else if retries == 0 {
                if self.due(format!("slow:{user}"), 60) {
                    p.react("🐢").await
                }
                return Ok(());
            }
            retries -= 1;
            tokio::time::sleep(Duration::from_secs(3)).await
        };
        let Some(roles) = p.authorize(&r).await? else {
            return Ok(());
        };
        r.roles = roles;
        let (pro, personality) = {
            let db = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let policy = db.policy(c)?;

            (policy.pro(c, user, &r.roles), db.setting("personality")?)
        };
        let mut t = s.tier(pro, personality.as_deref());
        p.customize(&mut t);
        let cap = spend::daily(c, user, &r.roles, pro);
        let account = Account {
            platform: Some(p),
            engine: self,
            turn: &r,
            tier: &t,
            deadline: tokio::time::Instant::now() + turn_timeout(&t),
            cap,
            alerts: Default::default(),
            model_row: Default::default(),
        };
        let reason = match account.check() {
            Ok(reason) => reason,
            Err(e) => {
                p.finish(
                    "I couldn't check the spending limit. Please try again later.",
                    true,
                )
                .await?;
                return Err(e);
            }
        };
        if let Some(reason) = reason {
            let date = day(&s.zone);
            let monthly = reason != "daily";
            let due = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .mark(
                    &format!("notice:{reason}"),
                    user,
                    if monthly { &date[..7] } else { &date },
                )
                .unwrap_or(false);
            if !due {
                p.react("⏳").await;
                return Ok(());
            }
            let z = jiff::Timestamp::now().to_zoned_datetime(s.zone.clone());
            let next = z.tomorrow()?.start_of_day()?;
            let mins = (next.timestamp().as_second() - z.timestamp().as_second() + 59) / 60;
            let text = match reason {
                "daily" => format!(
                    "You've reached your daily limit of {}. It resets at midnight {} (in {} h {} min).",
                    fmt(cap),
                    next.strftime("%Z"),
                    mins / 60,
                    mins % 60
                ),
                _ => format!(
                    "I've reached my monthly spend limit of {}. It resets on {}.",
                    fmt(usd(l.monthly_usd)),
                    z.date().last_of_month().tomorrow()?
                ),
            };
            if l.notice == "dm" && r.guild.is_some() && p.dm(user, &text).await.is_ok() {
                p.react("⏳").await
            } else {
                p.finish(&text, true).await?;
            }
            return Ok(());
        }
        let (tx, rx) = watch::channel(Frame::default());
        let produce = async {
            let tx = tx;
            let answer = async {
                for replay in [true, false] {
                    let Some(mut chain) =
                        tokio::time::timeout_at(account.deadline, p.history(&t, replay)).await??
                    else {
                        if replay {
                            continue;
                        }
                        return Ok::<_, anyhow::Error>((
                            Outcome::Notice(format!(
                                "This reply chain is too long for me (my limit is {} messages or about {} tokens). Please start a new one by mentioning me in a fresh message.",
                                c.context.max_messages, t.chain
                            )),
                            Chain::default(),
                        ));
                    };
                    let outcome = self.providers.run(c, &t, &mut chain, &account, &tx).await;
                    if matches!(outcome, Outcome::Rebuild) && replay {
                        if let Some(id) = chain.anchor {
                            self.replay
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .evict(&id)
                        }
                        continue;
                    }
                    return Ok((outcome, chain));
                }
                Ok((Outcome::Failed, Chain::default()))
            };
            let result = answer.await;
            drop(tx);
            result
        };
        let (result, ()) = tokio::join!(produce, p.stream(rx));
        let alerts = std::mem::take(
            &mut *account
                .alerts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for alert in alerts {
            let _ = p.dm(&c.owner_id, &alert).await;
        }
        match result {
            Err(error) if error.is::<crate::QuestionGone>() => return Ok(()),
            Err(error) => {
                tracing::warn!(kind = "history", "platform history unavailable");
                let _ = p.finish("Sorry, something went wrong while I was answering. Please try again in a few minutes.", true).await;
                return Err(error);
            }
            Ok((Outcome::AccessChanged, _)) => return Ok(()),
            Ok((Outcome::Notice(text), _)) => {
                self.failed.store(0, Relaxed);
                p.finish(&text, true).await?;
            }
            Ok((Outcome::Answer(text, reusable), chain)) => {
                let ids = p.finish(&text, false).await.inspect_err(|_| {
                    tracing::warn!(kind = "delivery", "platform delivery failed")
                })?;
                if reusable && !self.any_blocked(&chain.authors)? {
                    self.replay
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .put(&c.cache, chain, ids, t.fingerprint)
                }
                self.failed.store(0, Relaxed);
            }
            _ => {
                if self.failed.fetch_add(1, Relaxed) == 2 {
                    let _ = p.dm(&c.owner_id, "Three answers in a row failed.").await;
                }
                p.finish(
                    &format!(
                        "Sorry, I can't reach {} right now. Please try again in a few minutes.",
                        commands::label(&t.provider)
                    ),
                    true,
                )
                .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn build(caps: bool) -> Engine {
        let s = Settings::parse(
            &format!("owner_id='1'\n[limits]\nenabled={caps}\nmax_concurrent=1\nmax_queue=0"),
            std::path::Path::new("."),
        )
        .unwrap();
        let p = Providers::with_secrets(&s.config, |_| Ok("mock".into())).unwrap();
        Engine::new(s, Store::open(":memory:").unwrap(), p)
    }
    fn turn() -> Turn {
        Turn {
            user: "1".into(),
            guild: None,
            channel: "dm".into(),
            roles: vec![],
            command: None,
            batch: false,
        }
    }
    #[test]
    fn missing_cost_warns_once_and_keeps_known_totals() {
        for enabled in [true, false] {
            let engine = build(enabled);
            let t = engine.settings.tier(false, None);
            let turn = turn();
            let bill = Account {
                platform: None,
                engine: &engine,
                turn: &turn,
                tier: &t,
                deadline: tokio::time::Instant::now() + Duration::from_secs(60),
                cap: 1000,
                alerts: Default::default(),
                model_row: Default::default(),
            };
            bill.record("exa", Usage::default(), Some(125));
            for _ in 0..2 {
                bill.record("neuralwatt", Usage::default(), None);
                bill.record("exa", Usage::default(), None);
            }
            assert_eq!(
                bill.alerts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .len(),
                2
            );
            assert!(bill.stop_reason().is_none());
            engine.shutdown();
            assert!(bill.stop_reason().unwrap().contains("shutting down"));
            assert_eq!(
                engine
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .totals("1", &day(&engine.settings.zone))
                    .unwrap(),
                (125, 125)
            );
        }
    }
    #[test]
    fn guards_survive_disabled_caps() {
        let e = build(false);
        assert!(e.due("1".into(), 5));
        assert!(!e.due("1".into(), 5));
        assert!(e.due("2".into(), 5));
        let slot = e.slots.try_acquire().unwrap();
        assert!(e.slots.try_acquire().is_err());
        drop(slot);
        assert!(e.slots.try_acquire().is_ok());
        let queue = e.capacity.try_acquire().unwrap();
        assert!(e.capacity.try_acquire().is_err());
        drop(queue)
    }

    #[test]
    fn interleaved_web_cost_updates_the_calling_model_row() {
        let engine = build(true);
        let tier = engine.settings.tier(false, None);
        let turn = turn();
        let bill = Account {
            platform: None,
            engine: &engine,
            turn: &turn,
            tier: &tier,
            deadline: tokio::time::Instant::now() + Duration::from_secs(60),
            cap: 1000,
            alerts: Default::default(),
            model_row: Default::default(),
        };
        bill.record("anthropic", Usage::default(), Some(20));
        let date = day(&engine.settings.zone);
        engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write(Row {
                ts: now(),
                day: date.clone(),
                user: "2".into(),
                usage: Usage {
                    cost: 100,
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap();
        bill.record(
            "exa",
            Usage {
                search: 1,
                ..Default::default()
            },
            Some(980),
        );
        assert!(bill.stop_reason().unwrap().contains("limit was reached"));
        let db = engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(db.totals("1", &date).unwrap(), (1000, 1100));
        assert_eq!(db.stats(&date).unwrap(), [2, 1100, 0, 0, 0, 1, 0]);
    }

    #[test]
    fn fault_alerts_scope_by_status_and_tag() {
        let engine = build(true);
        let tier = engine.settings.tier(false, None);
        let turn = turn();
        let bill = Account {
            platform: None,
            engine: &engine,
            turn: &turn,
            tier: &tier,
            deadline: tokio::time::Instant::now() + Duration::from_secs(60),
            cap: 1000,
            alerts: Default::default(),
            model_row: Default::default(),
        };
        bill.fault("exa", 403, Some("PROHIBITED_CONTENT"));
        bill.fault("exa", 403, Some("PROHIBITED_CONTENT"));
        bill.fault("exa", 403, Some("TEAM_BLOCKED"));
        bill.fault("exa", 403, None);
        bill.fault("exa", 401, None);
        bill.fault("exa", 402, None);
        let alerts = bill.alerts.lock().unwrap().clone();
        assert_eq!(alerts.len(), 5);
        assert!(alerts[0].contains("PROHIBITED_CONTENT") && !alerts[0].contains("authentication"));
        assert!(alerts[1].contains("TEAM_BLOCKED"));
        assert!(alerts[2].contains("HTTP 403 (forbidden)"));
        assert!(alerts[3].contains("authentication failure (HTTP 401)"));
        assert!(alerts[4].contains("spend limit"));
    }
}
