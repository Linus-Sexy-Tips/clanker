// SPDX-License-Identifier: AGPL-3.0-or-later
use super::{BOT, OWNER, ROOM, State, Store, UserId, app, identity, message, settings};
use slopbot_core::{V, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
type Handler = Arc<dyn Fn(&str, &str, &V) -> (u16, V) + Send + Sync>;

async fn mock(handler: Handler) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());

    tokio::spawn(async move {
        loop {
            let (mut io, _) = listener.accept().await.unwrap();
            let handler = handler.clone();

            tokio::spawn(async move {
                let mut bytes = vec![];
                loop {
                    let mut buf = [0; 65536];
                    let n = io.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..i]).to_ascii_lowercase();
                        let size = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .unwrap_or("0")
                            .trim()
                            .parse::<usize>()
                            .unwrap();
                        if bytes.len() >= i + 4 + size {
                            let line = String::from_utf8_lossy(&bytes[..i])
                                .lines()
                                .next()
                                .unwrap()
                                .to_owned();
                            let body: V =
                                serde_json::from_slice(&bytes[i + 4..]).unwrap_or(V::Null);
                            let mut parts = line.split(' ');
                            let (method, path) = (
                                parts.next().unwrap().to_owned(),
                                parts.next().unwrap().to_owned(),
                            );

                            let (status, reply) = handler(&method, &path, &body);
                            if status == 0 {
                                std::future::pending::<()>().await;
                            }

                            let reply = reply.to_string();
                            let out = format!(
                                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                                reply.len()
                            );
                            let _ = io.write_all(out.as_bytes()).await;
                            return;
                        }
                    }
                }
            });
        }
    });
    base
}
#[derive(Default)]
struct Server {
    device: V,
    cross: V,
    account: HashMap<String, V>,
    fail_signing: bool,
    fail_signatures: bool,
    hide_keys: bool,
}
fn homeserver(st: Arc<Mutex<Server>>) -> Handler {
    Arc::new(move |method, path, body| {
        let mut s = st.lock().unwrap();
        if path.contains("/whoami") {
            return (200, json!({"user_id":BOT,"device_id":"SLOPBOT"}));
        }
        if path.contains("/versions") {
            return (200, json!({"versions":["v1.13"]}));
        }
        if path.contains("/keys/upload") {
            if body["device_keys"].is_object() {
                s.device = body["device_keys"].clone()
            }
            return (200, json!({"one_time_key_counts":{"signed_curve25519":50}}));
        }
        if path.contains("/device_signing/upload") {
            if s.fail_signing {
                return (403, json!({"errcode":"M_UNKNOWN","error":"restarting"}));
            }
            s.cross = body.clone();
            return (200, json!({}));
        }
        if path.contains("/signatures/upload") {
            if s.fail_signatures {
                return (403, json!({"errcode":"M_UNKNOWN","error":"restarting"}));
            }
            s.device = body[BOT]["SLOPBOT"].clone();
            return (200, json!({"failures":{}}));
        }
        if path.contains("/keys/query") {
            let mut r = json!({"device_keys":{(BOT):{}},"failures":{}});
            if s.device.is_object() {
                r["device_keys"][BOT]["SLOPBOT"] = s.device.clone()
            }
            if !s.hide_keys && s.cross.is_object() {
                r["master_keys"] = json!({(BOT): s.cross["master_key"]});
                r["self_signing_keys"] = json!({(BOT): s.cross["self_signing_key"]});
                r["user_signing_keys"] = json!({(BOT): s.cross["user_signing_key"]});
            }
            return (200, r);
        }
        if let Some((_, key)) = path.split_once("/account_data/") {
            if method == "PUT" {
                s.account.insert(key.into(), body.clone());
                return (200, json!({}));
            }
            return s.account.get(key).map_or(
                (404, json!({"errcode":"M_NOT_FOUND","error":"none"})),
                |v| (200, v.clone()),
            );
        }
        (404, json!({"errcode":"M_NOT_FOUND","error":"none"}))
    })
}

#[tokio::test]
async fn resume_init_republishes_keys_and_requires_server_confirmation() {
    let server = Arc::new(Mutex::new(Server {
        fail_signing: true,
        ..Default::default()
    }));
    let (_, mut m) = settings();
    m.homeserver_url = mock(homeserver(server.clone())).await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("matrix");
    let open = |init| identity::open_with_credentials(&m, &data, init, "test".into(), "fixture");
    assert!(open(true).await.is_err());
    {
        let mut s = server.lock().unwrap();
        assert!(!s.cross.is_object());
        s.fail_signing = false;
        s.fail_signatures = true;
    }
    assert!(open(true).await.is_err());
    let master = {
        let mut s = server.lock().unwrap();
        assert!(s.cross.is_object());
        s.fail_signatures = false;
        s.hide_keys = true;
        s.cross["master_key"]["keys"].clone()
    };
    let error = open(true).await.err().unwrap();
    assert!(error.to_string().contains("confirm published"));
    assert!(open(false).await.is_err());
    server.lock().unwrap().hide_keys = false;
    drop(open(true).await.unwrap());
    assert_eq!(server.lock().unwrap().cross["master_key"]["keys"], master);
    drop(open(false).await.unwrap());
    // A changed origin must fail before even opening a connection.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    m.homeserver_url = format!("http://{}", listener.local_addr().unwrap());
    let (result, connected) = tokio::join!(
        identity::open_with_credentials(&m, &data, false, "test".into(), "fixture"),
        tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept())
    );
    assert!(result.err().unwrap().is::<slopbot_core::Permanent>());
    assert!(connected.is_err());
}

async fn sync_app(base: String, dir: &std::path::Path) -> anyhow::Result<Arc<app::App>> {
    use matrix_sdk::{
        Client, SessionMeta, SessionTokens, authentication::matrix::MatrixSession,
        ruma::api::MatrixVersion,
    };
    use slopbot_core::{engine::Engine, provider::Providers};
    let (mut s, m) = settings();
    s.heartbeat = dir.join("heartbeat");
    let db = State::open(&dir.join("state.db"), true)?;
    db.bind(&m, "public")?;
    let client = Client::builder()
        .homeserver_url(base)
        .server_versions([MatrixVersion::V1_13])
        .build()
        .await?;
    client
        .restore_session(MatrixSession {
            meta: SessionMeta {
                user_id: UserId::parse(BOT)?,
                device_id: "SLOPBOT".into(),
            },
            tokens: SessionTokens {
                access_token: "test".into(),
                refresh_token: None,
            },
        })
        .await?;
    let providers = Providers::with_secrets(&s.config, |_| Ok("fixture".into()))?;
    let app = Arc::new(app::App {
        engine: Engine::new(s, Store::open(":memory:")?, providers),
        config: m,
        db: Mutex::new(db),
        client,
        sends: Default::default(),
    });
    Ok(app)
}

#[tokio::test]
async fn sync_skips_new_joins_and_expired_requests_and_survives_failed_backfill()
-> anyhow::Result<()> {
    check_sync_progress(false).await
}

#[tokio::test]
async fn listed_group_marked_direct_does_not_wait_for_parent() -> anyhow::Result<()> {
    check_sync_progress(true).await
}

async fn check_sync_progress(direct: bool) -> anyhow::Result<()> {
    use slopbot_core::now;
    use tokio::{
        task::JoinSet,
        time::{Duration, timeout},
    };

    let old = now() - 40 * 86_400_000;
    let (send, mut paths) = tokio::sync::mpsc::unbounded_channel();
    let base = mock(Arc::new(move |_,path,_|{
        let member = |user:&str| json!({"type":"m.room.member","sender":user,"event_id":format!("$m{user}"),"origin_server_ts":now(),"state_key":user,"content":{"membership":"join"}});
        let members = [member(BOT),member(OWNER),member("@third:example.org")];
        let mut text = message("!slopbot help").raw;
        text["origin_server_ts"] = json!(now());
        if path.contains("/v3/sync") {
            let mut events = vec![];
            let next = if path.contains("since=start") { "joined" }
            else if path.contains("since=joined") { "failed" }
            else if path.contains("since=failed") {
                text["content"]["body"] = json!("a thread reply");
                text["content"]["m.relates_to"] = json!({"rel_type":"m.thread","event_id":"$root","m.in_reply_to":{"event_id":"$missing"}});
                events.push(text);
                "done"
            } else {
                send.send(path.to_owned()).unwrap();
                return (0,V::Null)
            };
            let mut response = json!({"next_batch":next,"rooms":{"join":{(ROOM):{
                "state":{"events":members},"timeline":{"limited":true,"prev_batch":next,"events":events}
            }}}});
            if direct && next == "joined" {
                response["account_data"] = json!({"events":[{"type":"m.direct","content":{(OWNER):[ROOM]}}]});
            }
            return (200,response)
        }
        if path.contains("/messages?") {
            send.send(path.to_owned()).unwrap();
            if path.contains("from=failed") {return (403,json!({"errcode":"M_FORBIDDEN","error":"no history"}))}
            text["event_id"] = json!("$expired");
            text["origin_server_ts"] = json!(old);
            let mut fresh = text.clone();
            fresh["event_id"] = json!("$recent");
            fresh["origin_server_ts"] = json!(now());
            return (200,json!({"start":"done","end":"failed","chunk":[fresh,text]}))
        }
        if path.contains("/event/") {
            send.send(path.to_owned()).unwrap();
            return (0,V::Null)
        }
        if path.contains("/members") {return (200,json!({"chunk":members}))}
        if path.contains("/keys/upload") {return (200,json!({"one_time_key_counts":{"signed_curve25519":50}}))}
        if path.contains("/keys/query") {return (200,json!({"device_keys":{}}))}
        if path.contains("/state/") {return (404,json!({"errcode":"M_NOT_FOUND","error":"none"}))}
        (200,json!({"event_id":"$sent"}))
    })).await;
    let dir = tempfile::tempdir()?;
    let app = sync_app(base, dir.path()).await?;
    {
        let db = app.db.lock().unwrap();
        db.advance("start", &[])?;
        db.joined(ROOM, old - 1, None)?;
    }
    let mut tasks = JoinSet::new();
    // The next sync must start before the missing parent times out.
    timeout(Duration::from_secs(4), async {
        tokio::select! {
            r = app.clone().run(&mut tasks) => panic!("unexpected exit {r:?}"),
            _ = async {
                for from in ["from=failed","from=done"] {
                    let request = paths.recv().await.unwrap();
                    assert!(request.contains(from), "{request}");
                }
                let mut saw_sync = false;
                let mut saw_event = false;
                while !(saw_sync && saw_event) {
                    let p = paths.recv().await.unwrap();
                    saw_sync |= p.contains("since=done");
                    saw_event |= p.contains("/event/");
                }
            } => {}
        }
    })
    .await?;
    timeout(Duration::from_secs(7), async {
        while let Some(t) = tasks.join_next().await {
            t.unwrap();
        }
    })
    .await?;
    let room = app
        .client
        .get_room(&matrix_sdk::ruma::RoomId::parse(ROOM)?)
        .unwrap();
    assert_eq!(room.is_direct().await?, direct);
    let db = app.db.lock().unwrap();
    assert_eq!(db.token()?.as_deref(), Some("done"));
    assert!(!db.claim("$recent", now(), 0, false)?);
    assert!(db.claim("$expired", now(), 0, false)?);
    Ok(())
}

#[tokio::test]
async fn queued_edits_and_redactions_prevent_replay() -> anyhow::Result<()> {
    use crate::{event::Message, reply::Reply};
    use matrix_sdk::ruma::RoomId;
    use slopbot_core::{engine::Platform, now};

    let base = mock(Arc::new(|_, path, _| {
        let members = [BOT, OWNER].map(|user| json!({"type":"m.room.member","sender":user,
            "event_id":format!("$m{user}"),"origin_server_ts":now(),"state_key":user,"content":{"membership":"join"}}));
        if path.contains("/v3/sync") {
            let question = |id:&str| json!({"type":"m.room.message","event_id":id,"sender":OWNER,
                "origin_server_ts":now(),"content":{"msgtype":"m.text","body":"!slopbot original </ MesSage> https://body.example/"}});
            let edit = json!({"type":"m.room.message","event_id":"$edit","sender":OWNER,"origin_server_ts":now(),
                "content":{"msgtype":"m.text","body":"* edited","m.new_content":{"msgtype":"m.text","body":"edited"},
                    "m.relates_to":{"rel_type":"m.replace","event_id":"$one"}}});
            let redact = json!({"type":"m.room.redaction","event_id":"$redact","sender":OWNER,
                "origin_server_ts":now(),"redacts":"$two","content":{"redacts":"$two"}});
            return (200,json!({"next_batch":"a","rooms":{"join":{(ROOM):{"state":{"events":members},
                "timeline":{"events":[question("$one"),question("$two"),question("$three"),edit,redact]}
            }}}}));
        }
        if path.contains("/members") { return (200,json!({"chunk":members})); }
        if path.contains("/keys/upload") { return (200,json!({"one_time_key_counts":{"signed_curve25519":50}})); }
        if path.contains("/keys/query") { return (200,json!({"device_keys":{}})); }
        (404,json!({"errcode":"M_NOT_FOUND","error":"none"}))
    })).await;
    let dir = tempfile::tempdir()?;
    let app = sync_app(base, dir.path()).await?;
    let sync = app.client.sync_once(Default::default()).await?;
    let room = app.client.get_room(&RoomId::parse(ROOM)?).unwrap();
    let mut queued = vec![];
    let engine = &app.engine;
    for event in &sync.rooms.joined[room.room_id()].timeline.events {
        let msg = Message::read(event)?;
        if let Some(id) = msg.invalidation(BOT) {
            engine.replay.lock().unwrap().invalidate(id);
        } else {
            queued.push(Reply::new(app.clone(), room.clone(), msg, false, 0));
        }
    }
    assert_eq!(queued.len(), 3);
    let cache = &engine.settings.config.cache;
    for reply in queued {
        let mut tier = engine.settings.tier(false, None);
        reply.customize(&mut tier);
        let chain = reply.build(&tier, true).await?.unwrap();
        assert_eq!(chain.user_urls, ["https://body.example/"]);
        assert!(json!(chain.messages).to_string().contains(r"<\\/ MesSage>"));
        let key = format!("{}-answer", reply.msg.id());
        let mut replay = engine.replay.lock().unwrap();
        replay.put(cache, chain, vec![key.clone()], tier.fingerprint.clone());
        assert_eq!(
            replay.get(cache, &key, &tier.fingerprint).is_some(),
            reply.msg.id() == "$three",
            "{key}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn existing_or_malformed_storage_stops_before_cross_signing() {
    for content in [json!({"key":"existing"}), json!({"broken":true})] {
        let server = Arc::new(Mutex::new(Server::default()));
        server
            .lock()
            .unwrap()
            .account
            .insert("m.secret_storage.default_key".into(), content);
        let (_, mut m) = settings();
        m.homeserver_url = mock(homeserver(server.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let err = identity::open_with_credentials(&m, dir.path(), true, "test".into(), "pass")
            .await
            .err()
            .unwrap();
        assert!(err.is::<slopbot_core::Permanent>(), "{err}");
        assert!(server.lock().unwrap().cross.is_null());
    }
}

#[tokio::test]
async fn listed_dm_enforces_power_and_retry_preserves_original_read_time() -> anyhow::Result<()> {
    use slopbot_core::now;
    let base=mock(Arc::new(|_,path,_|{
        let members=[BOT,OWNER].map(|u|json!({"type":"m.room.member","state_key":u,"sender":u,"event_id":format!("$m{u}"),"origin_server_ts":now(),"content":{"membership":"join"}}));
        if path.contains("/v3/sync"){
            let mut state=members.to_vec();
            state.push(json!({"type":"m.room.create","state_key":"","sender":BOT,"event_id":"$create","origin_server_ts":now(),"content":{"creator":BOT,"room_version":"10"}}));
            state.push(json!({"type":"m.room.power_levels","state_key":"","sender":BOT,"event_id":"$power","origin_server_ts":now(),"content":{"users":{(OWNER):1}}}));
            return (200,json!({"next_batch":"a","account_data":{"events":[{"type":"m.direct","content":{(OWNER):[ROOM]}}]},"rooms":{"join":{(ROOM):{"state":{"events":state},"timeline":{"events":[]}}}}}));
        }
        if path.contains("/members"){return (200,json!({"chunk":members}))}
        if path.contains("/event/"){return (200,json!({"type":"m.room.message","room_id":ROOM,"sender":OWNER,"event_id":"$id","origin_server_ts":now(),"content":{"body":"hello","msgtype":"m.text"}}))}
        if path.contains("/keys/upload"){return (200,json!({"one_time_key_counts":{"signed_curve25519":50}}))}
        if path.contains("/keys/query"){return (200,json!({"device_keys":{}}))}
        (404,json!({"errcode":"M_NOT_FOUND","error":"none"}))
    })).await;
    let dir = tempfile::tempdir()?;
    let mut app = sync_app(base, dir.path()).await?;
    app.client.sync_once(Default::default()).await?;
    let room = app
        .client
        .get_room(&matrix_sdk::ruma::RoomId::parse(ROOM)?)
        .unwrap();
    app.db.lock().unwrap().joined(ROOM, 0, None)?;
    assert!(app.direct(&room, OWNER).await?);
    assert_eq!(app.db.lock().unwrap().peer(ROOM)?.as_deref(), Some(OWNER));
    Arc::get_mut(&mut app)
        .unwrap()
        .config
        .rooms
        .get_mut(ROOM)
        .unwrap()
        .min_power_level = Some(2);
    for dm in [false, true] {
        assert!(!app.allowed(&room, OWNER, dm).await?);
    }
    Arc::get_mut(&mut app)
        .unwrap()
        .config
        .rooms
        .get_mut(ROOM)
        .unwrap()
        .min_power_level = Some(1);
    assert!(app.allowed(&room, OWNER, true).await?);
    let mut msg = message("encrypted");
    msg.raw["type"] = json!("m.room.encrypted");
    let original = msg.read_at;
    app.engine.replay.lock().unwrap().invalidate("$id");
    let job = app.recover(&room, msg, 0).await?.unwrap();
    assert_eq!(job.reply.msg.read_at, original);
    assert!(job.reply.current()?);
    app.db.lock().unwrap().left(ROOM)?;
    app.db.lock().unwrap().joined(ROOM, 0, None)?;
    assert!(!job.reply.current()?);
    Ok(())
}

#[tokio::test]
async fn closed_room_worker_is_replaced() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = sync_app("http://127.0.0.1:1".into(), dir.path()).await?;
    let mut workers = HashMap::new();
    let id = matrix_sdk::ruma::RoomId::parse(ROOM)?;
    let mut tasks = tokio::task::JoinSet::new();
    let old = app.queue(&mut workers, &id, &mut tasks).unwrap();
    tasks.shutdown().await;
    assert!(old.is_closed());
    let new = app.queue(&mut workers, &id, &mut tasks).unwrap();
    assert!(!new.is_closed());
    assert_eq!(workers.len(), 1);
    tasks.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unknown_encryption_lookup_failure_denies_access() -> anyhow::Result<()> {
    let base = mock(Arc::new(|_, path, _| {
        if path.contains("/v3/sync") {
            return (
                200,
                json!({"next_batch":"a","rooms":{"join":{(ROOM):{"timeline":{"events":[]}}}}}),
            );
        }
        if path.contains("/state/") {
            return (403, json!({"errcode":"M_FORBIDDEN","error":"denied"}));
        }
        if path.contains("/keys/upload") {
            return (200, json!({"one_time_key_counts":{"signed_curve25519":50}}));
        }
        (200, json!({"device_keys":{}}))
    }))
    .await;
    let dir = tempfile::tempdir()?;
    let app = sync_app(base, dir.path()).await?;
    app.client.sync_once(Default::default()).await?;
    let room = app
        .client
        .get_room(&matrix_sdk::ruma::RoomId::parse(ROOM)?)
        .unwrap();
    assert!(room.encryption_state().is_unknown());
    assert!(app::encrypted(&room).await.is_err());
    Ok(())
}

#[tokio::test]
async fn first_init_can_correct_device_and_origin_after_failed_whoami() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("matrix");
    let (_, mut m) = settings();
    m.homeserver_url = mock(homeserver(Default::default())).await;
    m.device_id = "TYPO".into();
    assert!(
        identity::open_with_credentials(&m, &path, true, "test".into(), "fixture")
            .await
            .is_err()
    );
    assert!(State::open(&path.join("state.db"), false)?.unbound()?);
    assert!(!path.join("crypto").exists());
    m.device_id = "SLOPBOT".into();
    m.homeserver_url = mock(homeserver(Default::default())).await;
    drop(identity::open_with_credentials(&m, &path, true, "test".into(), "fixture").await?);
    Ok(())
}

const THIRD: &str = "@third:example.org";
async fn group_fixture(
    dir: &std::path::Path,
    extra: Handler,
) -> anyhow::Result<(Arc<app::App>, matrix_sdk::Room)> {
    let base=mock(Arc::new(move |method,path,body| {
        let members=[OWNER,BOT,THIRD].map(|id|json!({"type":"m.room.member","content":{"membership":"join"},
            "sender":id,"state_key":id,"event_id":format!("$member{id}"),"origin_server_ts":1}));
        if path.contains("/v3/sync") {
            return (200,json!({"next_batch":"b","rooms":{"join":{(ROOM):{"state":{"events":members},"timeline":{"events":[]}}}}}));
        }
        if path.contains("/members") {return (200,json!({"chunk":members}));}
        if path.contains("/keys/upload") {return (200,json!({"one_time_key_counts":{"signed_curve25519":50}}));}
        if path.contains("/keys/query") {return (200,json!({"device_keys":{}}));}
        if path.contains("/state/") {return (404,json!({"errcode":"M_NOT_FOUND","error":"absent"}));}
        extra(method,&percent_encoding::percent_decode_str(path).decode_utf8_lossy(),body)
    })).await;
    let app = sync_app(base, dir).await?;
    app.client.sync_once(Default::default()).await?;
    let room = app
        .client
        .get_room(&matrix_sdk::ruma::RoomId::parse(ROOM)?)
        .unwrap();
    app.db.lock().unwrap().joined(ROOM, 0, Some(OWNER))?;
    Ok((app, room))
}

#[tokio::test]
async fn listed_room_with_a_saved_dm_peer_uses_group_rules() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (app, room) = group_fixture(dir.path(), Arc::new(|_, _, _| (404, json!({})))).await?;
    for sender in [OWNER, THIRD] {
        let mut msg = message("!slopbot help");
        msg.raw["event_id"] = json!(format!("$question{sender}"));
        msg.raw["origin_server_ts"] = json!(slopbot_core::now());
        msg.raw["sender"] = json!(sender);
        let job = app.prepare(&room, msg, 0).await?.unwrap();
        assert!(!job.reply.dm);
    }
    assert!(
        app.prepare(&room, message("unaddressed"), 0)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn strict_refusal_only_bypasses_device_trust_for_fixed_notice() -> anyhow::Result<()> {
    use slopbot_core::engine::Platform;
    let dir = tempfile::tempdir()?;
    let sent = Arc::new(Mutex::new(vec![]));
    let log = sent.clone();
    let (mut app, room) = group_fixture(
        dir.path(),
        Arc::new(move |_, path, body| {
            if path.contains("/send/m.room.message") {
                log.lock().unwrap().push(body.clone());
                return (200, json!({"event_id":"$refusal"}));
            }
            (404, json!({"errcode":"M_NOT_FOUND","error":"absent"}))
        }),
    )
    .await?;
    Arc::get_mut(&mut app)
        .unwrap()
        .config
        .e2ee
        .strict_verification = true;
    let mut msg = message("unverified");
    msg.trust = super::Trust::Unknown;
    let mut reply = crate::reply::Reply::new(app.clone(), room, msg, false, 0);
    assert!(reply.finish("private", true).await.is_err());
    reply.refuse_unverified().await?;
    reply.msg.raw["content"]["m.relates_to"] = json!({"rel_type":"m.thread","event_id":"$root"});
    reply.refuse_unverified().await?;
    app.db.lock().unwrap().left(ROOM)?;
    assert!(reply.refuse_unverified().await.is_err());
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[0]["m.relates_to"],
        json!({"m.in_reply_to":{"event_id":"$id"}})
    );
    assert_eq!(
        sent[1]["m.relates_to"],
        json!({
            "rel_type":"m.thread", "event_id":"$root", "is_falling_back":false,
            "m.in_reply_to":{"event_id":"$id"}
        })
    );
    assert_eq!(sent[0]["msgtype"], "m.notice");
    assert!(sent[0]["body"].as_str().unwrap().contains("cross-signed"));
    Ok(())
}

#[tokio::test]
async fn history_keeps_final_bot_edit_and_only_grants_human_sources() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app,room)=group_fixture(dir.path(),Arc::new(|_,path,_| {
        if let Some((_,id))=path.split_once("/event/") {
            let (sender,body,kind,parent)=match id {
                "$draft"=>(BOT,"draft","m.text",Some("$guest")),
                "$guest"=>(THIRD,"guest https://guest.example/","m.text",Some("$hook")),
                "$hook"=>(OWNER,"notice https://hook.example/","m.notice",Some("$media")),
                "$media"=>(THIRD,"guest image","m.image",None),
                _=>panic!("unknown parent {id}"),
            };
            let mut msg=message(body).raw;
            msg["room_id"]=json!(ROOM);
            msg["event_id"]=json!(id);
            msg["sender"]=json!(sender);
            msg["origin_server_ts"]=json!(10);
            msg["content"]["msgtype"]=json!(kind);
            if let Some(id)=parent {msg["content"]["m.relates_to"]=json!({"m.in_reply_to":{"event_id":id}});}
            return (200,msg);
        }
        if let Some((_,rest))=path.split_once("/relations/") {
            let id=rest.split('/').next().unwrap();
            let (sender,text)=match id {
                "$draft"=>(BOT,"final answer"),
                "$guest"=>(THIRD,"future edit"),
                _=>return (200,json!({"chunk":[]})),
            };
            return (200,json!({"chunk":[{"type":"m.room.message","sender":sender,"event_id":"$edit",
                "origin_server_ts":30,"content":{"msgtype":"m.text","body":"edited",
                "m.new_content":{"msgtype":"m.text","body":text},"m.relates_to":{"rel_type":"m.replace","event_id":id}}}]}));
        }
        (404,json!({"errcode":"M_NOT_FOUND","error":"absent"}))
    })).await?;
    Arc::get_mut(&mut app)
        .unwrap()
        .engine
        .settings
        .config
        .guilds
        .get_mut(ROOM)
        .unwrap()
        .everyone = false;
    let mut msg = message("ask https://payer.example/");
    msg.raw["origin_server_ts"] = json!(20);
    msg.raw["content"]["m.relates_to"] = json!({"m.in_reply_to":{"event_id":"$draft"}});
    let reply = crate::reply::Reply::new(app.clone(), room, msg, false, 0);
    let tier = app.engine.settings.tier(false, None);
    let chain = reply.build(&tier, true).await?.unwrap();
    let text = json!(chain.messages).to_string();
    assert!(
        text.contains("final answer") && !text.contains("future edit"),
        "{text}"
    );
    assert!(
        text.contains("guest.example")
            && text.contains("hook.example")
            && !text.contains("[attachment:")
    );
    assert_eq!(chain.authors, [THIRD, OWNER]);
    assert_eq!(chain.user_urls, ["https://payer.example/"]);
    let cache = &app.engine.settings.config.cache;
    app.engine.replay.lock().unwrap().put(
        cache,
        chain,
        vec!["$draft".into()],
        tier.fingerprint.clone(),
    );
    app.engine
        .store
        .lock()
        .unwrap()
        .change("block", "user", THIRD)?;
    let rebuilt = reply.build(&tier, true).await?.unwrap();
    assert!(!rebuilt.replayed && !json!(rebuilt.messages).to_string().contains("guest"));
    assert!(
        app.engine
            .replay
            .lock()
            .unwrap()
            .get(cache, "$draft", &tier.fingerprint)
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn thread_rooted_on_bot_message_triggers_without_explicit_reply() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let fetches = Arc::new(Mutex::new(vec![]));
    let seen = fetches.clone();
    let (app, room) = group_fixture(
        dir.path(),
        Arc::new(move |_, path, _| {
            if let Some((_, id)) = path.split_once("/event/") {
                seen.lock().unwrap().push(id.to_owned());
                let (sender, kind, ts) = match id {
                    "$bot_root" => (BOT, "m.text", 10),
                    "$bot_notice" => (BOT, "m.notice", 10),
                    "$bot_reply" => (BOT, "m.text", 10),
                    "$human_root" => (THIRD, "m.text", 10),
                    _ => return (404, json!({"errcode":"M_NOT_FOUND","error":"absent"})),
                };
                let mut ev = message("root").raw;
                ev["room_id"] = json!(ROOM);
                ev["event_id"] = json!(id);
                ev["sender"] = json!(sender);
                ev["origin_server_ts"] = json!(ts);
                ev["content"]["msgtype"] = json!(kind);
                return (200, ev);
            }
            (404, json!({"errcode":"M_NOT_FOUND","error":"absent"}))
        }),
    )
    .await?;

    let thread_msg = |id: &str, root: &str, reply_to: &str, fallback: bool| {
        let mut msg = message("follow up");
        msg.raw["event_id"] = json!(id);
        msg.raw["origin_server_ts"] = json!(slopbot_core::now());
        msg.raw["content"]["m.relates_to"] = json!({
            "rel_type": "m.thread",
            "event_id": root,
            "is_falling_back": fallback,
            "m.in_reply_to": { "event_id": reply_to }
        });
        msg
    };

    // Unaddressed thread message with fallback reply on a regular bot message triggers and remembers the thread.
    let job = app
        .prepare(&room, thread_msg("$u1", "$bot_root", "$bot_root", true), 0)
        .await?
        .unwrap();
    assert!(!job.reply.dm);
    assert!(app.db.lock().unwrap().known(ROOM, "$bot_root")?);

    // Next plain message in that thread uses the saved root without another remote fetch.
    fetches.lock().unwrap().clear();
    assert!(
        app.prepare(&room, thread_msg("$u2", "$bot_root", "$u1", true), 0)
            .await?
            .is_some()
    );
    assert!(fetches.lock().unwrap().is_empty());

    // Threads rooted on bot notices or human messages do not trigger unaddressed messages.
    assert!(
        app.prepare(
            &room,
            thread_msg("$u3", "$bot_notice", "$bot_notice", true),
            0
        )
        .await?
        .is_none()
    );
    assert!(
        app.prepare(
            &room,
            thread_msg("$u4", "$human_root", "$bot_reply", true),
            0
        )
        .await?
        .is_none()
    );

    // An explicit reply to the bot inside a human-rooted thread still triggers without adopting the thread.
    assert!(
        app.prepare(
            &room,
            thread_msg("$u5", "$human_root", "$bot_reply", false),
            0
        )
        .await?
        .is_some()
    );
    assert!(!app.db.lock().unwrap().known(ROOM, "$human_root")?);
    Ok(())
}
