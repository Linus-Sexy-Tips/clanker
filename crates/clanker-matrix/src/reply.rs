// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{app::App, event::Message, render};
use anyhow::{Context, Result, ensure};
use clanker_core::{
    V,
    config::Tier,
    engine::{Platform, Turn},
    json,
    provider::Frame,
    replay::{Chain, session},
};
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
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::interval};

pub struct Reply {
    pub app: Arc<App>,
    pub room: Room,
    pub msg: Message,
    pub dm: bool,
    pub boundary: i64,
    draft: Mutex<Option<String>>,
}
pub fn edit_timer(ms: u64) -> tokio::time::Interval {
    let mut timer = interval(Duration::from_millis(ms));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer
}
pub fn auto_thread(dm: bool, notice: bool, threshold: usize, text: &str) -> bool {
    !dm && !notice
        && threshold > 0
        && clanker_core::render::answer_text(text).chars().count() > threshold
}
impl Reply {
    pub fn new(app: Arc<App>, room: Room, msg: Message, dm: bool, boundary: i64) -> Self {
        Self {
            app,
            room,
            msg,
            dm,
            boundary,
            draft: Mutex::new(None),
        }
    }
    fn thread(&self, text: &str, notice: bool) -> Option<&str> {
        let threshold = self.app.engine.settings.config.replies.thread_after_chars;
        self.msg
            .thread()
            .or_else(|| auto_thread(self.dm, notice, threshold, text).then(|| self.msg.id()))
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
    async fn post(&self, text: &str, notice: bool, partial: bool) -> Result<Vec<String>> {
        let id = self.room.room_id().as_str();
        let thread = self.thread(text, notice);
        let draft = self
            .draft
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let rel = render::relation(self.msg.id(), thread);
        let parts = render::parts(text, notice, &rel, draft.as_deref());
        if partial && parts.len() != 1 {
            return Ok(vec![]);
        }
        let mut ids = vec![];
        let lock = self.app.lock(&self.room);
        let _guard = lock.lock().await;
        for (i, msg) in parts.into_iter().enumerate() {
            ensure!(
                self.app
                    .allowed(&self.room, self.msg.sender(), self.dm)
                    .await?,
                "access changed"
            );
            let sent = self
                .room
                .send_raw("m.room.message", msg)
                .await?
                .response
                .event_id
                .to_string();
            let key = if i == 0 {
                draft.clone().unwrap_or(sent)
            } else {
                sent
            };
            if notice {
                self.app.engine.notice(key.clone())
            }
            if i == 0 && thread == Some(self.msg.id()) && !notice {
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
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(key.clone());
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
        Ok(self
            .app
            .allowed(&self.room, &turn.user, self.dm)
            .await?
            .then(Vec::new))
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
        let mut edits = edit_timer(self.app.config.edit_interval_ms);
        edits.tick().await;
        let mut last = String::new();
        loop {
            tokio::select! {
                result = rx.changed() => if result.is_err() { break },
                _ = typing.tick() => self.typing(true).await,
                _ = edits.tick(), if self.app.config.stream => {
                    let frame = rx.borrow().text.clone();
                    // A replacement cannot change the original thread.
                    let ready = self.dm || self.thread(&frame,false).is_some()
                        || self.app.engine.settings.config.replies.thread_after_chars == 0;
                    if ready && !frame.is_empty() && frame != last {
                        let _ = self.post(&frame, false, true).await;
                        last = frame;
                    }
                }
            }
        }
        self.typing(false).await;
    }
    async fn finish(&self, text: &str, notice: bool) -> Result<Vec<String>> {
        let ids = self.post(text, notice, false).await?;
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
        ensure!(
            room.encryption_state().is_encrypted() && self.app.direct(&room, user).await?,
            "no private room"
        );
        for msg in render::parts(text, true, &V::Null, None) {
            room.send_raw("m.room.message", msg).await?;
        }
        Ok(())
    }
    fn presence(&self, text: String) {
        let app = self.app.clone();
        tokio::spawn(async move {
            app.presence(text).await;
        });
    }
    fn state(&self) -> String {
        "Matrix connected".into()
    }
}
