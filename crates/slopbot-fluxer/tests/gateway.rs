// SPDX-License-Identifier: AGPL-3.0-or-later

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{
    accept_async,
    tungstenite::{
        Message,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};
#[path = "../../../tests/http.rs"]
mod http;
fn binary() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_slopbot-fluxer"));
    c.env_clear();
    c
}
#[test]
fn startup_and_health_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("heartbeat");
    assert_eq!(
        binary()
            .env("SLOPBOT_CONFIG", &path)
            .output()
            .unwrap()
            .status
            .code(),
        Some(70)
    );
    fs::write(&path, "").unwrap();
    for (age, expected) in [("120", 0), ("invalid", 1), ("0", 1)] {
        assert_eq!(
            binary()
                .arg("--healthcheck")
                .env("SLOPBOT_HEARTBEAT_FILE", &path)
                .env("SLOPBOT_HEARTBEAT_MAX_AGE", age)
                .output()
                .unwrap()
                .status
                .code(),
            Some(expected)
        );
    }
    let file = fs::File::open(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(125))
        .unwrap();
    assert_eq!(
        binary()
            .arg("--healthcheck")
            .env("SLOPBOT_HEARTBEAT_FILE", &path)
            .output()
            .unwrap()
            .status
            .code(),
        Some(1)
    );
}
#[tokio::test]
async fn gateway_resume_heartbeat_command_and_invalid_session() {
    timeout(Duration::from_secs(15), gateway()).await.unwrap();
}
async fn gateway() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (base, http) = http::serve(vec![(200, "{}".into()), (200, r#"{"id":"7"}"#.into())]).await;
    let cfg = dir.path().join("config");
    let token = dir.path().join("token");
    fs::write(&token, "Bot 1501314428688990555.test-only  \n").unwrap();
    fs::write(&cfg,format!("owner_id='1501314428688990000'\ndata_dir='{}'\napi_url='{base}'\ngateway_url='ws://{}'\n[access]\nguilds_leave_unlisted=false\n[presence]\ncustom_status='test'",dir.path().display(),listener.local_addr().unwrap())).unwrap();
    let mut child = binary()
        .env("SLOPBOT_CONFIG", cfg)
        .env("FLUXER_BOT_TOKEN_FILE", token)
        .env("ANTHROPIC_API_KEY", "fake")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ready: Value = serde_json::from_str(include_str!("fixtures/ready.json")).unwrap();
    let dm: Value = serde_json::from_str(include_str!("fixtures/message-dm.json")).unwrap();
    for i in 0..3 {
        let mut socket = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        macro_rules! send {
            ($v:expr) => {
                socket
                    .send(Message::Text($v.to_string().into()))
                    .await
                    .unwrap()
            };
        }
        macro_rules! recv {
            () => {
                serde_json::from_str::<Value>(
                    socket.next().await.unwrap().unwrap().to_text().unwrap(),
                )
                .unwrap()
            };
        }
        send!(json!({"op":10,"d":{"heartbeat_interval":2000}}));
        let auth = recv!();
        assert_eq!(auth["d"]["token"], "1501314428688990555.test-only");
        if i == 1 {
            assert_eq!(auth["op"], 6);
            assert_eq!(auth["d"]["seq"], 43);
            assert_eq!(auth["d"]["session_id"], ready["session_id"]);
            send!(json!({"op":0,"s":44,"t":"MESSAGE_CREATE","d":dm}));
            send!(json!({"op":0,"s":45,"t":"RESUMED","d":{}}));
            assert_eq!(recv!()["op"], 3);
            send!(json!({"op":9,"d":false}));
            continue;
        }
        assert_eq!(auth["op"], 2);
        assert_eq!(auth["d"]["presence"]["custom_status"]["text"], "test");
        if i == 2 {
            socket
                .send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Library(4004),
                    reason: "".into(),
                })))
                .await
                .unwrap();
            break;
        }
        send!(json!({"op":0,"t":"READY","s":42,"d":ready}));
        assert_eq!(recv!()["op"], 3);
        // A populated community can exceed 1 MiB in a single frame.
        let thread = json!({"id":"10","name":"a".repeat(1000),"type":11,"parent_id":"8"});
        send!(json!({"op":0,"t":"GUILD_CREATE","s":43,"d":{"id":"7","threads":vec![thread;1200]}}));
        send!(json!({"op":1,"d":null}));
        assert_eq!(recv!(), json!({"op":1,"d":43}));
        send!(json!({"op":11,"d":null}));
        send!(json!({"op":7,"d":null}));
    }
    let requests = http.await.unwrap();
    assert!(requests[0].starts_with("GET /v1/users/@me"));
    assert!(
        http::body(&requests[1])["content"]
            .as_str()
            .unwrap()
            .contains("Your usage today:")
    );
    assert!(dir.path().join("heartbeat").exists());
    for _ in 0..100 {
        if child.try_wait().unwrap().is_some() {
            let result = child.wait_with_output().unwrap();
            assert_eq!(result.status.code(), Some(78));
            assert!(!String::from_utf8_lossy(&result.stdout).contains("test-only"));
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    child.kill().unwrap();
    panic!("process did not stop")
}
