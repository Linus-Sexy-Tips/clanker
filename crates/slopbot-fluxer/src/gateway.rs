// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{App, rest::Error};
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use slopbot_core::{V, json, string};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use tokio::{
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

fn socket_config() -> WebSocketConfig {
    const LIMIT: usize = 8 * 1024 * 1024;
    WebSocketConfig::default()
        .max_message_size(Some(LIMIT))
        .max_frame_size(Some(LIMIT))
}
#[test]
fn large_community_fits_one_bounded_frame() {
    let cfg = socket_config();
    assert_eq!(cfg.max_message_size, Some(8 * 1024 * 1024));
    assert_eq!(cfg.max_frame_size, cfg.max_message_size);
}

#[derive(Default)]
struct Session {
    session: String,
    seq: Option<u64>,
    ready: bool,
}
impl Session {
    fn hello(&self, token: &str, presence: &V) -> V {
        if !self.session.is_empty() && self.seq.is_some() {
            json!({"op":6,"d":{"token":token,"session_id":self.session,"seq":self.seq}})
        } else {
            json!({"op":2,"d":{"token":token,"properties":{"os":"linux","browser":"slopbot","device":"slopbot","e2ee_capable":false},"presence":presence,"ignored_events":IGNORED}})
        }
    }
    fn close(&mut self, code: u16) -> Option<u8> {
        tracing::warn!(close_code = code, kind = "gateway_close", "gateway closed");
        match code {
            4004 => Some(78),
            4007 => {
                self.session.clear();
                self.seq = None;
                None
            }
            1002 | 1003 | 4001..=4005 | 4010 | 4011 => Some(70),
            4000 | 4008 | 4009 | 4012 | 4013 | 0..=3999 => None,
            _ => Some(70),
        }
    }
}
pub fn presence(status: &str, text: &str) -> V {
    let text = text.trim();
    json!({"status":status,"afk":false,"custom_status":if text.is_empty(){V::Null}else{json!({"text":text})}})
}
pub async fn run(app: Arc<App>, mut rx: watch::Receiver<V>, tasks: &mut JoinSet<()>) -> u8 {
    let mut s = Session::default();
    let mut deadline = Instant::now() + Duration::from_secs(90);
    if let Err(e) = app.rest.get("/users/@me").await
        && e.downcast_ref::<Error>().is_some_and(|e| e.0 == 401)
    {
        return 78;
    }
    let mut delay = 1;
    loop {
        s.ready = false;
        let result = connection(&app, &mut rx, &mut s, &mut deadline, tasks).await;
        app.connected.store(false, Relaxed);
        if let Ok(Some(exit)) = result {
            return exit;
        }
        if s.ready {
            deadline = Instant::now() + Duration::from_secs(90);
            delay = 1
        }
        if Instant::now() >= deadline {
            return 70;
        }
        tracing::warn!("gateway disconnected");
        sleep_until((Instant::now() + Duration::from_secs(delay)).min(deadline)).await;
        delay = (delay * 2).min(45);
    }
}
async fn connection(
    app: &Arc<App>,
    rx: &mut watch::Receiver<V>,
    s: &mut Session,
    deadline: &mut Instant,
    tasks: &mut JoinSet<()>,
) -> Result<Option<u8>> {
    let cfg = &app.engine.settings.config;
    let connect = async {
        let base = if let Some(u) = &cfg.gateway_url {
            u.clone()
        } else {
            app.rest.get("/gateway/bot").await?["url"]
                .as_str()
                .context("gateway URL")?
                .to_owned()
        };
        ensure!(
            base.starts_with("wss://") || cfg.gateway_url.is_some(),
            "invalid gateway"
        );
        let mut url = url::Url::parse(&base)?;
        ensure!(
            url.username().is_empty() && url.password().is_none() && !base.contains('@'),
            "gateway userinfo"
        );
        url.set_query(Some("v=1&encoding=json"));
        Ok::<_, anyhow::Error>(
            connect_async_with_config(url.as_str(), Some(socket_config()), false)
                .await?
                .0,
        )
    };
    let mut ws = tokio::time::timeout_at(*deadline, connect).await??;
    let mut interval = Duration::from_secs(45);
    let mut next = *deadline;
    let mut ack = true;
    let mut hello = false;
    loop {
        let out = tokio::select! {
            _ = sleep_until(*deadline), if !s.ready => return Ok(Some(70)),
            _ = sleep_until(next), if hello => {
                if !ack { return Ok(None) }
                ack = false;
                next = Instant::now() + interval;
                Some(json!({"op":1,"d":s.seq}))
            }
            _ = rx.changed(), if s.ready => {
                Some(json!({"op":3,"d":rx.borrow_and_update().clone()}))
            }
            Some(done) = tasks.join_next() => {
                if done.is_err() { tracing::error!("dispatch task failed") }
                continue
            }
            msg = ws.next() => {
                let packet = match msg.context("gateway ended")?? {
                    Message::Text(x) => x,
                    Message::Close(code) => {
                        return Ok(s.close(code.map_or(1006, |c| u16::from(c.code))))
                    }
                    Message::Ping(_) => {
                        timeout(Duration::from_secs(10), ws.flush()).await??;
                        continue
                    }
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<V>(&packet) else { continue };
                let d = &v["d"];
                match v["op"].as_u64() {
                    Some(10) if !hello => {
                        let ms = d["heartbeat_interval"].as_u64()
                            .filter(|n| *n > 0 && *n <= 120000)
                            .context("bad heartbeat")?;
                        interval = Duration::from_millis(ms);
                        next = Instant::now() + interval;
                        hello = true;
                        Some(s.hello(&app.rest.token, &rx.borrow_and_update()))
                    }
                    Some(1) => Some(json!({"op":1,"d":s.seq})),
                    Some(11) => {
                        ack = true;
                        if s.ready { app.heartbeat(tasks) }
                        None
                    }
                    Some(7) => return Ok(None),
                    Some(9) => {
                        if d != true {
                            s.session.clear();
                            s.seq = None;
                        }
                        return Ok(None)
                    }
                    Some(0) if hello => {
                        let event = string(&v["t"]);
                        if let Some(seq) = v["s"].as_u64() { s.seq = Some(seq) }
                        match event {
                            "READY" => {
                                if d["user"]["id"]!=app.bot {tracing::error!(kind="identity","wrong gateway user");return Ok(Some(78));}
                                s.session = d["session_id"].as_str()
                                    .context("missing session")?.to_owned();
                            }
                            "RESUMED" if !s.session.is_empty() => {}
                            _ => {
                                if s.ready || !s.session.is_empty() { app.dispatch(event, d, tasks) }
                                continue
                            }
                        }
                        s.ready = true;
                        app.connected.store(true, Relaxed);
                        tracing::info!("gateway connected");
                        app.dispatch(event, d, tasks);
                        Some(json!({"op":3,"d":rx.borrow_and_update().clone()}))
                    }
                    _ => None
                }
            }
        };
        if let Some(out) = out {
            timeout(
                Duration::from_secs(10),
                ws.send(Message::Text(out.to_string().into())),
            )
            .await??;
        }
    }
}

const IGNORED: &[&str] = &[
    "TYPING_START",
    "PRESENCE_UPDATE",
    "PRESENCE_UPDATE_BULK",
    "MESSAGE_REACTION_ADD",
    "MESSAGE_REACTION_ADD_MANY",
    "MESSAGE_REACTION_REMOVE",
    "MESSAGE_REACTION_REMOVE_ALL",
    "MESSAGE_REACTION_REMOVE_EMOJI",
    "VOICE_STATE_UPDATE",
    "VOICE_SERVER_UPDATE",
    "CHANNEL_PINS_UPDATE",
    "WEBHOOKS_UPDATE",
    "INVITE_CREATE",
    "INVITE_DELETE",
    "GUILD_EMOJIS_UPDATE",
    "GUILD_STICKERS_UPDATE",
    "GUILD_AUDIT_LOG_ENTRY_CREATE",
    "PASSIVE_UPDATES",
    "CALL_CREATE",
    "CALL_UPDATE",
    "CALL_DELETE",
    "ENTRANCE_SOUND_PLAY",
];

#[test]
fn close_resume_codes() {
    let mut s = Session {
        session: "a".into(),
        seq: Some(2),
        ready: false,
    };
    assert_eq!(s.close(4009), None);
    assert_eq!(s.hello("", &V::Null)["op"], 6);
    assert_eq!(s.close(4007), None);
    assert_eq!(s.hello("", &V::Null)["op"], 2);
}
