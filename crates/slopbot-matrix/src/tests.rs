// SPDX-License-Identifier: AGPL-3.0-or-later
mod homeserver;
use crate::{
    app, config,
    event::{Message, Trust},
    identity, media, render,
    state::State,
};
use matrix_sdk::ruma::{
    RoomVersionId, UserId,
    events::room::{
        EncryptedFile,
        power_levels::{RoomPowerLevels, RoomPowerLevelsSource},
    },
};
use slopbot_core::{
    commands::{self, Command},
    json,
    store::Store,
};
use std::{io::Read, path::Path};
const EXAMPLE: &str = include_str!("../../../slopbot-matrix.example.toml");
const BOT: &str = "@slopbot:example.org";
const OWNER: &str = "@owner:example.org";
const ROOM: &str = "!opaqueid";
fn settings() -> (slopbot_core::config::Settings, config::Matrix) {
    config::parse(
        &format!("{EXAMPLE}\n[matrix.rooms.'!opaqueid']\neveryone=true"),
        Path::new("."),
    )
    .unwrap()
}
fn message(body: &str) -> Message {
    Message {
        raw: json!({"type":"m.room.message","event_id":"$id","sender":OWNER,"content":{"msgtype":"m.text","body":body}}),
        trust: Trust::Plain,
        read_at: std::time::Instant::now(),
    }
}
#[test]
fn example_and_defaults() {
    let (s, m) = settings();
    assert!(!m.e2ee.strict_verification && !m.e2ee.key_backup && !m.read_receipts);
    assert!(m.stream && m.edit_interval_ms == 3000 && s.config.limits.enabled);
    assert!(s.base.contains("Matrix") && s.base.contains("SlopBot"));
    assert_eq!(m.command_prefix, "!slopbot");
    let without_prefix = EXAMPLE.replace(r#"command_prefix = "!slopbot""#, "");
    let (_, defaults) = config::parse(&without_prefix, Path::new(".")).unwrap();
    assert_eq!(defaults.command_prefix, m.command_prefix);
    for local in [
        "http://127.0.0.1:6167",
        "http://[::1]:6167",
        "http://localhost:6167",
    ] {
        let (_, m) = config::parse(
            &EXAMPLE.replace("https://matrix.example.org", local),
            Path::new("."),
        )
        .unwrap();
        assert_eq!(m.homeserver_url, local);
    }
}
#[test]
fn invalid_config() {
    for (from, to) in [
        ("https:", "http:"),
        ("https://matrix.example.org", "http://127.0.0.1.example.org"),
        ("https://matrix.example.org", "http://user@127.0.0.1:6167"),
        ("3000", "0"),
        (BOT, "@*:example.org"),
        (OWNER, "owner"),
        ("stream =", "typo ="),
        ("admins = []", "admins = ['*']"),
    ] {
        assert!(
            config::parse(&EXAMPLE.replace(from, to), Path::new(".")).is_err(),
            "{to}"
        );
    }
    for id in ["!", "#alias:host", "!room:*", "!bad room", "!bad:", "*"] {
        assert!(!config::room(id), "{id}");
    }
    assert!(config::room(ROOM) && config::room("!a:example.org"));
}
#[test]
fn v12_creators_have_infinite_power() {
    let owner = UserId::parse(OWNER).unwrap();
    let additional = UserId::parse("@other:example.org").unwrap();
    let levels = RoomPowerLevels::new(
        RoomPowerLevelsSource::None,
        &RoomVersionId::V12.rules().unwrap().authorization,
        [owner.clone(), additional.clone()],
    );
    assert!(app::power(levels.for_user(&owner), i64::MAX));
    assert!(app::power(levels.for_user(&additional), i64::MAX));
    assert!(!app::power(
        levels.for_user(&UserId::parse(BOT).unwrap()),
        1
    ));
}
#[test]
fn dm_requires_both_participants_and_no_third_invite() {
    assert!(app::pair(&[BOT, OWNER], BOT, OWNER));
    for active in [
        &[BOT, OWNER, "@third:host"][..],
        &[BOT],
        &[OWNER, "@third:host"],
    ] {
        assert!(!app::pair(active, BOT, OWNER))
    }
}
#[test]
fn invite_requires_permission_and_destination() {
    let (s, mut m) = settings();
    let mut p = Store::open(":memory:").unwrap().policy(&s.config).unwrap();
    let u = "@other:example.org";
    assert!(m.invite(&s.config, &p, ROOM, OWNER, false));
    assert!(!m.invite(&s.config, &p, "!other", OWNER, false));
    assert!(m.invite(&s.config, &p, "!other", OWNER, true));
    assert!(!m.invite(&s.config, &p, ROOM, u, false));
    m.access.inviters.push(u.into());
    assert!(m.invite(&s.config, &p, ROOM, u, false));
    assert!(!m.invite(&s.config, &p, "!other", u, true));
    p.users.insert(u.into(), true);
    assert!(m.invite(&s.config, &p, "!other", u, true));
    p.admins.insert(u.into());
    p.blocked.insert(u.into());
    assert!(!m.invite(&s.config, &p, ROOM, u, true));
}
#[test]
fn privileged_commands_require_verified_device() {
    for t in [Trust::Plain, Trust::Unknown, Trust::Signed, Trust::Verified] {
        assert_eq!(t.allows(true, false), t == Trust::Verified);
        assert_eq!(t.allows(true, true), t == Trust::Verified);
        assert!(t.allows(false, false));
        assert_eq!(
            t.allows(false, true),
            matches!(t, Trust::Signed | Trust::Verified)
        );
    }
}
#[test]
fn room_grants_round_trip_and_help_discloses_providers() {
    let (s, _) = settings();
    let db = Store::open(":memory:").unwrap();
    let run = |cmd: &str| {
        commands::execute(
            &s,
            &db,
            OWNER,
            &[],
            config::command(cmd, true).unwrap(),
            &slopbot_core::commands::StatusContext {
                connection: "connected".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .text
    };
    for op in ["revoke", "grant"] {
        run(&format!("{op} room {ROOM}"));
        assert_eq!(
            db.policy(&s.config)
                .unwrap()
                .allowed(&s.config, "@u:host", Some(ROOM), &[]),
            op == "grant"
        );
    }
    assert_eq!(
        config::command("grant room #alias:host", true),
        Some(Command::Invalid)
    );
    assert!(run("grant room !other").contains("config"));
    let help = run("help");
    assert!(
        help.contains("E2EE")
            && help.contains(&s.config.source_url)
            && help.contains("`grant room <!room>`")
            && help.contains("\nOwner commands:\n- `personality`:")
    );
}
#[test]
fn triggers_and_fallbacks() {
    let addressed = |m: &Message| m.addressed(BOT, "!slopbot", false, false, false, None);
    for body in ["!slopbot help", "@slopbot:example.org: help"] {
        assert_eq!(addressed(&message(body)).as_deref(), Some("help"))
    }
    for body in ["!slopbot2", "@slopbot:example.org.evil", "ordinary"] {
        assert!(addressed(&message(body)).is_none())
    }
    let mut m = message("hi");
    assert!(m.addressed(BOT, "!", false, true, false, None).is_some());
    assert!(m.addressed(BOT, "!", false, false, true, None).is_some());
    m.raw["content"]["m.mentions"] = json!({"user_ids":[BOT]});
    assert!(addressed(&m).is_some());
    m.raw["content"]["m.mentions"] = json!({});
    m.raw["content"]["formatted_body"] =
        json!("<a href=\"https://matrix.to/#/%40slopbot%3Aexample.org\">bot</a>");
    assert!(addressed(&m).is_some());
    m.raw["sender"] = json!(BOT);
    assert!(addressed(&m).is_none());
}
#[test]
fn automated_messages_only_appear_in_history() {
    for marker in ["m.automated", "org.matrix.msc1767.automated"] {
        let mut m = message("!slopbot help");
        m.raw["content"][marker] = json!(true);
        assert!(m.historical());
        assert!(!m.regular());
        assert!(
            m.addressed(BOT, "!slopbot", true, true, true, None)
                .is_none()
        );
        m.raw["content"][marker] = json!(false);
        assert!(m.regular());
    }
}
#[test]
fn notices_edits_and_redactions_never_trigger() {
    let mut m = message("!slopbot hello");
    m.raw["content"]["msgtype"] = json!("m.notice");
    assert!(!m.regular());
    m.raw["content"]["msgtype"] = json!("m.text");
    m.raw["content"]["m.relates_to"] = json!({"rel_type":"m.replace","event_id":"$a"});
    assert!(!m.regular());
    assert_eq!(m.invalidates(), Some("$a"));
    m.raw["type"] = json!("m.room.redaction");
    m.raw["content"] = json!({"redacts":"$b"});
    assert!(!m.regular());
    assert_eq!(m.invalidates(), Some("$b"));
    m.raw["type"] = json!("m.reaction");
    assert!(!m.regular());
}
#[test]
fn real_thread_replies_are_distinct_from_fallbacks() {
    let mut m = message("> quoted\n\nreply");
    m.raw["content"]["m.relates_to"] = render::relation("$parent", Some("$root"));
    assert_eq!(m.thread(), Some("$root"));
    assert_eq!(m.parent(), Some("$parent"));
    assert_eq!(m.body(), "reply");
    m.raw["content"]["m.relates_to"]["is_falling_back"] = json!(true);
    assert!(m.parent().is_none());
}
#[test]
fn binding_claims_and_thread_roots_survive_restart() {
    let (_, mut m) = settings();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    assert!(State::open(&path, false).is_err());
    let db = State::open(&path, true).unwrap();
    assert!(State::open(&path, false).is_err());
    assert!(db.check(&m, "key").is_err());
    db.bind(&m, "key").unwrap();
    assert!(db.token().unwrap().is_none());
    assert!(!db.claim("$initial", 200, 100, true).unwrap());
    assert!(!db.claim("$initial", 200, 100, false).unwrap());
    assert!(!db.claim("$old", 99, 100, false).unwrap());
    assert!(db.claim("$paid", 101, 100, false).unwrap());
    db.joined(ROOM, 100, Some(OWNER)).unwrap();
    db.remember(ROOM, "$thread").unwrap();
    assert!(db.pending_join(ROOM).unwrap());
    db.advance("sync", &[ROOM]).unwrap();
    assert!(!db.pending_join(ROOM).unwrap());
    drop(db);
    let db = State::open(&path, false).unwrap();
    assert!(!db.claim("$paid", 101, 100, false).unwrap());
    assert_eq!(db.joined(ROOM, 300, None).unwrap(), 100);
    assert_eq!(db.token().unwrap().as_deref(), Some("sync"));
    assert!(db.known(ROOM, "$thread").unwrap());
    db.left(ROOM).unwrap();
    assert!(!db.known(ROOM, "$thread").unwrap());
    db.check(&m, "key").unwrap();
    assert!(db.check(&m, "wrong").is_err());
    m.device_id = "another".into();
    assert!(db.check(&m, "key").is_err());
}
#[test]
fn whoami_requires_exact_account_and_device() {
    let (_, m) = settings();
    assert!(identity::matches_identity(
        &m,
        &json!({"user_id":BOT,"device_id":"SLOPBOT"})
    ));
    for v in [
        json!({"user_id":BOT}),
        json!({"user_id":OWNER,"device_id":"SLOPBOT"}),
        json!({"user_id":BOT,"device_id":"other"}),
    ] {
        assert!(!identity::matches_identity(&m, &v))
    }
}
#[test]
fn markdown_escapes_raw_html_and_filters_links() {
    let h = render::html(
        "**ok** [link](https://example.org/) [a](javascript:alert) [b](data:text/plain,hi) <img src=x onerror=alert(1)> ![alt](https://bad.example)",
    );
    assert!(h.contains("<strong>ok</strong>") && h.contains("href=\"https://example.org/\""));
    for bad in ["javascript:", "data:", "<img", "https://bad.example"] {
        assert!(!h.contains(bad), "{h}")
    }
}
#[test]
fn streamed_edit_and_encrypted_split() {
    let rel = render::relation("$payer", Some("$root"));
    let text = "💬<&\"".repeat(14000);
    let parts = render::parts(&text, false, &rel, Some("$draft")).unwrap();
    assert!(parts.len() > 1);
    assert_eq!(parts[0]["m.relates_to"]["rel_type"], "m.replace");
    assert_eq!(parts[0]["m.new_content"]["m.mentions"], json!({}));
    assert_eq!(parts[1]["m.relates_to"], rel);
    for part in parts {
        assert!(serde_json::to_vec(&part).unwrap().len().div_ceil(3) * 4 + 16000 < 65536);
    }
}
#[test]
fn media_bounds() {
    let mut m =
        json!({"msgtype":"m.image","info":{"mimetype":"image/png","size":5242880,"w":8000,"h":10}});
    assert!(media::candidate(&m, 4));
    assert!(!media::candidate(&m, 0));
    for (k, v) in [
        ("size", json!(5242881)),
        ("w", json!(8001)),
        ("mimetype", json!("image/svg+xml")),
    ] {
        let mut bad = m.clone();
        bad["info"][k] = v;
        assert!(!media::candidate(&bad, 4));
    }
    m["msgtype"] = json!("m.file");
    assert!(!media::candidate(&m, 4));
    let mut bytes = vec![0; 4];
    assert!(media::append(&mut bytes, &[1, 2], 5).is_err());
    assert_eq!(bytes.len(), 4);
}
#[test]
fn encrypted_media_checks_integrity() {
    let data = b"test attachment";
    let mut input = data.as_slice();
    let mut enc = matrix_sdk_crypto::AttachmentEncryptor::new(&mut input);
    let mut bytes = vec![];
    enc.read_to_end(&mut bytes).unwrap();
    let info = enc.finish();
    let file = EncryptedFile::new(
        "mxc://example.org/media".into(),
        info.encryption_info,
        info.hashes,
    );
    assert_eq!(media::decrypt(bytes.clone(), file.clone()).unwrap(), data);
    bytes[0] ^= 1;
    assert!(media::decrypt(bytes, file).is_err());
}
#[tokio::test]
async fn wrong_store_passphrase_fails() {
    let dir = tempfile::tempdir().unwrap();
    drop(
        matrix_sdk::SqliteCryptoStore::open(dir.path(), Some("test passphrase"))
            .await
            .unwrap(),
    );
    let error = identity::open_store(dir.path(), "wrong")
        .await
        .err()
        .unwrap();
    assert_eq!(
        slopbot_core::startup_error(&error),
        std::process::ExitCode::from(78)
    );
}

// Exercise the SDK's real /sync decoder and room state against a local fixture.
// No provider or live homeserver participates.
#[tokio::test]
async fn classic_sync_suppresses_history_and_updates_empty_heartbeat() -> anyhow::Result<()> {
    use matrix_sdk::{
        Client, SessionMeta, SessionTokens, authentication::matrix::MatrixSession,
        ruma::api::MatrixVersion,
    };
    use slopbot_core::{engine::Engine, now, provider::Providers};
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        task::JoinSet,
        time::timeout,
    };
    let (mut s, m) = settings();
    let dir = tempfile::tempdir()?;
    let db = State::open(&dir.path().join("state.db"), true)?;
    db.bind(&m, "public")?;
    let heartbeat = dir.path().join("heartbeat");
    s.heartbeat = heartbeat.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let check = heartbeat.clone();
    let (done, mut rx) = tokio::sync::mpsc::channel(1);
    let server = tokio::spawn(async move {
        let mut n = 0;
        loop {
            let (mut io, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 65536];
            let len = io.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..len]);
            let line = request.lines().next().unwrap_or_default();
            let mut status = "200 OK";
            let body = if line.contains("/state/m.room.encryption") {
                status="404 Not Found";
                json!({"errcode":"M_NOT_FOUND","error":"unencrypted"})
            }else if line.contains("/v3/sync?") {
                n += 1;
                if n == 1 {
                    let member = |user: &str, id: &str| json!({
                        "type":"m.room.member","sender":user,"event_id":id,
                        "origin_server_ts":now(),"state_key":user,"content":{"membership":"join"}
                    });
                    let mut old = message("!slopbot help").raw;
                    old["origin_server_ts"] = json!(now());
                    json!({"next_batch":"a","rooms":{"join":{(ROOM):{
                        "state":{"events":[member(BOT,"$bot"),member(OWNER,"$owner"),member("@third:example.org","$third")]},
                        "timeline":{"events":[old]}
                    }}}})
                } else if n == 2 {
                    assert!(line.contains("since=a") && line.contains("filter=") && line.contains("timeline"));
                    std::fs::remove_file(&check).unwrap();
                    let chatter=(0..80).map(|i|{
                        let mut msg=message("ordinary chatter").raw;
                        msg["origin_server_ts"]=json!(now());
                        msg["event_id"]=json!(format!("$chatter{i}"));
                        msg
                    }).collect::<Vec<_>>();
                    json!({"next_batch":"b","rooms":{"join":{(ROOM):{"timeline":{"limited":true,"prev_batch":"page","events":chatter}}}}})
                } else {
                    assert!(line.contains("since=b"));
                    done.send(()).await.unwrap();
                    continue;
                }
            }else if line.contains("/members"){
                let joined=[BOT,OWNER,"@third:example.org"].map(|user|json!({"type":"m.room.member","sender":user,"event_id":format!("$member{user}"),"origin_server_ts":now(),"state_key":user,"content":{"membership":"join"}}));
                json!({"chunk":joined})
            } else if line.contains("/messages?"){
                assert!(line.contains("from=page")&&line.contains("to=a"));
                json!({"start":"page","end":"a","chunk":[]})
            } else if line.contains("/keys/upload") {
                json!({"one_time_key_counts":{"signed_curve25519":50}})
            } else if line.contains("/keys/query") {
                json!({"device_keys":{}})
            } else if line.contains("/versions") {
                json!({"versions":["v1.13"]})
            } else {
                json!({})
            }.to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = io.write_all(response.as_bytes()).await;
        }
    });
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
    let mut app = Arc::new(app::App {
        engine: Engine::new(s, Store::open(":memory:")?, providers),
        config: m,
        db: Mutex::new(db),
        sends: Default::default(),
        client,
    });
    let mut tasks = JoinSet::new();
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            r = app.clone().run(&mut tasks) => panic!("unexpected exit {r:?}"),
            _ = rx.recv() => {}
        }
    })
    .await?;

    assert!(heartbeat.exists());
    assert_eq!(app.db.lock().unwrap().token()?.as_deref(), Some("b"));
    assert!(tasks.is_empty());
    let room = app
        .client
        .get_room(&matrix_sdk::ruma::RoomId::parse(ROOM)?)
        .unwrap();
    let mut cmd = message("!slopbot help");
    cmd.trust = Trust::Plain;
    cmd.raw["event_id"] = json!("$new");
    cmd.raw["origin_server_ts"] = json!(now());
    let job = app.prepare(&room, cmd.clone(), 0).await?.unwrap();
    assert!(job.immediate());
    drop(job);
    cmd.raw["event_id"] = json!("$other");
    cmd.raw["content"]["body"] = json!("!slopbot hello there");
    assert!(
        !app.prepare(&room, cmd.clone(), 0)
            .await?
            .unwrap()
            .immediate()
    );
    cmd.raw["sender"] = json!("@unknown:example.org");
    assert!(!app.allowed(&room, cmd.sender(), false).await?);
    Arc::get_mut(&mut app).unwrap().config.rooms.clear();
    app.db.lock().unwrap().joined(ROOM, now(), Some(OWNER))?;
    assert!(app.retain_room(&room).await?);
    assert!(!app.direct(&room, OWNER).await?);
    assert!(!app.allowed(&room, OWNER, true).await?);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());

    assert!(
        app.client
            .get_room(&matrix_sdk::ruma::RoomId::parse(ROOM)?)
            .is_some()
    );
    Ok(())
}

#[test]
fn pills_and_display_names_parse_operator_commands() {
    for body in [
        "SlopBot: block user @u:host",
        "@SlopBot, block user @u:host",
        "SlopBot block user @u:host",
        "[SlopBot](https://matrix.to/#/@slopbot:example.org) block user @u:host",
        "[SlopBot](https://matrix.to/#/@slopbot:example.org?via=example.org)! block user @u:host",
        "[@slopbot:example.org](https://matrix.to/#/%40slopbot%3Aexample.org): block user @u:host",
    ] {
        let mut m = message(body);
        for formatted in [true, false] {
            if formatted {
                m.raw["content"]["formatted_body"] = json!(
                    "<a href=\"https://matrix.to/#/%40slopbot%3Aexample.org\">SlopBot</a>: block user @u:host"
                );
            } else {
                m.raw["content"]["formatted_body"] = json!("");
                m.raw["content"]["m.mentions"] = json!({"user_ids":[BOT]});
            }
            let body = m
                .addressed(
                    BOT,
                    "!",
                    false,
                    false,
                    false,
                    (!formatted).then_some("SlopBot"),
                )
                .unwrap();
            assert_eq!(
                config::command(&body, true),
                Some(Command::Change(
                    "block".into(),
                    "user".into(),
                    "@u:host".into()
                ))
            );
        }
    }
}
#[test]
fn markdown_mention_must_target_the_bot() {
    let m = message("[SlopBot](https://matrix.to/#/@other:example.org) block user @u:host");
    assert!(
        m.addressed(BOT, "!slopbot", false, false, false, None)
            .is_none()
    );
    assert_eq!(
        m.addressed(BOT, "!slopbot", true, false, false, None)
            .unwrap(),
        m.body()
    );
}
#[test]
fn edit_author_and_plain_body_and_echo() {
    let original = message("before");
    let mut edit = message("* after");
    edit.raw["content"]["m.relates_to"] = json!({"rel_type":"m.replace","event_id":"$id"});
    edit.raw["content"]["m.new_content"] = json!({"body":"Vec<String>"});
    assert_eq!(
        crate::history::replacement(&original, &edit, false, false, 0),
        Some("Vec<String>")
    );
    edit.raw["origin_server_ts"] = json!(101);
    assert!(crate::history::replacement(&original, &edit, false, false, 100).is_none());
    assert_eq!(
        crate::history::replacement(&original, &edit, false, false, 101),
        Some("Vec<String>")
    );
    edit.raw["origin_server_ts"] = json!(0);
    assert_eq!(edit.invalidation(BOT), Some("$id"));
    edit.raw["sender"] = json!(BOT);
    assert!(edit.invalidation(BOT).is_none());
    assert!(crate::history::replacement(&original, &edit, false, false, 0).is_none());
}
#[test]
fn thread_window_keeps_payer_and_excludes_future_posts() {
    let mut history = vec![];
    for n in (0..120).rev() {
        let mut m = message("text");
        m.raw["event_id"] = json!(format!("$event{n}"));
        m.raw["content"]["m.relates_to"] = render::relation("$parent", Some("$root"));
        history.push(m);
    }
    let payer = history[4].clone();
    let window = crate::history::window(&payer, "$root", BOT, history, 50);
    assert_eq!(window.len(), 50);
    assert_eq!(window[0].id(), "$event115");
    assert_eq!(window[49].id(), "$event66");
}
#[test]
fn pending_init_resumes_only_matching_device_and_binding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let (_, mut m) = settings();
    let db = State::open(&path, true).unwrap();
    assert!(db.initializing(&m).unwrap());
    db.pin("public").unwrap();
    drop(db);
    let daemon = State::open(&path, false).unwrap();
    assert!(daemon.check(&m, "public").is_err());
    drop(daemon);
    let db = State::open(&path, true).unwrap();
    assert!(db.initializing(&m).unwrap());
    assert!(db.pin("other").is_err());
    m.device_id.push('x');
    assert!(db.initializing(&m).is_err());
    m.device_id.pop();
    db.pin("public").unwrap();
    db.bind(&m, "public").unwrap();
    assert!(!db.initializing(&m).unwrap());
    db.check(&m, "public").unwrap();
}
#[test]
fn claims_prune_only_expired_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = State::open(&path, true).unwrap();
    for id in ["$old", "$new"] {
        assert!(db.claim(id, 1, 0, false).unwrap());
    }
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE claims SET claimed_at=0 WHERE event='$old'", [])
        .unwrap();
    assert_eq!(db.prune().unwrap(), 1);
    assert!(!db.claim("$new", 1, 0, false).unwrap());
}
#[test]
fn matrix_config_errors_name_the_field() {
    for (from, to, key) in [
        ("3000", "0", "matrix.edit_interval_ms"),
        ("stream =", "typo =", "matrix.typo: unknown field"),
        (OWNER, "no", "matrix.owner"),
    ] {
        let err = config::parse(&EXAMPLE.replace(from, to), Path::new("."))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains(key), "{err}");
    }
}
#[test]
fn tables_and_list_start() {
    let html = render::html("|x|y|\n|---|---|\n|a|b|\n\n12. more");
    assert!(
        html.contains("<th>x</th>")
            && html.contains("<td>a</td>")
            && html.contains("<ol start=\"12\">"),
        "{html}"
    );
}
#[tokio::test]
async fn stream_timer_and_auto_thread_rules() {
    use crate::reply::{auto_thread, compose, stream_thread};
    assert!(!auto_thread(true, 3, "long"));
    assert!(!auto_thread(
        false,
        3,
        "yes\n\n**Sources**\n1. [long](<https://example.org/>)"
    ));
    assert!(auto_thread(false, 3, "long"));
    assert!(!auto_thread(false, 0, "long"));
    assert_eq!(compose("", ""), "");
    assert_eq!(compose("", "🔎 searching: test"), "*🔎 searching: test*");
    assert_eq!(compose("answer", ""), "answer");
    assert_eq!(
        compose("answer", "📄 reading: example.org"),
        "answer\n\n*📄 reading: example.org*"
    );
    assert_eq!(
        stream_thread(Some("$root"), "$q", 500, "", ""),
        Some(Some("$root".into()))
    );
    assert_eq!(stream_thread(None, "$q", 0, "hi", ""), Some(None));
    assert_eq!(stream_thread(None, "$q", 500, "hi", ""), None);
    assert_eq!(
        stream_thread(None, "$q", 500, "", "🔎 searching: test"),
        Some(Some("$q".into()))
    );
    assert_eq!(
        stream_thread(None, "$q", 3, "long", ""),
        Some(Some("$q".into()))
    );
}
#[allow(dead_code)]
#[path = "../../../tests/http.rs"]
mod http;
#[tokio::test]
async fn whoami_retries_outage_but_rejects_wrong_identity() {
    let (_, mut m) = settings();
    let (url, job) = http::serve(vec![
        (503, "{}".into()),
        (
            200,
            json!({"user_id":m.user_id,"device_id":m.device_id}).to_string(),
        ),
        (200, "{}".into()),
    ])
    .await;
    m.homeserver_url = url;
    let h = slopbot_core::http().unwrap();
    identity::whoami(&h, &m, "test").await.unwrap();
    assert!(
        identity::whoami(&h, &m, "test")
            .await
            .unwrap_err()
            .is::<slopbot_core::Permanent>()
    );
    assert_eq!(job.await.unwrap().len(), 3);
}

#[test]
fn sender_integrity_and_encryption_are_mandatory() {
    use matrix_sdk::deserialized_responses::{VerificationLevel, VerificationState};
    for level in [
        VerificationLevel::MismatchedSender,
        VerificationLevel::VerificationViolation,
    ] {
        let trust = Trust::from_device(true, true, &VerificationState::Unverified(level));
        assert_eq!(trust, Trust::Rejected);
        let mut original = message("original");
        original.trust = Trust::Verified;
        let mut edit = message("changed");
        edit.trust = trust;
        edit.raw["content"]["m.relates_to"] = json!({"rel_type":"m.replace","event_id":"$id"});
        edit.raw["content"]["m.new_content"] = json!({"body":"changed"});
        for strict in [true, false] {
            assert!(!trust.permits(false, strict, true));
            assert!(crate::history::replacement(&original, &edit, strict, true, 0).is_none());
        }
    }
    assert_eq!(
        Trust::from_device(false, true, &VerificationState::Verified),
        Trust::Rejected
    );
    assert_eq!(
        Trust::from_device(true, false, &VerificationState::Verified),
        Trust::Rejected
    );
    assert!(Trust::Unknown.permits(false, false, true));
    assert!(!Trust::Verified.permits(true, false, false));
    assert!(Trust::Verified.permits(true, false, true));
    assert!(!Trust::Plain.permits(false, false, true));
}
#[test]
fn leave_invalidates_generation_and_old_threads_are_pruned() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let db = State::open(&path, true).unwrap();
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    db.joined(ROOM, 5, None).unwrap();
    let first = db.generation(ROOM).unwrap().unwrap();
    assert!(db.bind_peer(ROOM, OWNER).unwrap());
    assert!(!db.bind_peer(ROOM, "@third:host").unwrap());
    db.left(ROOM).unwrap();
    db.joined(ROOM, 5, None).unwrap();
    assert_ne!(db.generation(ROOM).unwrap(), Some(first));
    assert!(
        !db.claim("$future", slopbot_core::now() + 400_000, 0, false)
            .unwrap()
    );
    db.remember(ROOM, "$stale").unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE threads SET active=0", [])
        .unwrap();
    db.prune().unwrap();
    assert!(!db.known(ROOM, "$stale").unwrap());
}
#[test]
fn unsplittable_relation_returns_error() {
    assert!(render::parts("abc", false, &json!({"data":"x".repeat(65536)}), None).is_err());
}
