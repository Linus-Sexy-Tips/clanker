// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    App,
    app::{strip, valid_thread},
    gateway::presence,
    rest::Error,
};
use anyhow::Result;
use async_trait::async_trait;
use reqwest::Method;
use slopbot_core::{
    V,
    config::{Tier, id},
    engine::Platform,
    json,
    provider::Frame,
    render::{cut, plain, split, units},
    replay::Chain,
    string,
};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use tokio::sync::{Mutex, watch};

pub struct Reply {
    pub app: Arc<App>,
    pub msg: V,
    pub starter: Option<V>,
    pub thread: bool,
    pub batch: bool,
    /// The thread's parent channel.
    pub parent: String,
    /// When the gateway delivered `msg`.
    pub read_at: std::time::Instant,
    output: Mutex<Output>,
}
struct Output {
    channel: String,
    thread: bool,
    moving: bool,
    ids: Vec<String>,
    parts: Vec<String>,
    deleted: std::collections::HashSet<String>,
}
impl Reply {
    pub fn new(app: Arc<App>, msg: V, starter: Option<V>, thread: bool, batch: bool) -> Self {
        let channel = string(&msg["channel_id"]).into();
        let moving = !thread
            && msg["guild_id"].is_string()
            && app.engine.settings.config.replies.thread_after_chars > 0;
        Self {
            app,
            msg,
            starter,
            thread,
            batch,
            parent: String::new(),
            read_at: std::time::Instant::now(),
            output: Mutex::new(Output {
                channel,
                thread,
                moving,
                ids: vec![],
                parts: vec![],
                deleted: Default::default(),
            }),
        }
    }
    async fn authorized(
        &self,
        ch: &str,
        thread: bool,
        benefits: bool,
    ) -> Result<Option<Vec<String>>> {
        let guild = self.msg["guild_id"].as_str();
        let user = string(&self.msg["author"]["id"]);
        if let Some(g) = guild {
            let Some(group) = self.app.engine.settings.config.guilds.get(g) else {
                return Ok(None);
            };
            let mut parent = String::new();
            if thread {
                let v = self.app.rest.get(&format!("/channels/{ch}")).await?;
                let expected = if self.thread {
                    self.parent.as_str()
                } else {
                    string(&self.msg["channel_id"])
                };
                if v["id"] != ch
                    || !valid_thread(&v, g, (!expected.is_empty()).then_some(expected))
                    || self.batch
                        && v["owner_id"].is_string()
                        && v["owner_id"] != self.app.bot
                        && !self
                            .starter
                            .as_ref()
                            .is_some_and(|m| m["author"]["id"] == self.app.bot)
                {
                    return Ok(None);
                }
                parent = string(&v["parent_id"]).to_owned();
            }
            if !group.channels.is_empty()
                && !group.channels.iter().any(|id| id == ch || id == &parent)
            {
                return Ok(None);
            }
        }
        self.app.access(user, guild, benefits).await
    }
    async fn delivery(&self, out: &Output) -> Result<()> {
        for attempt in 0..3 {
            match self.authorized(&out.channel, out.thread, false).await {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => anyhow::bail!("access changed"),
                Err(e)
                    if attempt < 2
                        && e.downcast_ref::<Error>()
                            .is_some_and(|e| matches!(e.0, 0 | 408 | 429 | 500..=599)) =>
                {
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }
    fn can_stream(&self) -> Result<bool> {
        self.app.can_stream(
            string(&self.msg["author"]["id"]),
            self.msg["guild_id"].as_str(),
        )
    }
    async fn move_thread(&self, out: &mut Output) {
        out.moving = false;
        let ch = &out.channel;
        let key = string(&self.msg["id"]);
        let title = plain(&strip(string(&self.msg["content"]), &self.app.bot, &[]));
        let name = if title.is_empty() {
            "SlopBot"
        } else {
            cut(&title, 100)
        };
        let Ok(v) = self
            .app
            .rest
            .call(
                Method::POST,
                &format!("/channels/{ch}/messages/{key}/threads"),
                json!({"name":name}),
            )
            .await
        else {
            return;
        };
        if !valid_thread(&v, string(&self.msg["guild_id"]), Some(ch)) || v["id"] != key {
            return;
        }
        let Some(thread) = v["id"].as_str().filter(|k| id(k)) else {
            return;
        };
        for mid in &out.ids {
            let _ = self
                .app
                .rest
                .call(
                    Method::DELETE,
                    &format!("/channels/{ch}/messages/{mid}"),
                    V::Null,
                )
                .await;
        }
        self.app.remember(&v, string(&self.msg["guild_id"]));
        out.ids.clear();
        out.parts.clear();
        out.channel = thread.into();
        out.thread = true;
    }
    pub(crate) async fn render(
        &self,
        text: &str,
        status: &str,
        finalized: bool,
        notice: bool,
    ) -> Result<Vec<String>> {
        let mut out = self.output.lock().await;
        let limit = self.app.engine.settings.config.replies.thread_after_chars;
        if out.moving && !notice && units(slopbot_core::render::answer_text(text).trim()) > limit {
            self.delivery(&out).await?;
            self.move_thread(&mut out).await
        }
        if finalized {
            self.delivery(&out).await?;
        } else if !self.can_stream()? {
            return Ok(vec![]);
        }
        let mut text = if out.moving && !finalized {
            String::new()
        } else {
            text.trim().to_owned()
        };
        if !status.trim().is_empty() {
            text += &format!("\n-# {status}")
        }
        let parts = split(&text, 4000);
        let guild = self.msg["guild_id"].as_str();
        let mut failed_edit = None;
        for (i, part) in parts.iter().enumerate() {
            if out.parts.get(i) == Some(part)
                || out.ids.get(i).is_some_and(|id| out.deleted.contains(id))
            {
                continue;
            }
            let reply = if out.thread {
                None
            } else if i == 0 {
                self.msg["id"].as_str()
            } else {
                out.ids[..i]
                    .iter()
                    .rev()
                    .find(|id| !out.deleted.contains(*id))
                    .map(String::as_str)
                    .or_else(|| self.msg["id"].as_str())
            };
            let edit = out.ids.get(i).map(String::as_str);
            let send = |body| {
                self.app.rest.send(
                    &out.channel,
                    guild,
                    reply,
                    edit,
                    body,
                    !out.thread && i == 0 && guild.is_some(),
                )
            };
            let mut result = send(part).await;
            if edit.is_some()
                && let Err(e) = &result
                && e.downcast_ref::<Error>()
                    .is_some_and(|e| e.0 == 0 || e.0 >= 500)
            {
                tokio::time::sleep(Duration::from_millis(500)).await;
                anyhow::ensure!(self.can_stream()?, "access changed");
                result = send(part).await;
            }
            if let Err(e) = &result
                && e.downcast_ref::<Error>()
                    .is_some_and(|e| e.1 == "CONTENT_BLOCKED")
            {
                anyhow::ensure!(self.can_stream()?, "access changed");
                result = send("_(Part of this reply was blocked by the server's content filter.)_")
                    .await;
            }
            let mid = match result {
                Err(e)
                    if edit.is_some() && e.downcast_ref::<Error>().is_some_and(|e| e.0 == 404) =>
                {
                    self.app
                        .engine
                        .replay
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .invalidate(&out.ids[i]);
                    let deleted = out.ids[i].clone();
                    out.deleted.insert(deleted);
                    continue;
                }
                Err(e) if edit.is_some() => {
                    // Keep the old part and finish the tail. An incomplete answer
                    // must not enter replay as if all edits had succeeded.
                    failed_edit = Some(e);
                    continue;
                }
                other => other?,
            };
            if i == out.ids.len() {
                out.ids.push(mid);
                out.parts.push(part.clone())
            } else {
                out.parts[i] = part.clone()
            }
        }
        if finalized {
            while out.ids.len() > parts.len() {
                let id = out.ids.pop().unwrap();
                out.parts.pop();
                let _ = self
                    .app
                    .rest
                    .call(
                        Method::DELETE,
                        &format!("/channels/{}/messages/{id}", out.channel),
                        V::Null,
                    )
                    .await;
            }
            if notice {
                for id in &out.ids {
                    self.app.engine.notice(id.clone())
                }
            }
        }
        if let Some(error) = failed_edit {
            return Err(error);
        }
        Ok(out
            .ids
            .iter()
            .filter(|id| !out.deleted.contains(*id))
            .cloned()
            .collect())
    }
}
#[async_trait]
impl Platform for Reply {
    async fn authorize(&self, turn: &slopbot_core::engine::Turn) -> Result<Option<Vec<String>>> {
        self.authorized(&turn.channel, self.thread, true).await
    }
    async fn history(&self, tier: &Tier, replay: bool) -> Result<Option<Chain>> {
        self.build(tier, replay).await
    }
    async fn stream(&self, mut rx: watch::Receiver<Frame>) {
        let mut tick = tokio::time::interval(Duration::from_secs(8));
        let mut edit = tokio::time::interval(Duration::from_millis(1500));
        edit.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut dirty = false;
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() { break }
                    dirty = true
                }
                _ = edit.tick(), if dirty => {
                    let f = rx.borrow_and_update().clone();
                    let _ = self.render(&f.text, &f.status, false, false).await;
                    dirty = false;
                }
                _ = tick.tick() => {
                    let output = self.output.lock().await;
                    if output.ids.is_empty() && self.can_stream().unwrap_or(false) {
                        let path = format!("/channels/{}/typing", output.channel);
                        let _ = self.app.rest.call(Method::POST, &path, V::Null).await;
                    }
                }
            }
        }
    }
    async fn finish(&self, text: &str, notice: bool) -> Result<Vec<String>> {
        let ids = self.render(text, "", true, notice).await?;
        if self.batch && !notice {
            let mut st = self
                .app
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let refs = st
                .inserted
                .entry(string(&self.msg["channel_id"]).into())
                .or_default();
            if refs.len() >= 64 {
                refs.remove(0);
            }
            refs.push((string(&self.msg["id"]).into(), ids.clone()));
        }
        Ok(ids)
    }
    async fn react(&self, emoji: &str) {
        let emoji = emoji.replace('\u{fe0f}', "");
        let path = format!(
            "/channels/{}/messages/{}/reactions/{}/@me",
            string(&self.msg["channel_id"]),
            string(&self.msg["id"]),
            percent_encoding::utf8_percent_encode(&emoji, percent_encoding::NON_ALPHANUMERIC)
        );
        let _ = self.app.rest.call(Method::PUT, &path, V::Null).await;
    }
    async fn dm(&self, user: &str, text: &str) -> Result<()> {
        self.app.rest.dm(&self.app.engine, user, text).await
    }
    async fn presence(&self, text: String) {
        self.app.presence.send_replace(presence(
            &self.app.engine.settings.config.presence.status,
            &text,
        ));
    }
    fn state(&self) -> String {
        if self.app.connected.load(Relaxed) {
            "connected"
        } else {
            "disconnected"
        }
        .into()
    }
    fn group_names(&self) -> std::collections::HashMap<String, String> {
        self.app
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .guilds
            .clone()
    }
}
