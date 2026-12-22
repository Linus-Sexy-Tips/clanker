// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{
    config::{self, Matrix},
    event::{Message, Trust},
    reply::Reply,
    state::State,
};
use anyhow::{Result, ensure};
use clanker_core::{
    commands::Command,
    engine::{Engine, Platform, Turn},
    now,
    store::Policy,
};
use matrix_sdk::{
    Client, Room, RoomMemberships, RoomState,
    config::{SyncSettings, SyncToken},
    deserialized_responses::{TimelineEventKind, UnableToDecryptReason},
    ruma::{
        EventId, UserId,
        api::client::membership::leave_room,
        events::room::{member::MembershipState, power_levels::UserPowerLevel},
        presence::PresenceState,
    },
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc},
    task::JoinSet,
    time::{Instant, sleep},
};

pub struct App {
    pub engine: Engine,
    pub config: Matrix,
    pub client: Client,
    pub db: Mutex<State>,
    pub sends: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}
pub fn pair(active: &[&str], bot: &str, user: &str) -> bool {
    user != bot && active.len() == 2 && active.contains(&bot) && active.contains(&user)
}
pub fn power(level: UserPowerLevel, min: i64) -> bool {
    match level {
        UserPowerLevel::Infinite => true,
        UserPowerLevel::Int(n) => i64::from(n) >= min,
        _ => false,
    }
}
pub async fn fetch(room: &Room, id: &str) -> Result<Message> {
    let event = room.event(&EventId::parse(id)?, None).await?;
    let m = Message::read(&event)?;
    ensure!(
        m.id() == id
            && m.raw["room_id"]
                .as_str()
                .is_none_or(|r| r == room.room_id().as_str()),
        "wrong event"
    );
    Ok(m)
}
impl App {
    pub fn policy(&self) -> Result<Policy> {
        self.engine
            .store
            .lock()
            .unwrap()
            .policy(&self.engine.settings.config)
    }
    pub async fn direct(&self, room: &Room, user: &str) -> Result<bool> {
        let peer = self.db.lock().unwrap().peer(room.room_id().as_str())?;
        if let Some(p) = peer {
            if p != user {
                return Ok(false);
            }
        } else if !room.is_direct().await? {
            return Ok(false);
        }
        let members = room.members(RoomMemberships::ACTIVE).await?;
        let ids = members
            .iter()
            .map(|m| m.user_id().as_str())
            .collect::<Vec<_>>();
        Ok(pair(&ids, &self.config.user_id, user))
    }
    pub async fn allowed(&self, room: &Room, user: &str, dm: bool) -> Result<bool> {
        let c = &self.engine.settings.config;
        let id = room.room_id().as_str();
        let p = self.policy()?;
        if room.state() != RoomState::Joined || p.blocked.contains(user) {
            return Ok(false);
        }
        let uid = UserId::parse(user)?;
        if !room
            .get_member(&uid)
            .await?
            .is_some_and(|m| *m.membership() == MembershipState::Join)
        {
            return Ok(false);
        }
        if dm {
            return Ok((c.dms.enabled || user == c.owner_id)
                && p.allowed(c, user, None, &[])
                && self.direct(room, user).await?);
        }
        let Some(r) = self.config.rooms.get(id) else {
            return Ok(false);
        };
        if !p.allowed(c, user, Some(id), &[]) {
            return Ok(false);
        }
        if let Some(min) = r.min_power_level {
            // Ruma applies the room version's rules to the create event sender
            // and additional_creators before looking up finite power levels.
            return Ok(power(room.power_levels().await?.for_user(&uid), min));
        }
        Ok(true)
    }
    pub async fn presence(&self, status: String) {
        let p = match self.engine.settings.config.presence.status.as_str() {
            "invisible" => PresenceState::Offline,
            "idle" | "dnd" => PresenceState::Unavailable,
            _ => PresenceState::Online,
        };
        let _ = self.client.set_presence(p, Some(status), true).await;
    }
    async fn leave(&self, room: &Room) -> Result<()> {
        // Leave just this ID, without following predecessor links.
        self.client
            .send(leave_room::v3::Request::new(room.room_id().to_owned()))
            .await?;
        self.db.lock().unwrap().left(room.room_id().as_str())
    }
    async fn invite(&self, room: Room) -> Result<()> {
        let id = room.room_id().as_str();
        let by = room.invite_details().await?.inviter_id;
        let direct = room.is_direct().await?;
        if !self.config.invite(
            &self.engine.settings.config,
            &self.policy()?,
            id,
            by.as_str(),
            direct,
        ) {
            return self.leave(&room).await;
        }
        let ts = now();
        self.db
            .lock()
            .unwrap()
            .joined(id, ts, direct.then_some(by.as_str()))?;
        if let Err(e) = room.join().await {
            if room.state() != RoomState::Joined {
                self.db.lock().unwrap().left(id)?;
            }
            return Err(e.into());
        }
        Ok(())
    }
    async fn retain_room(&self, room: &Room) -> Result<bool> {
        let id = room.room_id().as_str();
        if self.config.rooms.contains_key(id) {
            return Ok(true);
        }
        let peer = self.db.lock().unwrap().peer(id)?;
        if peer.is_some() || room.is_direct().await? {
            let members = room.members(RoomMemberships::ACTIVE).await?;
            if members.len() == 2
                && let Some(other) = members.iter().find(|m| m.user_id() != room.own_user_id())
                && peer
                    .as_deref()
                    .is_none_or(|p| p == other.user_id().as_str())
                && self.direct(room, other.user_id().as_str()).await?
            {
                return Ok(true);
            }
        }
        if self.config.access.leave_unlisted {
            self.leave(room).await?;
        }
        Ok(false)
    }
    async fn prepare(
        self: &Arc<Self>,
        room: &Room,
        mut msg: Message,
        boundary: i64,
    ) -> Result<Option<Job>> {
        let id = room.room_id().as_str();
        let m = &self.config;
        if msg.sender() == m.user_id || msg.time() < boundary {
            return Ok(None);
        }
        if msg.raw["type"] == "m.room.encrypted" {
            // Room keys can arrive a few syncs after the ciphertext. A
            // redelivery and a retry use the same durable claim.
            for delay in [0, 1, 3, 6] {
                if delay != 0 {
                    sleep(Duration::from_secs(delay)).await;
                }
                msg = fetch(room, msg.id()).await?;
                if msg.raw["type"] != "m.room.encrypted" {
                    break;
                }
            }
            if let Some(key) = msg.invalidates() {
                self.engine.replay.lock().unwrap().invalidate(key);
                return Ok(None);
            }
        }
        if !msg.regular() {
            return Ok(None);
        }
        let user = msg.sender().to_owned();
        let dm = self.direct(room, &user).await? && self.allowed(room, &user, true).await?;
        if !dm && !self.allowed(room, &user, false).await? {
            return Ok(None);
        }
        let known = if let Some(root) = msg.thread() {
            self.db.lock().unwrap().known(id, root)?
        } else {
            false
        };
        let mut body = msg.addressed(&m.user_id, &m.command_prefix, dm, false, known);
        if body.is_none()
            && let Some(parent) = msg.parent()
            && let Ok(prev) = fetch(room, parent).await
            && prev.sender() == m.user_id
            && prev.regular()
        {
            body = msg.addressed(&m.user_id, &m.command_prefix, dm, true, known);
        }
        let Some(text) = body else { return Ok(None) };
        let operator = user == m.owner || self.policy()?.admins.contains(&user);
        let command = if msg.content()["msgtype"] == "m.text" {
            config::command(&text, operator)
        } else {
            None
        };
        let privileged = command
            .as_ref()
            .is_some_and(|cmd| !matches!(cmd,Command::Basic(k) if k=="usage"||k=="help"));
        let trusted = msg.trust.allows(privileged, m.e2ee.strict_verification)
            && !(msg.trust == Trust::Plain && room.encryption_state().is_encrypted());
        if !self
            .db
            .lock()
            .unwrap()
            .claim(msg.id(), msg.time(), boundary, false)?
        {
            return Ok(None);
        }
        let reply = Reply::new(self.clone(), room.clone(), msg, dm, boundary);
        if !trusted {
            reply
                .finish(
                    "Use a verified, cross-signed device in an encrypted room for this request.",
                    true,
                )
                .await?;
            return Ok(None);
        }
        if command.is_some() {
            self.engine.notice(reply.msg.id().into())
        }
        let batch = known && command.is_none();
        Ok(Some(Job {
            reply,
            turn: Turn {
                user,
                guild: (!dm).then(|| id.into()),
                channel: id.into(),
                roles: vec![],
                command,
                batch,
            },
        }))
    }
    async fn worker(self: Arc<Self>, room: Room, mut rx: mpsc::Receiver<(Message, i64)>) {
        let mut queued = None;
        loop {
            let job = if let Some(job) = queued.take() {
                job
            } else {
                let Some((msg, boundary)) = rx.recv().await else {
                    break;
                };
                match self.prepare(&room, msg, boundary).await {
                    Ok(Some(job)) => job,
                    Ok(None) => continue,
                    Err(_) => {
                        tracing::warn!("message rejected");
                        continue;
                    }
                }
            };
            let mut job = job;
            if job.turn.batch {
                let until = Instant::now() + Duration::from_secs(15);
                while Instant::now() < until {
                    let next = tokio::time::timeout_at(
                        until.min(Instant::now() + Duration::from_secs(3)),
                        rx.recv(),
                    )
                    .await;
                    let Ok(Some((msg, boundary))) = next else {
                        break;
                    };
                    if let Ok(Some(next)) = self.prepare(&room, msg, boundary).await {
                        if next.turn.batch
                            && next.turn.user == job.turn.user
                            && next.reply.msg.thread() == job.reply.msg.thread()
                        {
                            job = next
                        } else {
                            queued = Some(next);
                            break;
                        }
                    }
                }
            }
            if self
                .allowed(&room, &job.turn.user, job.reply.dm)
                .await
                .unwrap_or(false)
                && self.engine.run(&job.reply, job.turn).await.is_err()
            {
                tracing::warn!("Matrix turn failed")
            }
        }
    }
    fn heartbeat(&self) {
        if std::fs::write(&self.engine.settings.heartbeat, []).is_err() {
            tracing::warn!("heartbeat unavailable")
        }
        self.engine.sweep();
        let url = &self.engine.settings.config.health.ping_url;
        if !url.is_empty() && self.engine.due("ping".into(), 300) {
            let req = self
                .client
                .http_client()
                .raw()
                .get(url)
                .timeout(Duration::from_secs(10));
            tokio::spawn(async move {
                let _ = req.send().await;
            });
        }
    }
    pub async fn run(self: Arc<Self>, tasks: &mut JoinSet<()>) -> Result<()> {
        let mut token = self.db.lock().unwrap().token()?;
        let mut workers = HashMap::new();
        let mut first = true;
        loop {
            while tasks.try_join_next().is_some() {}
            let since = now();
            let opts = SyncSettings::default()
                .token(
                    token
                        .clone()
                        .map_or(SyncToken::NoToken, SyncToken::Specific),
                )
                .timeout(Duration::from_secs(30));
            let res = match self.client.sync_once(opts).await {
                Ok(r) => r,
                Err(_) => {
                    tracing::warn!("sync failed");
                    sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            self.heartbeat();
            for id in res.rooms.left.keys() {
                self.db.lock().unwrap().left(id.as_str())?;
                workers.remove(id);
                self.sends.lock().unwrap().remove(id.as_str());
            }
            for room in self.client.invited_rooms() {
                if self.engine.due(format!("invite:{}", room.room_id()), 60) {
                    let app = self.clone();
                    tasks.spawn(async move {
                        if app.invite(room).await.is_err() {
                            tracing::warn!("invite processing failed")
                        }
                    });
                }
            }
            for room in self.client.joined_rooms() {
                let id = room.room_id();
                let update = res.rooms.joined.get(id);
                if !first && update.is_none() {
                    continue;
                }
                let boundary = self.db.lock().unwrap().joined(id.as_str(), since, None)?;
                if !self.retain_room(&room).await.unwrap_or(false) {
                    continue;
                }
                let Some(update) = update else { continue };
                for event in &update.timeline.events {
                    let Ok(msg) = Message::read(event) else {
                        continue;
                    };
                    if let Some(key) = msg.invalidates() {
                        self.engine.replay.lock().unwrap().invalidate(key);
                        continue;
                    }
                    if token.is_none() {
                        // Suppress even a repeated first-sync event with a future timestamp.
                        self.db
                            .lock()
                            .unwrap()
                            .claim(msg.id(), msg.time(), boundary, true)?;
                        continue;
                    }
                    if msg.time() < boundary || msg.sender() == self.config.user_id {
                        continue;
                    }
                    if let TimelineEventKind::UnableToDecrypt { utd_info, .. } = &event.kind {
                        if matches!(
                            utd_info.reason,
                            UnableToDecryptReason::SenderIdentityNotTrusted(_)
                        ) {
                            if self.engine.due(format!("trust:{id}"), 60) {
                                let lock = self.lock(&room);
                                let _guard = lock.lock().await;
                                let _ = room
                                    .send_raw(
                                        "m.room.message",
                                        crate::render::content(
                                            "This room requires a cross-signed device.",
                                            true,
                                            &clanker_core::V::Null,
                                            None,
                                        ),
                                    )
                                    .await;
                            }
                            continue;
                        }
                    } else if !msg.regular() {
                        continue;
                    }
                    let tx = workers.entry(id.to_owned()).or_insert_with(|| {
                        let (tx, rx) = mpsc::channel(64);
                        tasks.spawn(self.clone().worker(room.clone(), rx));
                        tx
                    });
                    if tx.try_send((msg, boundary)).is_err() {
                        tracing::warn!("room queue full")
                    }
                }
            }
            first = false;
            self.db.lock().unwrap().advance(&res.next_batch)?;
            token = Some(res.next_batch);
        }
    }
}
struct Job {
    reply: Reply,
    turn: Turn,
}
