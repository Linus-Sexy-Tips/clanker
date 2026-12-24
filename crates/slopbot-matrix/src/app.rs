// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{
    config::{self, Matrix},
    event::{Message, Trust},
    reply::Reply,
    state::State,
};
use anyhow::{Result, ensure};
use matrix_sdk::{
    Client, Room, RoomMemberships, RoomState,
    config::{SyncSettings, SyncToken},
    deserialized_responses::{TimelineEventKind, UnableToDecryptReason},
    room::MessagesOptions,
    ruma::{
        EventId, UserId,
        api::client::{filter::FilterDefinition, membership::leave_room},
        events::room::{member::MembershipState, power_levels::UserPowerLevel},
        presence::PresenceState,
    },
};
use slopbot_core::{
    commands::Command,
    engine::{Engine, Turn},
    now,
    store::Policy,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore, mpsc},
    task::JoinSet,
    time::{Instant, sleep},
};

type Workers = HashMap<matrix_sdk::ruma::OwnedRoomId, (mpsc::Sender<Job>, Instant)>;
pub struct App {
    pub engine: Engine,
    pub config: Matrix,
    pub client: Client,
    pub db: Mutex<State>,
    pub sends: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}
pub async fn encrypted(room: &Room) -> Result<bool> {
    let state = room.latest_encryption_state().await?;
    ensure!(!state.is_unknown(), "unknown encryption state");
    Ok(state.is_encrypted())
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
    let event = tokio::time::timeout(
        Duration::from_secs(5),
        room.event(&EventId::parse(id)?, None),
    )
    .await??;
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
    fn known_thread(&self, id: &str, msg: &Message) -> Result<bool> {
        let Some(root) = msg.thread() else {
            return Ok(false);
        };
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .known(id, root)
    }
    pub fn policy(&self) -> Result<Policy> {
        self.engine
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .policy(&self.engine.settings.config)
    }
    pub async fn direct(&self, room: &Room, user: &str) -> Result<bool> {
        let peer = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .peer(room.room_id().as_str())?;
        if let Some(ref p) = peer {
            if p != user {
                return Ok(false);
            }
        } else {
            let targets = room.direct_targets();
            if targets.len() != 1
                || !targets
                    .iter()
                    .any(|id| id.as_user_id().is_some_and(|u| u.as_str() == user))
            {
                return Ok(false);
            }
        }
        let members = room.members(RoomMemberships::ACTIVE).await?;
        let ids = members
            .iter()
            .map(|m| m.user_id().as_str())
            .collect::<Vec<_>>();
        if !pair(&ids, &self.config.user_id, user)
            || members
                .iter()
                .any(|m| *m.membership() != MembershipState::Join)
        {
            return Ok(false);
        }
        Ok(peer.is_some()
            || self
                .db
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bind_peer(room.room_id().as_str(), user)?)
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
        let configured = self.config.rooms.get(id);
        if dm {
            if !(c.dms.enabled || user == c.owner_id)
                || !p.allowed(c, user, None, &[])
                || !self.direct(room, user).await?
            {
                return Ok(false);
            }
        } else if configured.is_none() || !p.allowed(c, user, Some(id), &[]) {
            return Ok(false);
        }
        if let Some(min) = configured.and_then(|r| r.min_power_level) {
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
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .left(room.room_id().as_str())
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .joined(id, ts, direct.then_some(by.as_str()))?;
        if let Err(e) = room.join().await {
            if room.state() != RoomState::Joined {
                self.db
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .left(id)?;
            }
            return Err(e.into());
        }
        Ok(())
    }
    pub(crate) async fn retain_room(&self, room: &Room) -> Result<bool> {
        let id = room.room_id().as_str();
        if self.config.rooms.contains_key(id) {
            return Ok(true);
        }
        let peer = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .peer(id)?;
        if peer.is_some() || room.is_direct().await? {
            // Keep the room joined while DM access is suspended.
            return Ok(true);
        }
        if self.config.access.leave_unlisted {
            self.leave(room).await?;
        }
        Ok(false)
    }
    async fn access(&self, room: &Room, user: &str) -> Result<Option<bool>> {
        let c = &self.engine.settings.config;
        let p = self.policy()?;
        if p.blocked.contains(user) {
            return Ok(None);
        }
        if p.allowed(c, user, None, &[]) && self.allowed(room, user, true).await? {
            return Ok(Some(true));
        }
        if self.allowed(room, user, false).await? {
            return Ok(Some(false));
        }
        Ok(None)
    }
    pub(crate) async fn recover(
        self: &Arc<Self>,
        room: &Room,
        mut msg: Message,
        boundary: i64,
    ) -> Result<Option<Job>> {
        let generation = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation(room.room_id().as_str())?;
        let sender = msg.sender().to_owned();
        // Edits can arrive while we wait for the decryption key.
        let read_at = msg.read_at;
        for delay in [0, 1, 3, 6] {
            sleep(Duration::from_secs(delay)).await;
            msg = fetch(room, msg.id()).await?;
            ensure!(msg.sender() == sender, "sender changed");
            if msg.raw["type"] != "m.room.encrypted" {
                break;
            }
        }
        if let Some(key) = msg.invalidation(&self.config.user_id) {
            self.engine
                .replay
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .invalidate(key);
            return Ok(None);
        }
        msg.read_at = read_at;
        let result = self.prepare(room, msg, boundary).await?;
        Ok(result.filter(|job| job.reply.generation == generation))
    }
    pub(crate) async fn prepare(
        self: &Arc<Self>,
        room: &Room,
        msg: Message,
        boundary: i64,
    ) -> Result<Option<Job>> {
        let id = room.room_id().as_str();
        let generation = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation(id)?;
        let m = &self.config;
        if msg.sender() == m.user_id
            || msg.time() < boundary
            || msg.time() > now() + 300_000
            || !msg.regular()
        {
            return Ok(None);
        }
        let user = msg.sender().to_owned();
        let mut known = self.known_thread(id, &msg)?;
        let direct = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .peer(id)?
            .is_some()
            || room.is_direct().await?;
        if !direct
            && !known
            && msg.parent().is_none()
            && msg.thread().is_none()
            && msg
                .addressed(&m.user_id, &m.command_prefix, false, false, false, None)
                .is_none()
        {
            return Ok(None);
        }
        let Some(dm) = self.access(room, &user).await? else {
            return Ok(None);
        };
        let display = if msg.content()["m.mentions"].is_object() {
            room.get_member(room.own_user_id())
                .await?
                .and_then(|m| m.display_name().map(str::to_owned))
        } else {
            None
        };
        let mut body = msg.addressed(
            &m.user_id,
            &m.command_prefix,
            dm,
            false,
            known,
            display.as_deref(),
        );
        let mut remember_root = None;
        if body.is_none() {
            let root = (!known).then(|| msg.thread()).flatten();
            let parent = msg.parent().filter(|p| Some(*p) != root);
            let (root_ev, parent_ev) = tokio::join!(
                async {
                    match root {
                        Some(id) => fetch(room, id).await.ok(),
                        None => None,
                    }
                },
                async {
                    match parent {
                        Some(id) => fetch(room, id).await.ok(),
                        None => None,
                    }
                },
            );
            if let Some(ev) = root_ev.as_ref()
                && ev.sender() == m.user_id
                && ev.regular()
                && ev.time() >= boundary
            {
                known = true;
                remember_root = root.map(str::to_owned);
                body = msg.addressed(
                    &m.user_id,
                    &m.command_prefix,
                    dm,
                    false,
                    true,
                    display.as_deref(),
                );
            } else if msg.parent().is_some()
                && parent_ev
                    .as_ref()
                    .or(root_ev.as_ref().filter(|ev| Some(ev.id()) == msg.parent()))
                    .is_some_and(|prev| prev.sender() == m.user_id && prev.regular())
            {
                body = msg.addressed(
                    &m.user_id,
                    &m.command_prefix,
                    dm,
                    true,
                    known,
                    display.as_deref(),
                );
            }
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
        let trusted = msg.trust.permits(
            privileged,
            m.e2ee.strict_verification,
            encrypted(room).await?,
        );
        if !self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .claim(msg.id(), msg.time(), boundary, false)?
        {
            return Ok(None);
        }
        let mut reply = Reply::new(self.clone(), room.clone(), msg, dm, boundary);
        if generation != reply.generation {
            return Ok(None);
        }
        if let Some(root) = remember_root
            && trusted
        {
            self.db
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remember(id, &root)?;
        }
        reply.privileged = privileged && trusted;
        if command.is_some() {
            self.engine.notice(reply.msg.id().into())
        }
        let batch = known && command.is_none();
        Ok(Some(Job {
            trusted,
            _permit: None,
            _worker: None,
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
    async fn execute(&self, job: Job) -> Result<()> {
        if !job.reply.current()?
            || !self
                .allowed(&job.reply.room, &job.turn.user, job.reply.dm)
                .await?
        {
            return Ok(());
        }
        if !job.trusted {
            if self.engine.due(format!("trust:{}", job.turn.channel), 60) {
                job.reply.refuse_unverified().await?;
            }
            return Ok(());
        }
        self.engine.run(&job.reply, job.turn).await
    }
    async fn worker(self: Arc<Self>, mut rx: mpsc::Receiver<Job>) {
        let mut queued = None;
        loop {
            let job = if let Some(job) = queued.take() {
                job
            } else if let Some(job) = rx.recv().await {
                job
            } else {
                break;
            };
            let mut job = job;
            if job.turn.batch {
                let first = Instant::now();
                loop {
                    let until = slopbot_core::batch_deadline(first, Instant::now());
                    if Instant::now() >= until {
                        break;
                    }
                    let Ok(Some(next)) = tokio::time::timeout_at(until, rx.recv()).await else {
                        break;
                    };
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
            if self.execute(job).await.is_err() {
                tracing::warn!(kind = "platform", "Matrix turn failed");
            }
        }
    }
    async fn gap(
        room: &Room,
        prev: Option<&str>,
        since: &str,
    ) -> Vec<matrix_sdk::deserialized_responses::TimelineEvent> {
        let Some(mut from) = prev.map(str::to_owned) else {
            tracing::warn!(kind = "sync_gap", "missing backfill pagination token");
            return vec![];
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut history = vec![];
        for page_number in 1..=10 {
            if from == since {
                break;
            }
            let mut options = MessagesOptions::backward().from(from.as_str());
            options.limit = 100u32.into();
            options.to = Some(since.into());
            let Ok(Ok(page)) = tokio::time::timeout_at(deadline, room.messages(options)).await
            else {
                tracing::warn!(
                    kind = "sync_gap",
                    page = page_number,
                    "backfill failed, continuing with available events"
                );
                break;
            };
            history.extend(page.chunk);
            let Some(end) = page.end else {
                break;
            };
            if end == from || (page_number == 10 && end != since) {
                tracing::warn!(
                    kind = "sync_gap",
                    pages = page_number,
                    "history backfill ended before the last checkpoint"
                );
                break;
            }
            from = end;
        }
        history.reverse();
        history
    }
    pub(crate) fn queue(
        self: &Arc<Self>,
        workers: &mut Workers,
        id: &matrix_sdk::ruma::RoomId,
        tasks: &mut JoinSet<()>,
    ) -> Option<mpsc::Sender<Job>> {
        if workers.get(id).is_some_and(|(tx, _)| tx.is_closed()) {
            workers.remove(id);
        }
        if workers.len() >= 256 && !workers.contains_key(id) {
            return None;
        }
        let (tx, last) = workers.entry(id.to_owned()).or_insert_with(|| {
            let (tx, rx) = mpsc::channel(64);
            tasks.spawn(self.clone().worker(rx));
            (tx, Instant::now())
        });
        *last = Instant::now();
        Some(tx.clone())
    }
    pub async fn run(self: Arc<Self>, tasks: &mut JoinSet<()>) -> Result<()> {
        let mut token = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .token()?;
        let mut workers = Workers::new();
        let queue_slots = Arc::new(Semaphore::new(256));
        let immediate = Arc::new(Semaphore::new(32));
        let invites = Arc::new(Semaphore::new(16));
        let mut first = true;
        let waits = Arc::new(Semaphore::new(16));
        let mut filter = FilterDefinition::default();
        filter.room.timeline.limit = Some(100u32.into());
        loop {
            while let Some(done) = tasks.try_join_next() {
                if done.is_err() {
                    tracing::error!("Matrix worker failed");
                }
            }
            workers.retain(|_, (tx, last)| {
                !tx.is_closed()
                    && (last.elapsed().as_secs() < 300
                        || tx.capacity() != tx.max_capacity()
                        || tx.strong_count() > 1)
            });
            self.sends
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|_, lock| Arc::strong_count(lock) > 1);
            let since = now();
            let opts = SyncSettings::default()
                .filter(filter.clone().into())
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
            self.engine
                .heartbeat(self.client.http_client().raw(), tasks);
            if self.engine.due("claims".into(), 3600) {
                self.db
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .prune()?;
            }
            for id in res.rooms.left.keys() {
                self.db
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .left(id.as_str())?;
                workers.remove(id);
                self.sends
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(id.as_str());
            }
            for room in self.client.invited_rooms() {
                if let Ok(permit) = invites.clone().try_acquire_owned()
                    && self.engine.due(format!("invite:{}", room.room_id()), 60)
                {
                    let app = self.clone();
                    tasks.spawn(async move {
                        let _permit = permit;
                        if app.invite(room).await.is_err() {
                            tracing::warn!("invite processing failed")
                        }
                    });
                }
            }
            let mut new_rooms = Vec::new();
            let joined_rooms = self.client.joined_rooms();
            for room in &joined_rooms {
                let id = room.room_id();
                let update = res.rooms.joined.get(id);
                if !first && update.is_none() {
                    continue;
                }
                let (boundary, pending) = {
                    let db = self
                        .db
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (
                        db.joined(id.as_str(), since, None)?,
                        db.pending_join(id.as_str())?,
                    )
                };
                if pending && update.is_some() {
                    new_rooms.push(id.as_str());
                }
                if !self.retain_room(room).await.unwrap_or(false) {
                    continue;
                }
                let Some(update) = update else { continue };
                let gap = if !pending
                    && update.timeline.limited
                    && let Some(since) = token.as_deref()
                {
                    Self::gap(room, update.timeline.prev_batch.as_deref(), since).await
                } else {
                    vec![]
                };
                let earliest = State::earliest_request(boundary);
                for event in gap.iter().chain(&update.timeline.events) {
                    let Ok(msg) = Message::read(event) else {
                        continue;
                    };
                    if msg.time() > now() + 300_000 || msg.trust == Trust::Rejected {
                        continue;
                    }
                    if let Some(key) = msg.invalidation(&self.config.user_id) {
                        self.engine
                            .replay
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .invalidate(key);
                        continue;
                    }
                    if token.is_none() {
                        // Suppress even a repeated first-sync event with a future timestamp.
                        self.db
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .claim(msg.id(), msg.time(), boundary, true)?;
                        continue;
                    }
                    if msg.time() < earliest || msg.sender() == self.config.user_id {
                        continue;
                    }
                    let encrypted = msg.raw["type"] == "m.room.encrypted";
                    let strict = matches!(&event.kind,TimelineEventKind::UnableToDecrypt{utd_info,..} if matches!(utd_info.reason,UnableToDecryptReason::SenderIdentityNotTrusted(_)));
                    // A reply or thread message without an explicit mention may need
                    // a remote parent or thread-root lookup. Keep those lookups off
                    // the sync loop too.
                    let parent_lookup = msg.regular()
                        && (msg.parent().is_some() || msg.thread().is_some())
                        && msg
                            .addressed(
                                &self.config.user_id,
                                &self.config.command_prefix,
                                false,
                                false,
                                false,
                                None,
                            )
                            .is_none()
                        && !self.known_thread(id.as_str(), &msg)?
                        && (self.config.rooms.contains_key(id.as_str())
                            || !room.is_direct().await?);
                    if encrypted || strict || parent_lookup {
                        let generation = self
                            .db
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .generation(id.as_str())?;
                        let Ok(Some(dm)) = self.access(room, msg.sender()).await else {
                            continue;
                        };
                        let Ok(permit) = waits.clone().try_acquire_owned() else {
                            tracing::warn!(kind = "event_lookup", "event lookup capacity reached");
                            continue;
                        };
                        let app = self.clone();
                        let room = room.clone();
                        if strict {
                            if self.engine.due(format!("trust:{id}"), 60) {
                                tasks.spawn(async move {
                                    let _permit = permit;
                                    let reply = Reply::new(app, room, msg, dm, boundary);
                                    if generation != reply.generation {
                                        return;
                                    }
                                    let _ = reply.refuse_unverified().await;
                                });
                            }
                            continue;
                        }
                        let Some(tx) = self.queue(&mut workers, id, tasks) else {
                            continue;
                        };
                        let slots = queue_slots.clone();
                        tasks.spawn(async move {
                            let _permit = permit;
                            let result = if encrypted {
                                app.recover(&room, msg, boundary).await
                            } else {
                                app.prepare(&room, msg, boundary).await
                            };
                            match result {
                                Ok(Some(job)) if job.reply.generation != generation => {}
                                Ok(Some(job)) if job.immediate() => {
                                    let _ = app.execute(job).await;
                                }
                                Ok(Some(job)) => enqueue(&tx, job, &slots),
                                Ok(None) => {}
                                Err(_) => {
                                    tracing::warn!(kind = "event_lookup", "event lookup failed")
                                }
                            }
                        });
                        continue;
                    }
                    match self.prepare(room, msg, boundary).await {
                        Ok(Some(job)) if job.immediate() => {
                            let Ok(permit) = immediate.clone().try_acquire_owned() else {
                                continue;
                            };
                            let app = self.clone();
                            tasks.spawn(async move {
                                let _permit = permit;
                                if app.execute(job).await.is_err() {
                                    tracing::warn!(kind = "command", "Matrix command failed");
                                }
                            });
                        }
                        Ok(Some(job)) => {
                            if let Some(tx) = self.queue(&mut workers, id, tasks) {
                                enqueue(&tx, job, &queue_slots)
                            }
                        }
                        Ok(None) => {}
                        Err(_) => tracing::warn!(kind = "prepare", "Matrix event rejected"),
                    }
                }
            }
            first = false;
            self.db
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .advance(&res.next_batch, &new_rooms)?;
            token = Some(res.next_batch);
        }
    }
}
fn enqueue(tx: &mpsc::Sender<Job>, mut job: Job, slots: &Arc<Semaphore>) {
    let Ok(permit) = slots.clone().try_acquire_owned() else {
        tracing::warn!("Matrix job limit reached");
        return;
    };
    job._permit = Some(permit);
    // Keep the worker live while this job is executing, even if its queue
    // is empty and the turn runs longer than the idle timeout.
    job._worker = Some(tx.clone());
    if tx.try_send(job).is_err() {
        tracing::warn!(kind = "overload", "Matrix room queue full");
    }
}
pub(crate) struct Job {
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
    _worker: Option<mpsc::Sender<Job>>,
    trusted: bool,
    pub(crate) reply: Reply,
    turn: Turn,
}

impl Job {
    pub(crate) fn immediate(&self) -> bool {
        !self.trusted || self.turn.command.is_some()
    }
}
