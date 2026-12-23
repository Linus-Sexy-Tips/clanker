// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{reply::Reply, rest::Rest};
use anyhow::{Result, ensure};
use reqwest::Method;
use slopbot_core::{
    V, array, commands,
    config::id,
    engine::{Engine, Turn},
    render::plain,
    string,
};
use std::{
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Mutex, atomic::AtomicBool},
};
use tokio::{
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep_until},
};

#[derive(Default, Clone)]
pub struct Channel {
    pub name: String,
    pub parent: String,
    pub owner: String,
    pub guild: String,
    pub kind: u64,
}
type Starter = (Instant, Arc<tokio::sync::OnceCell<Option<V>>>);
type Member = Arc<tokio::sync::OnceCell<(Instant, Option<Vec<String>>)>>;
const MEMBER_TTL: u64 = 10;
struct Seen {
    at: Instant,
    content: u64,
    attachments: u64,
}
fn digest(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}
impl Seen {
    fn new(m: &V) -> Self {
        Self {
            at: Instant::now(),
            content: digest(string(&m["content"])),
            attachments: digest(array(&m["attachments"])),
        }
    }
    fn update(&mut self, m: &V) -> bool {
        let before = (self.content, self.attachments);
        if m.get("content").is_some() {
            self.content = digest(string(&m["content"]));
        }
        if m.get("attachments").is_some() {
            self.attachments = digest(array(&m["attachments"]));
        }
        before != (self.content, self.attachments)
    }
}
#[derive(Default)]
pub struct State {
    pub channels: HashMap<String, Channel>,
    starters: HashMap<(String, String), Starter>,
    thread_info: HashMap<String, Arc<tokio::sync::OnceCell<Channel>>>,
    pub guilds: HashMap<String, String>,
    members: HashMap<(String, String), Member>,
    seen: HashMap<String, Seen>,
    pub inserted: HashMap<String, Vec<(String, Vec<String>)>>,
    batches: HashMap<String, VecDeque<Pending>>,
    leaves: VecDeque<Instant>,
    lookups: VecDeque<Instant>,
}
struct Pending {
    reply: Reply,
    user: String,
    first: Instant,
    last: Instant,
}
pub struct App {
    pub bot: String,
    pub engine: Engine,
    pub rest: Rest,
    pub connected: AtomicBool,
    pub presence: watch::Sender<V>,
    pub state: Mutex<State>,
}
fn roles(v: &V) -> Vec<String> {
    array(v)
        .iter()
        .filter_map(V::as_str)
        .filter(|s| id(s))
        .map(String::from)
        .collect()
}
pub fn strip(text: &str, bot: &str, roles: &[String]) -> String {
    let mut s = text
        .replace(&format!("<@{bot}>"), " ")
        .replace(&format!("<@!{bot}>"), " ");
    for r in roles {
        s = s.replace(&format!("<@&{r}>"), " ")
    }
    s
}
fn limited(times: &mut VecDeque<Instant>, limit: usize, secs: u64) -> bool {
    times.retain(|t| t.elapsed().as_secs() < secs);
    if times.len() >= limit {
        return true;
    }
    times.push_back(Instant::now());
    false
}
pub fn valid_thread(v: &V, guild: &str, parent: Option<&str>) -> bool {
    matches!(v["type"].as_u64(), Some(10..=12))
        && v["guild_id"] == guild
        && id(string(&v["parent_id"]))
        && parent.is_none_or(|p| v["parent_id"] == p)
}
impl App {
    pub fn new(engine: Engine, rest: Rest, presence: V) -> (Arc<Self>, watch::Receiver<V>) {
        let (presence, rx) = watch::channel(presence);
        (
            Arc::new(Self {
                bot: rest.token.split('.').next().unwrap().into(),
                engine,
                rest,
                connected: AtomicBool::new(false),
                presence,
                state: Default::default(),
            }),
            rx,
        )
    }
    pub fn heartbeat(self: &Arc<Self>, tasks: &mut JoinSet<()>) {
        self.engine.heartbeat(&self.rest.client, tasks);
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.seen.retain(|_, t| t.at.elapsed().as_secs() < 600);
        }
    }
    pub async fn thread_info(&self, ch: &str, guild: &str) -> Result<Channel> {
        let cell = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.thread_info.len() >= 1024 {
                state.thread_info.clear();
            }
            state.thread_info.entry(ch.into()).or_default().clone()
        };
        let channel = cell
            .get_or_try_init(|| async {
                ensure!(
                    !limited(
                        &mut self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .lookups,
                        30,
                        60
                    ),
                    "thread lookup limit"
                );
                let v = self.rest.get(&format!("/channels/{ch}")).await?;
                ensure!(
                    v["id"] == ch && valid_thread(&v, guild, None),
                    "invalid thread"
                );
                self.remember(&v, guild);
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .channels
                    .get(ch)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("missing thread"))
            })
            .await?;
        Ok(channel.clone())
    }
    pub async fn starter(&self, ch: &str, parent: &str) -> Result<Option<V>> {
        let cell = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let key = (ch.to_owned(), parent.to_owned());
            if state.starters.len() >= 1024 && !state.starters.contains_key(&key) {
                state.starters.clear();
            }
            let cached = state
                .starters
                .entry(key)
                .or_insert_with(|| (Instant::now(), Default::default()));
            if cached.0.elapsed().as_secs() >= 300 {
                *cached = (Instant::now(), Default::default());
            }
            cached.1.clone()
        };
        let value = cell
            .get_or_try_init(|| async {
                if !parent.is_empty()
                    && let Some(msg) = self.message(parent, ch).await?
                {
                    return Ok::<_, anyhow::Error>(Some(msg));
                }
                Ok(self.messages(ch, 1, true).await?.into_iter().next())
            })
            .await?;
        Ok(value.clone())
    }
    pub fn remember(&self, d: &V, guild: &str) {
        let key = string(&d["id"]);
        if !id(key) {
            return;
        }
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.channels.len() >= 50000 {
            st.channels.clear()
        }
        st.thread_info.remove(key);
        let c = st.channels.entry(key.into()).or_default();
        if !guild.is_empty() {
            c.guild = guild.into()
        }
        c.kind = d["type"].as_u64().unwrap_or(c.kind);
        if let Some(name) = d["name"].as_str() {
            c.name = name.into()
        }
        if (10..=12).contains(&c.kind) {
            if let Some(parent) = d["parent_id"].as_str().filter(|s| id(s)) {
                c.parent = parent.into()
            }
            if let Some(owner) = d["owner_id"].as_str() {
                c.owner = owner.into()
            }
        }
    }
    fn leave(self: &Arc<Self>, d: &V, group: bool, tasks: &mut JoinSet<()>) {
        let k = string(&d["id"]).to_owned();
        let cfg = &self.engine.settings.config;
        if tasks.len() >= 128
            || !id(&k)
            || if group {
                cfg.dms.groups
            } else {
                !cfg.access.guilds_leave_unlisted || cfg.guilds.contains_key(&k)
            }
            || !self.engine.due(format!("leave:{k}"), 60)
        {
            return;
        }
        let mut name = plain(
            d["properties"]["name"]
                .as_str()
                .unwrap_or(string(&d["name"])),
        );
        let app = self.clone();
        tasks.spawn(async move {
            if !group
                && name.is_empty()
                && let Ok(g) = app.rest.get(&format!("/guilds/{k}")).await
            {
                name = plain(
                    g["properties"]["name"]
                        .as_str()
                        .unwrap_or(string(&g["name"])),
                );
            }
            let kind = if group {
                "group DM"
            } else {
                "unlisted community"
            };
            let path = if group {
                format!("/channels/{k}")
            } else {
                format!("/users/@me/guilds/{k}")
            };
            if app.rest.call(Method::DELETE, &path, V::Null).await.is_ok()
                && !limited(
                    &mut app
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .leaves,
                    3,
                    3600,
                )
            {
                let _ = app
                    .rest
                    .dm(
                        &app.engine,
                        &app.engine.settings.config.owner_id,
                        &format!(
                            "Left {kind} {} ({k}).",
                            slopbot_core::render::cut(&name, 128)
                        ),
                    )
                    .await;
            }
        });
    }
    pub fn dispatch(self: &Arc<Self>, event: &str, d: &V, tasks: &mut JoinSet<()>) {
        let guild = d["guild_id"].as_str().unwrap_or(string(&d["id"]));
        let key = string(&d["id"]);
        match event {
            "READY" => {
                {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.channels.clear();
                    st.starters.clear();
                    st.thread_info.clear();
                    st.guilds.clear();
                    st.members.clear();
                }
                for g in array(&d["guilds"]) {
                    self.leave(g, false, tasks)
                }
                for ch in array(&d["private_channels"]) {
                    self.remember(ch, "");
                    if ch["type"] == 3 {
                        self.leave(ch, true, tasks)
                    }
                }
            }
            "GUILD_CREATE" | "GUILD_UPDATE" | "THREAD_LIST_SYNC" | "CHANNEL_UPDATE_BULK" => {
                if !self.engine.settings.config.guilds.contains_key(guild) {
                    if event == "GUILD_CREATE" {
                        self.leave(d, false, tasks)
                    }
                    return;
                }
                if let Some(name) = d["properties"]["name"].as_str().or(d["name"].as_str()) {
                    self.state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .guilds
                        .insert(guild.into(), name.into());
                }
                for ch in array(&d["channels"]).iter().chain(array(&d["threads"])) {
                    self.remember(ch, guild)
                }
            }
            "GUILD_DELETE" if d["unavailable"] != true => {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.guilds.remove(guild);
                st.channels.retain(|_, c| c.guild != guild);
                st.members.retain(|(g, _), _| g != guild);
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                self.remember(d, string(&d["guild_id"]));
                if d["type"] == 3 {
                    self.leave(d, true, tasks)
                }
            }
            "CHANNEL_DELETE" | "THREAD_DELETE" => self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .channels
                .retain(|k, c| k != key && c.parent != key),
            "GUILD_MEMBER_UPDATE" | "GUILD_MEMBER_REMOVE" | "GUILD_MEMBER_ADD" => {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let user = d["user"]["id"].as_str().unwrap_or(string(&d["user_id"]));
                st.members.remove(&(guild.into(), user.into()));
            }
            "MESSAGE_DELETE" | "MESSAGE_UPDATE" | "MESSAGE_DELETE_BULK" => {
                if event == "MESSAGE_UPDATE" && d["author"]["id"] == self.bot {
                    return;
                }
                {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if event == "MESSAGE_UPDATE"
                        && (d.get("content").is_none() && d.get("attachments").is_none()
                            || st.seen.get_mut(key).is_some_and(|seen| !seen.update(d)))
                    {
                        return;
                    }
                    for mid in std::iter::once(key).chain(array(&d["ids"]).iter().map(string)) {
                        let channel = string(&d["channel_id"]);
                        st.starters.retain(|(ch, _), (_, cell)| {
                            ch != mid
                                && (ch != channel
                                    || !cell
                                        .get()
                                        .and_then(Option::as_ref)
                                        .is_some_and(|v| v["id"] == mid))
                        });
                    }
                }
                let mut cache = self
                    .engine
                    .replay
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !key.is_empty() {
                    if event == "MESSAGE_UPDATE" {
                        cache.invalidate(key);
                    } else {
                        cache.delete(key);
                    }
                }
                for i in array(&d["ids"]) {
                    cache.delete(string(i))
                }
            }
            "MESSAGE_CREATE" => {
                let user = string(&d["author"]["id"]);
                if !id(key)
                    || !id(user)
                    || !id(string(&d["channel_id"]))
                    || user == self.bot
                    || d["author"]["bot"] == true
                    || d["author"]["system"] == true
                    || !d["webhook_id"].is_null()
                    || !matches!(d["type"].as_u64(), Some(0 | 19))
                    || d["message_reference"]["type"] == 1
                {
                    return;
                }
                if let Some(g) = d["guild_id"].as_str()
                    && !self.engine.settings.config.guilds.contains_key(g)
                {
                    return;
                }
                if d["guild_id"].is_string()
                    && !string(&d["content"]).contains("<@")
                    && d["referenced_message"]["author"]["id"] != self.bot
                {
                    let kind = d["channel_type"].as_u64().or_else(|| {
                        self.state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .channels
                            .get(string(&d["channel_id"]))
                            .map(|c| c.kind)
                    });
                    if !matches!(kind, Some(10..=12)) {
                        return;
                    }
                }
                if tasks.len() >= 128 {
                    return;
                }
                {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if st.seen.len() >= 16384 || st.seen.contains_key(key) {
                        return;
                    }
                    st.seen.insert(key.into(), Seen::new(d));
                }
                let app = self.clone();
                let msg = d.clone();
                let read_at = std::time::Instant::now();
                tasks.spawn(async move {
                    if app.handle(msg, read_at).await.is_err() {
                        tracing::warn!("could not handle message")
                    }
                });
            }
            _ => {}
        }
    }
    // The cell is the generation for one member. Removing it also invalidates
    // in-flight responses, including a 404 racing a rejoin.
    pub async fn member(&self, g: &str, user: &str) -> Result<Option<Vec<String>>> {
        ensure!(id(g) && id(user), "invalid member");
        let key = (g.to_owned(), user.to_owned());
        for _ in 0..3 {
            let cell = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if st.members.len() >= 4096 && !st.members.contains_key(&key) {
                    st.members.retain(|_, v| Arc::strong_count(v) > 1);
                    ensure!(st.members.len() < 4096, "member lookup capacity");
                }
                let entry = st.members.entry(key.clone()).or_default();
                if entry
                    .get()
                    .is_some_and(|(at, _)| at.elapsed().as_secs() >= MEMBER_TTL)
                {
                    *entry = Member::default();
                }
                entry.clone()
            };
            let result = cell
                .get_or_try_init(|| async {
                    let roles = match self.rest.get(&format!("/guilds/{g}/members/{user}")).await {
                        Err(e)
                            if e.downcast_ref::<crate::rest::Error>()
                                .is_some_and(|e| e.0 == 404) =>
                        {
                            None
                        }
                        other => {
                            let v = other?;
                            ensure!(
                                v["roles"].is_array()
                                    && (v["user"]["id"].is_null() || v["user"]["id"] == user),
                                "unconfirmed membership"
                            );
                            Some(roles(&v["roles"]))
                        }
                    };
                    Ok::<_, anyhow::Error>((Instant::now(), roles))
                })
                .await;
            if self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .members
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &cell))
            {
                return Ok(result?.1.clone());
            }
        }
        anyhow::bail!("membership changed during lookup")
    }
    // While streaming, suspend edits on a member event until a new lookup
    // confirms access. Local blocks and changes to grants apply immediately.
    pub fn can_stream(&self, user: &str, guild: Option<&str>) -> Result<bool> {
        let c = &self.engine.settings.config;
        let roles = if let Some(g) = guild {
            let st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((_, Some(roles))) = st
                .members
                .get(&(g.into(), user.into()))
                .and_then(|cell| cell.get())
            else {
                return Ok(false);
            };
            roles.clone()
        } else {
            vec![]
        };
        Ok(self
            .engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .policy(c)?
            .allowed(c, user, guild, &roles))
    }
    pub async fn access(
        &self,
        user: &str,
        guild: Option<&str>,
        benefits: bool,
    ) -> Result<Option<Vec<String>>> {
        let c = &self.engine.settings.config;
        let policy = || {
            self.engine
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .policy(c)
        };
        if !id(user) || policy()?.blocked.contains(user) {
            return Ok(None);
        }
        let mut roles = vec![];
        if let Some(g) = guild {
            if !c.guilds.contains_key(g) {
                return Ok(None);
            }
            let Some(r) = self.member(g, user).await? else {
                return Ok(None);
            };
            roles = r;
        } else if benefits && (c.pro.enabled || c.limits.overrides.iter().any(|o| o.role.is_some()))
        {
            // DM access is independent of guild benefits. Omit unconfirmed
            // roles so the engine interrupts a turn that relied on them.
            for g in c.guilds.keys() {
                if let Ok(Some(r)) = self.member(g, user).await {
                    roles.extend(r)
                }
            }
        }
        // Compare role sets across refreshes, independent of API ordering.
        roles.sort_unstable();
        roles.dedup();
        Ok(policy()?.allowed(c, user, guild, &roles).then_some(roles))
    }
    async fn handle(self: Arc<Self>, msg: V, read_at: std::time::Instant) -> Result<()> {
        let c = &self.engine.settings.config;
        let ch = string(&msg["channel_id"]).to_owned();
        let user = string(&msg["author"]["id"]).to_owned();
        let guild = msg["guild_id"].as_str().map(String::from);
        let mut channel = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .channels
            .get(&ch)
            .cloned()
            .unwrap_or_default();
        let kind = msg["channel_type"].as_u64().unwrap_or(channel.kind);
        let thread = (10..=12).contains(&kind);
        let dm = guild.is_none() && kind == 1;
        if guild.is_none()
            && !(dm && (c.dms.enabled || user == c.owner_id) || kind == 3 && c.dms.groups)
        {
            return Ok(());
        }
        let bot_roles = if let Some(g) = &guild
            && string(&msg["content"]).contains("<@&")
        {
            self.member(g, &self.bot).await?.unwrap_or_default()
        } else {
            vec![]
        };
        let body = string(&msg["content"]);
        let stripped = strip(body, &self.bot, &bot_roles);
        let reference = &msg["referenced_message"];
        let addressed = dm
            || body != stripped
            || (reference["author"]["id"] == self.bot
                && !self
                    .engine
                    .notices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains_key(string(&reference["id"])));
        if !thread && !addressed {
            return Ok(());
        }
        let policy = self
            .engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .policy(c)?;
        if policy.blocked.contains(&user) {
            return Ok(());
        }
        let roles = roles(&msg["member"]["roles"]);
        if !policy.allowed(c, &user, guild.as_deref(), &roles)
            && self.access(&user, guild.as_deref(), false).await?.is_none()
        {
            return Ok(());
        }
        let mut starter = None;
        let mut batch = false;
        if let Some(g) = &guild {
            let group = &c.guilds[g];
            if thread
                && (channel.parent.is_empty()
                    || channel.guild != *g
                    || !(10..=12).contains(&channel.kind))
            {
                channel = self.thread_info(&ch, g).await?;
            }
            if !channel.guild.is_empty() && channel.guild != *g
                || !group.channels.is_empty()
                    && !group.channels.contains(&ch)
                    && !group.channels.contains(&channel.parent)
            {
                return Ok(());
            }
            if thread {
                let parent =
                    if group.channels.is_empty() || group.channels.contains(&channel.parent) {
                        channel.parent.as_str()
                    } else {
                        ""
                    };
                starter = match self.starter(&ch, parent).await {
                    Err(_) if addressed => None,
                    result => result?,
                };
                batch = channel.owner == self.bot
                    || starter
                        .as_ref()
                        .is_some_and(|v| v["author"]["id"] == self.bot);
                if !batch && !addressed {
                    return Ok(());
                }
            }
        }
        let command = if array(&msg["attachments"]).is_empty() {
            commands::parse(
                &stripped,
                user == c.owner_id || policy.admins.contains(&user),
                commands::target,
            )
        } else {
            None
        };
        if command.is_some() {
            self.engine.notice(string(&msg["id"]).into())
        }
        let mut reply = Reply::new(self.clone(), msg, starter, thread, batch);
        reply.parent = channel.parent;
        reply.read_at = read_at;
        if batch && command.is_none() {
            let start = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if st.batches.values().map(VecDeque::len).sum::<usize>() >= 256 {
                    return Ok(());
                }
                let start = !st.batches.contains_key(&ch);
                let q = st.batches.entry(ch.clone()).or_default();
                let now = Instant::now();
                if let Some(last) = q.back_mut()
                    && last.user == user
                    && last.first.elapsed().as_secs() < 15
                {
                    if string(&reply.msg["id"]).parse::<u128>().unwrap_or_default()
                        > string(&last.reply.msg["id"])
                            .parse::<u128>()
                            .unwrap_or_default()
                    {
                        last.reply = reply;
                    }
                    last.last = now;
                    return Ok(());
                }
                if q.len() >= 64 {
                    return Ok(());
                }
                q.push_back(Pending {
                    reply,
                    user,
                    first: now,
                    last: now,
                });
                start
            };
            if start {
                self.drain(&ch).await
            }
        } else {
            self.engine
                .run(
                    &reply,
                    Turn {
                        user,
                        guild,
                        roles,
                        command,
                        channel: ch,
                        batch: false,
                    },
                )
                .await?
        }
        Ok(())
    }
    async fn drain(&self, ch: &str) {
        loop {
            let next = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let q = st.batches.get_mut(ch).unwrap();
                let Some(job) = q.front() else {
                    st.inserted.remove(ch);
                    st.batches.remove(ch);
                    break;
                };
                let when = slopbot_core::batch_deadline(job.first, job.last);
                if when > Instant::now() {
                    Err(when)
                } else {
                    Ok(q.pop_front().unwrap())
                }
            };
            let job = match next {
                Err(t) => {
                    sleep_until(t).await;
                    continue;
                }
                Ok(job) => job,
            };
            let guild = string(&job.reply.msg["guild_id"]);
            let roles = vec![];
            let turn = Turn {
                user: job.user,
                channel: ch.into(),
                guild: Some(guild.into()),
                roles,
                command: None,
                batch: true,
            };
            if self.engine.run(&job.reply, turn).await.is_err() {
                tracing::warn!("thread turn failed")
            }
        }
    }
}
