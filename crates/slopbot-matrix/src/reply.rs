// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{app::App, event::Message, render};
use anyhow::{Context, Result, ensure};
use matrix_sdk::{
    Room,
    ruma::{
        EventId, UserId,
        api::client::{
            receipt::create_receipt::v3::ReceiptType,
            typing::create_typing_event::v3::{Request, Typing, TypingInfo},
        },
        events::receipt::ReceiptThread,
    },
};
use slopbot_core::{
    V,
    config::Tier,
    engine::{Platform, Turn},
    json,
    provider::Frame,
    replay::{Chain, session},
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::interval};

#[derive(Clone)]
struct Draft {
    id: String,
    thread: Option<String>,
}
pub struct Reply {
    pub app: Arc<App>,
    pub room: Room,
    pub msg: Message,
    pub dm: bool,
    pub boundary: i64,
    pub privileged: bool,
    pub(crate) generation: Option<i64>,
    draft: Mutex<Option<Draft>>,
}
pub fn auto_thread(notice: bool, threshold: usize, text: &str) -> bool {
    !notice && threshold > 0 && slopbot_core::render::answer_text(text).chars().count() > threshold
}
pub fn compose(text: &str, status: &str) -> String {
    let text = text.trim();
    let status = status.trim();
    match (text.is_empty(), status.is_empty()) {
        (true, true) => String::new(),
        (true, false) => format!("*{status}*"),
        (false, true) => text.into(),
        (false, false) => format!("{text}\n\n*{status}*"),
    }
}
pub fn stream_thread(
    existing: Option<&str>,
    question: &str,
    threshold: usize,
    text: &str,
    status: &str,
) -> Option<Option<String>> {
    if let Some(root) = existing {
        return Some(Some(root.to_owned()));
    }
    if threshold == 0 {
        return Some(None);
    }
    if !status.trim().is_empty() || auto_thread(false, threshold, text) {
        return Some(Some(question.to_owned()));
    }
    None
}
impl Reply {
    pub fn new(app: Arc<App>, room: Room, msg: Message, dm: bool, boundary: i64) -> Self {
        let generation = app
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation(room.room_id().as_str())
            .ok()
            .flatten();
        Self {
            generation,
            privileged: false,
            app,
            room,
            msg,
            dm,
            boundary,
            draft: Mutex::new(None),
        }
    }
    pub fn current(&self) -> Result<bool> {
        Ok(self.generation.is_some()
            && self.generation
                == self
                    .app
                    .db
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .generation(self.room.room_id().as_str())?)
    }
    pub async fn refuse_unverified(&self) -> Result<()> {
        let lock = self.app.lock(&self.room);
        let _guard = lock.lock().await;
        // Only this fixed notice may bypass sender verification.
        ensure!(
            self.app
                .allowed(&self.room, self.msg.sender(), self.dm)
                .await?
                && self.current()?,
            "access changed"
        );
        let msg = json!({
            "msgtype":"m.notice",
            "body":"Use a verified, cross-signed device in an encrypted room for this request.",
            "m.relates_to":render::relation(self.msg.id(), self.msg.thread())
        });
        let sent = self.room.send_raw("m.room.message", msg).await?;
        self.app.engine.notice(sent.response.event_id.to_string());
        Ok(())
    }
    async fn can_send(&self) -> Result<bool> {
        let encrypted = crate::app::encrypted(&self.room).await?;
        Ok(self.msg.trust.permits(
            self.privileged,
            self.app.config.e2ee.strict_verification,
            encrypted,
        ) && self
            .app
            .allowed(&self.room, self.msg.sender(), self.dm)
            .await?
            && self.current()?)
    }
    fn thread(&self, text: &str, notice: bool, draft: Option<&Draft>) -> Option<String> {
        if let Some(d) = draft {
            return d.thread.clone();
        }
        let threshold = self.app.engine.settings.config.replies.thread_after_chars;
        self.msg
            .thread()
            .map(str::to_owned)
            .or_else(|| auto_thread(notice, threshold, text).then(|| self.msg.id().to_owned()))
    }
    async fn typing(&self, on: bool) {
        let state = if on {
            Typing::Yes(TypingInfo::new(Duration::from_secs(30)))
        } else {
            Typing::No
        };
        let _ = self
            .app
            .client
            .send(Request::new(
                self.room.own_user_id().into(),
                self.room.room_id().into(),
                state,
            ))
            .await;
    }
    async fn post(
        &self,
        text: &str,
        notice: bool,
        partial: bool,
        forced_thread: Option<Option<String>>,
    ) -> Result<Vec<String>> {
        let id = self.room.room_id().as_str();
        let draft = self
            .draft
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let thread = forced_thread.unwrap_or_else(|| self.thread(text, notice, draft.as_ref()));
        let rel = render::relation(self.msg.id(), thread.as_deref());
        let parts = render::parts(text, notice, &rel, draft.as_ref().map(|d| d.id.as_str()))?;
        if partial && parts.len() != 1 {
            return Ok(vec![]);
        }
        let mut ids = vec![];
        let lock = self.app.lock(&self.room);
        let _guard = lock.lock().await;
        for (i, msg) in parts.into_iter().enumerate() {
            ensure!(self.can_send().await?, "access changed");
            let sent = self
                .room
                .send_raw("m.room.message", msg)
                .await?
                .response
                .event_id
                .to_string();
            let key = if i == 0 {
                draft.as_ref().map_or(sent, |d| d.id.clone())
            } else {
                sent
            };
            if notice {
                self.app.engine.notice(key.clone())
            }
            if i == 0 && thread.as_deref() == Some(self.msg.id()) && !notice {
                self.app
                    .db
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remember(id, self.msg.id())?;
            }
            if partial {
                *self
                    .draft
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Draft {
                    id: key.clone(),
                    thread: thread.clone(),
                });
            }
            ids.push(key);
        }
        Ok(ids)
    }
}
impl App {
    pub fn lock(&self, room: &Room) -> Arc<tokio::sync::Mutex<()>> {
        self.sends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(room.room_id().to_string())
            .or_default()
            .clone()
    }
}
#[async_trait::async_trait]
impl Platform for Reply {
    async fn authorize(&self, turn: &Turn) -> Result<Option<Vec<String>>> {
        Ok((turn.user == self.msg.sender() && self.can_send().await?).then(Vec::new))
    }
    fn customize(&self, t: &mut Tier) {
        let id = self.room.room_id().as_str();
        if let Some(r) = self.app.config.rooms.get(id) {
            if let Some(prompt) = &r.prompt {
                t.system.push_str("\n\n");
                t.system.push_str(prompt);
            }
            if let Some(model) = &r.model {
                t.model = model.clone();
            }
        }
        t.fingerprint = session(&format!(
            "{}:{id}:{}:{}:{}",
            t.fingerprint, self.boundary, t.model, t.system
        ));
    }
    async fn history(&self, t: &Tier, replay: bool) -> Result<Option<Chain>> {
        self.build(t, replay).await
    }
    async fn stream(&self, mut rx: watch::Receiver<Frame>) {
        let mut typing = interval(Duration::from_secs(15));
        let cadence = Duration::from_millis(self.app.config.edit_interval_ms);
        let mut last = String::new();
        let mut last_edit: Option<tokio::time::Instant> = None;
        let sleep = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(sleep);
        let mut armed = false;
        loop {
            tokio::select! {
                result = rx.changed() => {
                    if result.is_err() { break }
                    if self.app.config.stream && !armed {
                        let next = last_edit.map_or_else(tokio::time::Instant::now, |t| t + cadence);
                        sleep.as_mut().reset(next);
                        armed = true;
                    }
                }
                _ = typing.tick() => self.typing(true).await,
                _ = &mut sleep, if armed => {
                    armed = false;
                    let frame = rx.borrow_and_update().clone();
                    let draft = self
                        .draft
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    let threshold = self.app.engine.settings.config.replies.thread_after_chars;
                    let thread = if let Some(d) = draft {
                        Some(d.thread)
                    } else {
                        stream_thread(
                            self.msg.thread(),
                            self.msg.id(),
                            threshold,
                            &frame.text,
                            &frame.status,
                        )
                    };
                    let Some(thread) = thread else { continue };
                    let rendered = compose(&frame.text, &frame.status);
                    if !rendered.is_empty()
                        && rendered != last
                        && let Ok(ids) = self.post(&rendered, false, true, Some(thread)).await
                        && !ids.is_empty()
                    {
                        last = rendered;
                        last_edit = Some(tokio::time::Instant::now());
                    }
                }
            }
        }
        self.typing(false).await;
    }
    async fn finish(&self, text: &str, notice: bool) -> Result<Vec<String>> {
        let ids = self.post(text, notice, false, None).await?;
        if self.app.config.read_receipts {
            let _ = self
                .room
                .send_single_receipt(
                    ReceiptType::Read,
                    ReceiptThread::Unthreaded,
                    EventId::parse(self.msg.id())?,
                )
                .await;
        }
        Ok(ids)
    }
    async fn react(&self, emoji: &str) {
        let lock = self.app.lock(&self.room);
        let _guard = lock.lock().await;
        if !self.can_send().await.unwrap_or(false) {
            return;
        }
        let reaction = json!({"m.relates_to":{
            "rel_type":"m.annotation","event_id":self.msg.id(),"key":emoji
        }});
        let _ = self.room.send_raw("m.reaction", reaction).await;
    }
    async fn dm(&self, user: &str, text: &str) -> Result<()> {
        let uid = UserId::parse(user)?;
        let room = self
            .app
            .client
            .get_dm_room(&uid)
            .context("no direct room")?;
        let lock = self.app.lock(&room);
        let _guard = lock.lock().await;
        for msg in render::parts(text, true, &V::Null, None)? {
            ensure!(
                crate::app::encrypted(&room).await? && self.app.allowed(&room, user, true).await?,
                "no private room"
            );
            room.send_raw("m.room.message", msg).await?;
        }
        Ok(())
    }
    async fn presence(&self, text: String) {
        self.app.presence(text).await;
    }
    fn state(&self) -> String {
        "connected".into()
    }
    fn group_names(&self) -> std::collections::HashMap<String, String> {
        self.app
            .config
            .rooms
            .keys()
            .filter_map(|id| {
                let rid = matrix_sdk::ruma::RoomId::parse(id.as_str()).ok()?;
                let name = self.app.client.get_room(&rid)?.name()?;
                Some((id.clone(), name))
            })
            .collect()
    }
}
