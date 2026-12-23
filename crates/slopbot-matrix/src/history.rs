// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{app::fetch, event::Message, media, reply::Reply};
use anyhow::{Result, ensure};
use matrix_sdk::{
    room::{IncludeRelations, RelationsOptions},
    ruma::{EventId, events::relation::RelationType},
};
use slopbot_core::{
    config::Tier,
    json,
    replay::{Chain, session},
    string,
};
use std::collections::HashSet;

impl Reply {
    async fn relations(&self, id: &str, kind: RelationType, limit: usize) -> Result<Vec<Message>> {
        let opts = RelationsOptions {
            include_relations: IncludeRelations::RelationsOfType(kind),
            limit: Some(u32::try_from(limit)?.into()),
            ..Default::default()
        };
        self.room
            .relations(EventId::parse(id)?, opts)
            .await?
            .chunk
            .iter()
            .map(Message::read)
            .collect()
    }
    async fn parents(&self, limit: usize) -> Result<Vec<Message>> {
        let mut out = vec![self.msg.clone()];
        if let Some(root) = self.msg.thread() {
            let history = self
                .relations(root, RelationType::Thread, limit + 1)
                .await?;
            out = window(&self.msg, root, &self.app.config.user_id, history, limit);
            if out.len() < limit {
                out.push(fetch(&self.room, root).await?);
            }
            return Ok(out);
        }
        let mut seen = HashSet::new();
        while out.len() <= limit {
            let Some(id) = out.last().and_then(Message::parent) else {
                break;
            };
            if !seen.insert(id.to_owned()) {
                break;
            }
            let Ok(prev) = fetch(&self.room, id).await else {
                break;
            };
            if !prev.historical() || prev.time() < self.boundary {
                break;
            }
            out.push(prev);
        }
        Ok(out)
    }
    async fn latest(&self, m: &Message, encrypted: bool) -> String {
        // A replacement is a separate event. On cache misses retrieve the
        // author's latest edit, otherwise a streamed draft becomes history.
        if let Ok(edits) = self.relations(m.id(), RelationType::Replacement, 10).await {
            for edit in edits {
                if let Some(text) = replacement(
                    m,
                    &edit,
                    self.app.config.e2ee.strict_verification,
                    encrypted,
                    if m.sender() == self.app.config.user_id {
                        i64::MAX
                    } else {
                        self.msg.time()
                    },
                ) {
                    return text.into();
                }
            }
        }
        m.body().into()
    }
    pub async fn build(&self, t: &Tier, replay: bool) -> Result<Option<Chain>> {
        let engine = &self.app.engine;
        let c = &engine.settings.config;
        // The question's text comes from its sync event, so count invalidations
        // from when that event was read.
        let mut chain = Chain {
            built: self.msg.read_at,
            ..Default::default()
        };
        let limit = c.context.max_messages;
        let encrypted = crate::app::encrypted(&self.room).await?;
        let history = self.parents(limit).await?;
        if history.len() > limit {
            return Ok(None);
        }
        let policy = self.app.policy()?;
        let mut add = vec![];
        for m in history {
            if !m.historical()
                || policy.blocked.contains(m.sender())
                || m.sender() == self.app.config.user_id && m.automated()
                || m.time() < self.boundary
                || engine
                    .notices
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains_key(m.id())
            {
                continue;
            }
            if !m
                .trust
                .permits(false, self.app.config.e2ee.strict_verification, encrypted)
            {
                continue;
            }
            let bot = m.sender() == self.app.config.user_id;
            if bot && replay {
                let hit = engine.replay_for(m.id(), &t.fingerprint)?;
                if let Some(hit) = hit
                    && hit.ids.len() + add.len() <= limit
                    && hit.tokens < t.chain
                {
                    let mut allowed = true;
                    for author in &hit.sources {
                        if !self.app.allowed(&self.room, author, self.dm).await? {
                            allowed = false;
                            break;
                        }
                    }
                    if allowed {
                        chain.resume(&hit, m.id());
                        break;
                    }
                }
            }
            add.push((bot, m));
        }
        ensure!(
            add.first().is_some_and(|(_, m)| m.id() == self.msg.id()),
            "payer unavailable"
        );
        if chain.session.is_empty() {
            chain.session = session(add.last().unwrap().1.id());
        }
        for (bot, m) in add.into_iter().rev() {
            let mut blocks = Vec::new();
            let mut source = false;
            let mut label = if bot {
                self.latest(&m, encrypted).await
            } else {
                let time = jiff::Timestamp::from_millisecond(m.time())?
                    .to_zoned_datetime(engine.settings.zone.clone());
                let context = if m.id() == self.msg.id() {
                    format!(
                        "[Context: Matrix {}, {}]\n",
                        if self.dm { "direct message" } else { "room" },
                        time.strftime("%A, %Y-%m-%d")
                    )
                } else {
                    String::new()
                };
                let body = if m.id() == self.msg.id() {
                    m.body().to_owned()
                } else {
                    self.latest(&m, encrypted).await
                };
                let text = matches!(
                    string(&m.content()["msgtype"]),
                    "m.text" | "m.emote" | "m.notice"
                );
                let urls = if text {
                    slopbot_core::exa::user_urls(&body)
                } else {
                    vec![]
                };
                source = !m.automated()
                    && (!text || !urls.is_empty())
                    && self.app.allowed(&self.room, m.sender(), self.dm).await?;
                if source {
                    chain.user_urls.extend(urls);
                }
                chain.author(m.sender(), source);
                let body = slopbot_core::escape_message(&body);
                format!(
                    "{context}[{} · {}]\n<message>{body}</message>",
                    m.sender(),
                    time.strftime("%F %R %Z")
                )
            };
            let content = m.content();
            if source && !matches!(string(&content["msgtype"]), "m.text" | "m.emote") {
                let count = c.context.max_images;
                if chain.images < count
                    && media::candidate(content, count)
                    && let Ok((block, cost)) =
                        media::download(&self.app.client, content, count).await
                {
                    chain.images += 1;
                    chain.tokens += cost;
                    blocks.push(block);
                } else {
                    label.push_str(&format!(
                        "\n[attachment: {} ({} bytes)]",
                        slopbot_core::render::plain(string(&content["info"]["mimetype"])),
                        content["info"]["size"].as_u64().unwrap_or_default()
                    ));
                }
            }
            chain.tokens += label.len().div_ceil(2);
            if chain.tokens > t.chain {
                return Ok(None);
            }
            blocks.insert(0, json!({"type":"text","text":label}));
            let role = if bot { "assistant" } else { "user" };
            if bot && chain.messages.is_empty() {
                chain.messages.push(json!({"role":"user","content":[{"type":"text","text":"Earlier messages unavailable."}]}));
            }
            if let Some(last) = chain.messages.last_mut()
                && last["role"] == role
            {
                last["content"].as_array_mut().unwrap().extend(blocks)
            } else {
                chain.messages.push(json!({"role":role,"content":blocks}));
            }
            chain.ids.push(m.id().into());
        }
        ensure!(
            self.app
                .allowed(&self.room, self.msg.sender(), self.dm)
                .await?,
            "access changed"
        );
        Ok(Some(chain))
    }
}

pub fn replacement<'a>(
    original: &Message,
    edit: &'a Message,
    strict: bool,
    encrypted: bool,
    cutoff: i64,
) -> Option<&'a str> {
    if edit.time() > cutoff
        || edit.time() < original.time()
        || edit.sender() != original.sender()
        || edit.invalidates() != Some(original.id())
        || edit.raw["type"] != "m.room.message"
        || !edit.raw["unsigned"]["redacted_because"].is_null()
        || !edit.trust.permits(false, strict, encrypted)
        || !original.trust.permits(false, strict, encrypted)
    {
        return None;
    }
    edit.content()["m.new_content"]["body"].as_str()
}
pub fn window(
    payer: &Message,
    root: &str,
    bot: &str,
    history: Vec<Message>,
    limit: usize,
) -> Vec<Message> {
    let mut out = vec![payer.clone()];
    let Some(at) = history.iter().position(|m| m.id() == payer.id()) else {
        return out;
    };
    let mut history = history;
    let older = history.split_off(at + 1);
    // A previous payer's answer can land after this payer posted.
    // Only insert the bot's explicit replies to earlier requests.
    for older_msg in older {
        if older_msg.thread() != Some(root) || !older_msg.historical() {
            continue;
        }
        let replies = history[..at].iter().filter(|reply| {
            reply.sender() == bot
                && reply.thread() == Some(root)
                && reply.parent() == Some(older_msg.id())
                && reply.regular()
        });
        out.extend(replies.cloned());
        out.push(older_msg);
    }
    out.truncate(limit);

    out
}
