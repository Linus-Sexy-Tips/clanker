// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{reply::Reply, rest::Rest};
use anyhow::{Result, ensure};
use clanker_core::{
    V, array, commands,
    config::id,
    engine::{Engine, Turn},
    render::plain,
    string,
};
use reqwest::Method;
use std::{
    collections::{HashMap, VecDeque},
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
#[derive(Default)]
pub struct State {
    pub channels: HashMap<String, Channel>,
    starters: HashMap<String, Starter>,
    thread_info: HashMap<String, Arc<tokio::sync::OnceCell<Channel>>>,
    pub guilds: HashMap<String, String>,
    members: HashMap<(String, String), (Instant, Vec<String>)>,
    seen: HashMap<String, Instant>,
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
            state
                .members
                .retain(|_, (t, _)| t.elapsed().as_secs() < 300);
            state.seen.retain(|_, t| t.elapsed().as_secs() < 600);
        }
    }
    async fn thread_info(&self, ch: &str, guild: &str) -> Result<Channel> {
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
                ensure!(v["id"] == ch && v["guild_id"] == guild, "invalid thread");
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
            if state.starters.len() >= 1024 && !state.starters.contains_key(ch) {
                state.starters.clear();
            }
            let cached = state
                .starters
                .entry(ch.into())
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
        if !id(&k)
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
                            clanker_core::render::cut(&name, 128)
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
                if event == "GUILD_CREATE" {
                    let app = self.clone();
                    let g = guild.to_owned();
                    tasks.spawn(async move {
                        app.member(&g, &app.bot).await;
                    });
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
            "GUILD_MEMBER_UPDATE" | "GUILD_MEMBER_REMOVE" => {
                let user = string(&d["user"]["id"]);
                if id(user) && id(guild) {
                    self.cache_member(
                        guild,
                        user,
                        if event.ends_with("REMOVE") {
                            vec![]
                        } else {
                            roles(&d["roles"])
                        },
                    )
                }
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
                    for mid in std::iter::once(key).chain(array(&d["ids"]).iter().map(string)) {
                        st.starters.remove(mid);
                        let channel = string(&d["channel_id"]);
                        if st
                            .starters
                            .get(channel)
                            .and_then(|(_, c)| c.get())
                            .and_then(Option::as_ref)
                            .is_some_and(|v| v["id"] == mid)
                        {
                            st.starters.remove(channel);
                        }
                    }
                }
                let mut cache = self
                    .engine
                    .replay
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !key.is_empty() {
                    cache.invalidate(key);
                }
                for i in array(&d["ids"]) {
                    cache.invalidate(string(i))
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
                if self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .seen
                    .insert(key.into(), Instant::now())
                    .is_some()
                {
                    return;
                }
                if d["member"]["roles"].is_array() && d["guild_id"].is_string() {
                    self.cache_member(guild, user, roles(&d["member"]["roles"]))
                }
                let app = self.clone();
                let msg = d.clone();
                tasks.spawn(async move {
                    if app.handle(msg).await.is_err() {
                        tracing::warn!("could not handle message")
                    }
                });
            }
            _ => {}
        }
    }
    fn cache_member(&self, g: &str, user: &str, roles: Vec<String>) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.members.len() >= 10000 {
            st.members.clear()
        }
        st.members
            .insert((g.into(), user.into()), (Instant::now(), roles));
    }
    pub async fn member(&self, g: &str, user: &str) -> Vec<String> {
        let key = (g.to_owned(), user.to_owned());
        if let Some((t, r)) = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .members
            .get(&key)
            && t.elapsed().as_secs() < 300
        {
            return r.clone();
        }
        let start = Instant::now();
        let Ok(v) = self.rest.get(&format!("/guilds/{g}/members/{user}")).await else {
            return vec![];
        };
        let r = roles(&v["roles"]);
        if let Some((t, new)) = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .members
            .get(&key)
            && *t >= start
        {
            return new.clone();
        }
        self.cache_member(g, user, r.clone());
        r
    }
    async fn handle(self: Arc<Self>, msg: V) -> Result<()> {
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
            self.member(g, &self.bot).await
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
        if policy.blocked.contains(&user) && user != c.owner_id {
            return Ok(());
        }
        let mut roles = vec![];
        if let Some(g) = &guild {
            roles = self.member(g, &user).await
        }
        if !policy.allowed(c, &user, guild.as_deref(), &roles) {
            return Ok(());
        }
        if guild.is_none() {
            for g in c.guilds.keys() {
                roles.extend(self.member(g, &user).await)
            }
        }
        let mut starter = None;
        let mut batch = false;
        if let Some(g) = &guild {
            let group = &c.guilds[g];
            if thread && channel.parent.is_empty() {
                match self.thread_info(&ch, g).await {
                    Ok(info) => channel = info,
                    Err(_)
                        if addressed
                            && (group.channels.is_empty() || group.channels.contains(&ch)) => {}
                    Err(e) => return Err(e),
                }
            }
            if !channel.guild.is_empty() && channel.guild != *g
                || !group.channels.is_empty()
                    && !group.channels.contains(&ch)
                    && !group.channels.contains(&channel.parent)
            {
                return Ok(());
            }
            if thread {
                starter = match self.starter(&ch, &channel.parent).await {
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
        let reply = Reply::new(self.clone(), msg, starter, thread, batch);
        if batch && command.is_none() {
            let start = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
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
                let when = clanker_core::batch_deadline(job.first, job.last);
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
            let roles = self.member(guild, &job.user).await;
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
