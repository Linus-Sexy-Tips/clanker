// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{
    app, config,
    event::{Message, Trust},
    identity, media, render,
    state::State,
};
use clanker_core::{
    commands::{self, Command},
    json,
    store::Store,
};
use matrix_sdk::ruma::{
    RoomVersionId, UserId,
    events::room::{
        EncryptedFile,
        power_levels::{RoomPowerLevels, RoomPowerLevelsSource},
    },
};
use std::{io::Read, path::Path};
const EXAMPLE: &str = include_str!("../../../clanker-matrix.example.toml");
const BOT: &str = "@clanker:example.org";
const OWNER: &str = "@owner:example.org";
const ROOM: &str = "!opaqueid";
fn settings() -> (clanker_core::config::Settings, config::Matrix) {
    config::parse(
        &format!("{EXAMPLE}\n[matrix.rooms.'!opaqueid']\neveryone=true"),
        Path::new("."),
    )
    .unwrap()
}
fn message(body: &str) -> Message {
    Message {
        raw: json!({"type":"m.room.message","event_id":"$id","sender":OWNER,"content":{"msgtype":"m.text","body":body}}),
        trust: Trust::Unknown,
    }
}
#[test]
fn example_and_defaults() {
    let (s, m) = settings();
    assert!(!m.e2ee.strict_verification && !m.e2ee.key_backup && !m.read_receipts);
    assert!(m.stream && m.edit_interval_ms == 3000 && s.config.limits.enabled);
    assert!(s.base.contains("Matrix"));
}
#[test]
fn invalid_config() {
    for (from, to) in [
        ("https:", "http:"),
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
            "ok",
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
        help.contains("E2EE") && help.contains(&s.config.source_url) && help.contains("user|room")
    );
}
#[test]
fn triggers_and_fallbacks() {
    let addressed = |m: &Message| m.addressed(BOT, "!clanker", false, false, false);
    for body in ["!clanker help", "@clanker:example.org: help"] {
        assert_eq!(addressed(&message(body)).as_deref(), Some("help"))
    }
    for body in ["!clanker2", "@clanker:example.org.evil", "ordinary"] {
        assert!(addressed(&message(body)).is_none())
    }
    let mut m = message("hi");
    assert!(m.addressed(BOT, "!", false, true, false).is_some());
    assert!(m.addressed(BOT, "!", false, false, true).is_some());
    m.raw["content"]["m.mentions"] = json!({"user_ids":[BOT]});
    assert!(addressed(&m).is_some());
    m.raw["content"]["m.mentions"] = json!({});
    m.raw["content"]["formatted_body"] =
        json!("<a href=\"https://matrix.to/#/%40clanker%3Aexample.org\">bot</a>");
    assert!(addressed(&m).is_some());
    m.raw["sender"] = json!(BOT);
    assert!(addressed(&m).is_none());
}
#[test]
fn notices_edits_and_redactions_never_trigger() {
    let mut m = message("!clanker hello");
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
    db.advance("sync").unwrap();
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
        &json!({"user_id":BOT,"device_id":"CLANKER"})
    ));
    for v in [
        json!({"user_id":BOT}),
        json!({"user_id":OWNER,"device_id":"CLANKER"}),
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
    let parts = render::parts(&text, false, &rel, Some("$draft"));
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
    assert!(
        matrix_sdk::SqliteCryptoStore::open(dir.path(), Some("wrong"))
            .await
            .is_err()
    );
}

// Exercise the SDK's real /sync decoder and room state against a local fixture.
// No provider or live homeserver participates.
#[tokio::test]
async fn classic_sync_suppresses_history_and_updates_empty_heartbeat() -> anyhow::Result<()> {
    use clanker_core::{engine::Engine, now, provider::Providers};
    use matrix_sdk::{
        Client, SessionMeta, SessionTokens, authentication::matrix::MatrixSession,
        ruma::api::MatrixVersion,
    };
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
            let body = if line.contains("/v3/sync?") {
                n += 1;
                if n == 1 {
                    let member = |user: &str, id: &str| json!({
                        "type":"m.room.member","sender":user,"event_id":id,
                        "origin_server_ts":now(),"state_key":user,"content":{"membership":"join"}
                    });
                    let mut old = message("!clanker help").raw;
                    old["origin_server_ts"] = json!(now());
                    json!({"next_batch":"a","rooms":{"join":{(ROOM):{
                        "state":{"events":[member(BOT,"$bot"),member(OWNER,"$owner")]},
                        "timeline":{"events":[old]}
                    }}}})
                } else if n == 2 {
                    assert!(line.contains("since=a"));
                    std::fs::remove_file(&check).unwrap();
                    json!({"next_batch":"b"})
                } else {
                    assert!(line.contains("since=b"));
                    done.send(()).await.unwrap();
                    break;
                }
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
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
                device_id: "CLANKER".into(),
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
    server.await?;

    assert!(heartbeat.exists());
    assert_eq!(app.db.lock().unwrap().token()?.as_deref(), Some("b"));
    assert!(tasks.is_empty());
    assert!(
        app.client
            .get_room(&matrix_sdk::ruma::RoomId::parse(ROOM)?)
            .is_some()
    );
    Ok(())
}
