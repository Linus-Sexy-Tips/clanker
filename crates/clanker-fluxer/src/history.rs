// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{App, media, reply::Reply, rest::Error};
use anyhow::{Result, ensure};
use clanker_core::{
    V, array,
    config::{Tier, id},
    json,
    replay::{Chain, session},
    string,
};
use jiff::Timestamp;
use regex::{Captures, Regex};
use std::{collections::HashSet, sync::LazyLock};
fn snowflake(v: &V) -> u128 {
    string(&v["id"]).parse().unwrap_or(0)
}
fn regular(m: &V) -> bool {
    matches!(m["type"].as_u64(), Some(0 | 19)) && m["author"]["system"] != true
}
impl App {
    pub async fn message(&self, ch: &str, mid: &str) -> Result<Option<V>> {
        ensure!(id(ch) && id(mid), "invalid message");
        match self
            .rest
            .get(&format!("/channels/{ch}/messages/{mid}"))
            .await
        {
            Ok(v) => {
                ensure!(
                    v["channel_id"] == ch && v["id"] == mid,
                    "mismatched history"
                );
                Ok(Some(v))
            }
            Err(e)
                if e.downcast_ref::<Error>()
                    .is_some_and(|e| matches!(e.0, 403 | 404)) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
    pub async fn messages(&self, ch: &str, n: usize, first: bool) -> Result<Vec<V>> {
        ensure!(id(ch), "invalid channel");
        let mut out = vec![];
        let mut before = String::new();
        while out.len() < n {
            let size = (n - out.len()).min(100);
            let query = if first {
                "&after=0".into()
            } else if before.is_empty() {
                String::new()
            } else {
                format!("&before={before}")
            };
            let v = self
                .rest
                .get(&format!("/channels/{ch}/messages?limit={size}{query}"))
                .await?;
            let page = array(&v);
            out.extend(
                page.iter()
                    .filter(|m| m["channel_id"] == ch && id(string(&m["id"])))
                    .cloned(),
            );
            out.sort_by_key(snowflake);
            out.dedup_by_key(|m| snowflake(m));
            if first || page.len() < size || out.is_empty() || out[0]["id"] == before {
                break;
            }
            before = string(&out[0]["id"]).into()
        }
        Ok(out)
    }
    fn label(&self, m: &V, fmt: &str) -> String {
        string(&m["timestamp"])
            .parse::<Timestamp>()
            .map(|t| {
                t.to_zoned_datetime(self.engine.settings.zone.clone())
                    .strftime(fmt)
                    .to_string()
            })
            .unwrap_or_else(|_| "unknown time".into())
    }
    fn name(u: &V) -> String {
        let n = u["global_name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or(u["username"].as_str())
            .unwrap_or("unknown-user");
        n.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    fn resolve(&self, m: &V, guild: &str) -> String {
        static MENTION: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"<(@!?|@&|#)(\d+)>").unwrap());
        static TAG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)</(\s*message\b)").unwrap());
        let content =
            MENTION.replace_all(string(&m["content"]), |caps: &Captures| {
                let id = &caps[2];
                match &caps[1] {
                    "@&" => "@role".into(),
                    "#" => {
                        let st = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let channel =
                            st.channels.get(id).filter(|ch| {
                                ch.guild == guild
                                    && self.engine.settings.config.guilds.get(guild).is_some_and(
                                        |g| {
                                            g.channels.is_empty()
                                                || g.channels.iter().any(|x| x == id)
                                        },
                                    )
                            });
                        format!("#{}", channel.map_or("channel", |ch| &ch.name))
                    }
                    _ => {
                        let user = array(&m["mentions"])
                            .iter()
                            .chain(array(&m["users"]))
                            .find(|u| u["id"] == id);
                        format!(
                            "@{}",
                            user.map(Self::name)
                                .unwrap_or_else(|| "unknown-user".into())
                        )
                    }
                }
            });
        TAG.replace_all(&content, r"<\/$1").into()
    }
}
impl Reply {
    fn context(&self) -> String {
        let st = self
            .app
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let place = if let Some(g) = self.msg["guild_id"].as_str() {
            let name = st.guilds.get(g).map_or("unknown", String::as_str);
            let channel = st
                .channels
                .get(string(&self.msg["channel_id"]))
                .map_or("unknown", |c| &c.name);
            format!("community \"{name}\", channel #{channel}")
        } else if self.msg["channel_type"] == 3 {
            "group DM".into()
        } else {
            "direct message".into()
        };
        format!(
            "[Context: {}, {}]",
            place.split_whitespace().collect::<Vec<_>>().join(" "),
            self.app.label(&self.msg, "%A, %Y-%m-%d")
        )
    }
    async fn user(&self, m: &V, chain: &mut Chain) -> Vec<V> {
        let c = &self.app.engine.settings.config;
        let text = self.app.resolve(m, string(&self.msg["guild_id"]));
        let mut label = format!(
            "[{} · {}]",
            App::name(&m["author"]),
            self.app.label(m, "%Y-%m-%d %H:%M %Z")
        );
        if !text.trim().is_empty() {
            label += &format!("\n<message>\n{text}\n</message>")
        }
        let mut blocks = vec![];
        for a in array(&m["attachments"]) {
            if chain.images < c.context.max_images
                && let Ok((image, tokens)) = media::image(&c.api_url, a, c.context.max_images).await
            {
                chain.tokens += tokens;
                chain.images += 1;
                blocks.push(image)
            } else {
                let name = string(&a["filename"])
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                label += &format!(
                    "\n[attachment: {name} ({}, {} bytes)]",
                    string(&a["content_type"]),
                    a["size"].as_u64().unwrap_or(0)
                )
            }
        }
        if text.trim().is_empty() && array(&m["attachments"]).is_empty() {
            label += "\n(no text)"
        }
        chain.tokens += label.len().div_ceil(2);
        blocks.insert(0, json!({"type":"text","text":label}));
        blocks
    }
    async fn parents(&self, n: usize) -> Result<Vec<V>> {
        let mut list = vec![self.msg.clone()];
        let ch = string(&self.msg["channel_id"]);
        if self.batch {
            let mut history = self.app.messages(ch, n + 1, false).await?;
            history.retain(regular);
            let Some(idx) = history.iter().position(|m| m["id"] == self.msg["id"]) else {
                anyhow::bail!("payer unavailable")
            };
            // Earlier payers can receive their answer after the next payer has posted.
            let later = history.split_off(idx + 1);
            if let Some(inserted) = self
                .app
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .inserted
                .get(ch)
            {
                for (after, ids) in inserted {
                    if let Some(i) = history.iter().position(|m| m["id"] == *after) {
                        let answers = later.iter().filter(|m| {
                            m["author"]["id"] == self.app.bot && ids.iter().any(|id| m["id"] == *id)
                        });
                        history.splice(i + 1..i + 1, answers.cloned());
                    }
                }
            }
            history.reverse();
            list = history
        }
        if let Some(starter) = &self.starter
            && list.last().is_none_or(|m| m["id"] != starter["id"])
        {
            list.push(starter.clone())
        }
        Ok(list)
    }
    pub async fn build(&self, t: &Tier, replay: bool) -> Result<Option<Chain>> {
        let app = &self.app;
        let c = &app.engine.settings.config;
        // Count invalidations that arrive while history is being fetched.
        let mut chain = Chain::default();
        let limit = c.context.max_messages;
        let mut list = self.parents(limit).await?;
        if self.batch && list.len() > limit + 1 {
            return Ok(None);
        }
        let mut seen = HashSet::new();
        let mut items = vec![];
        let mut anchor = replay;
        let mut i = 0;
        let mut root = String::new();
        let mut child = String::new();
        while i < list.len() {
            let m = &list[i];
            i += 1;
            let key = string(&m["id"]);
            if !seen.insert(key.to_owned()) || seen.len() > limit + 50 {
                break;
            }
            root = key.into();
            let assistant = m["author"]["id"] == app.bot;
            if !app
                .engine
                .notices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(key)
            {
                if assistant && anchor {
                    anchor = false;
                    let hit = app
                        .engine
                        .replay
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(&c.cache, key, &t.fingerprint);
                    if let Some(entry) = hit
                        && entry.ids.len() + items.len() <= limit
                        && entry.tokens < t.chain
                    {
                        chain = (*entry).clone();
                        chain.anchor = Some(key.to_owned());
                        break;
                    }
                }
                let pointer = assistant
                    && string(&m["content"]).trim() == "-# 🧵 The full answer is in the thread.";
                let threaded = app
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .channels
                    .get(key)
                    .is_some_and(|ch| ch.owner == app.bot);
                if i > 1 && child != key && (pointer || !assistant && threaded) {
                    let mut parts: Vec<_> = app
                        .messages(key, 14, true)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|v| {
                            regular(v)
                                && !app
                                    .engine
                                    .notices
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .contains_key(string(&v["id"]))
                        })
                        .take_while(|v| v["author"]["id"] == app.bot)
                        .collect();
                    if parts.is_empty() {
                        parts.push(json!({"id":key,"content":"[The full answer was in a thread that is no longer available.]"}))
                    }
                    items.extend(parts.into_iter().rev().map(|v| (true, v)));
                }
                if !pointer {
                    items.push((assistant, m.clone()))
                }
                if items.len() > limit {
                    return Ok(None);
                }
            }
            child = string(&m["channel_id"]).into();
            if i < list.len() || self.thread && self.starter.is_none() {
                continue;
            }
            let r = &m["message_reference"];
            if r["type"] == 1 || r["channel_id"].as_str().is_some_and(|ch| ch != child) {
                break;
            }
            if let Some(parent) = m.get("referenced_message") {
                if parent.is_null() || parent["channel_id"] != child {
                    break;
                }
                list.push(parent.clone())
            } else if let Some(mid) = r["message_id"].as_str()
                && let Some(parent) = app.message(&child, mid).await?
            {
                list.push(parent)
            } else {
                break;
            }
        }
        if chain.session.is_empty() {
            chain.session = session(&root)
        }
        // Check the image and byte budgets before starting media requests.
        let max = c.context.max_images;
        let estimates = items
            .iter()
            .filter(|(bot, _)| !*bot)
            .flat_map(|(_, m)| array(&m["attachments"]))
            .filter_map(|a| media::estimated(a, max))
            .take(max)
            .collect::<Vec<_>>();
        if chain.images + estimates.len() > max
            || chain.tokens + estimates.iter().sum::<usize>() > t.chain
        {
            return Ok(None);
        }
        let mut added = vec![];
        for (assistant, m) in items {
            let key = string(&m["id"]).to_owned();
            let blocks = if assistant {
                let text = string(&m["content"]);
                chain.tokens += text.len().div_ceil(2);
                vec![json!({"type":"text","text":if text.trim().is_empty(){"(no text)"}else{text}})]
            } else {
                self.user(&m, &mut chain).await
            };
            added.push((assistant, blocks, key))
        }
        for (assistant, blocks, key) in added.into_iter().rev() {
            let role = if assistant { "assistant" } else { "user" };
            if chain.messages.is_empty() && assistant {
                chain.tokens += "[Earlier messages aren\x27t available.]".len().div_ceil(2);
                chain.messages.push(json!({"role":"user","content":[{"type":"text","text":"[Earlier messages aren't available.]"}]}))
            }
            if chain.messages.last().is_some_and(|m| m["role"] == role) {
                chain.messages.last_mut().unwrap()["content"]
                    .as_array_mut()
                    .unwrap()
                    .extend(blocks)
            } else {
                chain.messages.push(json!({"role":role,"content":blocks}))
            }
            chain.ids.push(key)
        }
        let context = self.context();
        chain.tokens += context.len().div_ceil(2);
        if chain.tokens > t.chain {
            return Ok(None);
        }
        if let Some(last) = chain.messages.last_mut()
            && last["role"] == "user"
        {
            last["content"]
                .as_array_mut()
                .unwrap()
                .insert(0, json!({"type":"text","text":context}));
        } else {
            anyhow::bail!("invalid trigger")
        }
        Ok(Some(chain))
    }
}
