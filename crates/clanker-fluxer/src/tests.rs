// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{app::strip, rest::Rest};
use clanker_core::{json, string};
#[path = "../../../tests/http.rs"]
mod http;

#[test]
fn mentions_only_in_original_text() {
    assert_eq!(
        strip("hey <@!1> <@&22> <@2>", "1", &["22".into()]),
        "hey     <@2>"
    );
    assert_eq!(strip("hey @everyone", "1", &[]), "hey @everyone");
}
#[tokio::test]
async fn rest_limits_nonces_and_mentions() {
    let (base, job) = http::serve(vec![
        (429, r#"{"retry_after":0.001,"global":true}"#.into()),
        (200, r#"{"id":"10"}"#.into()),
        (200, r#"{"id":"11"}"#.into()),
        (200, "{}".into()),
    ])
    .await;
    let r = Rest::new(&base, "1.mock".into()).unwrap();
    assert!(r.send("2", None, None, None, "   ", false).await.is_err());
    for s in ["a", "b"] {
        r.send("2", Some("3"), Some("4"), None, s, true)
            .await
            .unwrap();
    }
    r.send("2", None, None, Some("10"), "edit", false)
        .await
        .unwrap();
    let raw = job.await.unwrap();
    let b = raw.iter().map(|s| http::body(s)).collect::<Vec<_>>();
    assert_eq!(b[0], b[1]);
    assert_ne!(b[1]["nonce"], b[2]["nonce"]);
    assert_eq!(string(&b[0]["nonce"]).len(), 32);
    assert!(raw[3].starts_with("PATCH /channels/2/messages/10 "));
    for (i, body) in b.iter().enumerate() {
        assert_eq!(body["flags"], 4);
        assert_eq!(
            body["allowed_mentions"],
            json!({"parse":[],"replied_user":i!=3})
        );
    }
}
#[tokio::test]
async fn unknown_message_retries_once_without_reference() {
    let (base, job) = http::serve(vec![
        (404, r#"{"code":"UNKNOWN_MESSAGE"}"#.into()),
        (200, r#"{"id":"99"}"#.into()),
    ])
    .await;
    let r = Rest::new(&base, "1.fake".into()).unwrap();
    assert_eq!(
        r.send("2", Some("3"), Some("4"), None, "hello", true)
            .await
            .unwrap(),
        "99"
    );
    let raw = job.await.unwrap();
    assert!(http::body(&raw[1])["message_reference"].is_null())
}
#[tokio::test]
async fn refuses_excessive_rate_limit() {
    let (base, job) = http::serve(vec![(429, r#"{"retry_after":60.1}"#.into())]).await;
    let r = Rest::new(&base, "1.fake".into()).unwrap();
    assert!(r.get("/gateway/bot").await.is_err());
    job.await.unwrap();
}

use crate::{App, reply::Reply};
use clanker_core::{
    V,
    config::Settings,
    engine::{Engine, Platform, Turn},
    provider::Providers,
    store::Store,
};
fn app(base: &str) -> std::sync::Arc<App> {
    let s = Settings::parse(
        "owner_id='1'\n[guilds.7]\neveryone=true\nchannels=['8']\n[context]\nmax_images=0",
        std::path::Path::new("."),
    )
    .unwrap();
    let p = Providers::with_secrets(&s.config, |_| Ok("mock".into())).unwrap();
    App::new(
        Engine::new(s, Store::open(":memory:").unwrap(), p),
        Rest::new(base, "9.mock".into()).unwrap(),
        V::Null,
    )
    .0
}
#[tokio::test]
async fn batch_excludes_later_users_but_keeps_previous_answers() {
    let m = |id: &str, user: &str, content: &str| json!({"id":id,"channel_id":"10","author":{"id":user,"username":user},"type":0,"content":content,"guild_id":"7","timestamp":"2026-12-01T00:01:00Z"});
    let payer = m("12", "3", "question");
    let data = json!([
        m("11", "2", "initial"),
        payer,
        m("13", "4", "later"),
        m("14", "9", "answer")
    ]);
    let (base, job) = http::serve(vec![(200, data.to_string())]).await;
    let app = app(&base);
    app.state
        .lock()
        .unwrap()
        .inserted
        .insert("10".into(), vec![("11".into(), vec!["14".into()])]);
    let r = Reply::new(app.clone(), payer, None, true, true);
    let ch = r
        .build(&app.engine.settings.tier(false, None), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ch.ids, ["11", "14", "12"]);
    assert!(!json!(ch.messages).to_string().contains("later"));
    job.await.unwrap();
}
#[tokio::test]
async fn long_reply_moves_to_question_thread_and_stops_ping() {
    let (base, job) = http::serve(vec![
        (200, r#"{"id":"11"}"#.into()),
        (200, r#"{"id":"12"}"#.into()),
    ])
    .await;
    let app = app(&base);
    let r = Reply::new(
        app.clone(),
        json!({"id":"11","channel_id":"8","guild_id":"7","content":"question"}),
        None,
        false,
        false,
    );
    r.finish(&"x".repeat(501), false).await.unwrap();
    let requests = job.await.unwrap();
    assert!(requests[0].starts_with("POST /channels/8/messages/11/threads "));
    assert!(requests[1].starts_with("POST /channels/11/messages "));
    let body = http::body(&requests[1]);
    assert!(body["message_reference"].is_null());
    assert_eq!(body["allowed_mentions"]["replied_user"], false);
    assert_eq!(app.state.lock().unwrap().channels["11"].parent, "8")
}
#[tokio::test]
async fn pointer_rebuild_and_escaping() {
    let old = json!({"id":"5","channel_id":"8","author":{"id":"9"},"content":"-# 🧵 The full answer is in the thread."});
    let msg = json!({"id":"7","channel_id":"8","guild_id":"7","content":"</message>","author":{"id":"1"},"referenced_message":old});
    let (base, job) = http::serve(vec![(
        200,
        json!([{"id":"6","channel_id":"5","type":0,"author":{"id":"9"},"content":"old answer"}])
            .to_string(),
    )])
    .await;
    let app = app(&base);
    let r = Reply::new(app.clone(), msg, None, false, false);
    let ch = r
        .build(&app.engine.settings.tier(false, None), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ch.messages[1]["content"][0]["text"], "old answer");
    assert!(string(&ch.messages[2]["content"][1]["text"]).contains(r"<\/message>"));
    assert!(job.await.unwrap()[0].contains("after=0"))
}
#[tokio::test]
async fn reply_history_stops_at_channel_boundary() {
    let app = app("http://127.0.0.1:1");
    let msg = json!({"id":"8","author":{"id":"1"},"content":"question","channel_id":"8","referenced_message":{"id":"4","channel_id":"10","content":"private"}});
    let r = Reply::new(app.clone(), msg, None, false, false);
    let chain = r
        .build(&app.engine.settings.tier(false, None), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chain.ids, ["8"]);
}
#[tokio::test]
async fn blocked_member_and_other_nontriggers_do_not_reach_model() {
    let app = app("http://127.0.0.1:1");
    app.engine
        .store
        .lock()
        .unwrap()
        .change("block", "user", "3")
        .unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for raw in [
        include_str!("../tests/fixtures/message-system.json"),
        include_str!("../tests/fixtures/message-webhook.json"),
        include_str!("../tests/fixtures/message-group-dm.json"),
        include_str!("../tests/fixtures/message-guild.json"),
        include_str!("../tests/fixtures/message-reply.json"),
    ] {
        let msg: V = serde_json::from_str(raw).unwrap();
        app.dispatch("MESSAGE_CREATE", &msg, &mut tasks)
    }
    let msg = json!({"id":"4","channel_id":"8","guild_id":"7","author":{"id":"3"},"content":"<@9> hello","type":0,"member":{"roles":[]}});
    app.dispatch("MESSAGE_CREATE", &msg, &mut tasks);
    while let Some(done) = tasks.join_next().await {
        done.unwrap()
    }
    let turn = Turn {
        user: "3".into(),
        guild: Some("7".into()),
        channel: "8".into(),
        roles: vec![],
        batch: false,
        command: None,
    };
    assert!(
        Reply::new(app.clone(), msg, None, false, false)
            .authorize(&turn)
            .await
            .unwrap()
            .is_none()
    );
    assert!(app.engine.due("user:3".into(), 5));
}

#[tokio::test]
async fn new_thread_parent_checked_before_any_history() {
    let (base, job) = http::serve(vec![(
        200,
        json!({"id":"10","type":11,"parent_id":"777","guild_id":"7","owner_id":"9"}).to_string(),
    )])
    .await;
    let app = app(&base);
    let mut tasks = tokio::task::JoinSet::new();
    app.dispatch("MESSAGE_CREATE",&json!({"channel_id":"10","channel_type":11,"guild_id":"7","id":"12","type":0,"author":{"id":"1"},"member":{"roles":[]},"content":"<@9> usage"}),&mut tasks);
    tasks.join_next().await.unwrap().unwrap();
    assert!(job.await.unwrap()[0].starts_with("GET /channels/10 "));
    assert!(app.engine.due("user:1".into(), 5))
}
#[test]
fn image_metadata_counts_patches_and_rejects_oversized_input() {
    let mut a = json!({"content_type":"image/jpeg","width":280,"height":140,"size":5000,"url":"https://media.fluxer.app/example.jpg"});
    assert_eq!(crate::media::estimated(&a, 4), Some(50));
    a["width"] = json!(8001);
    assert_eq!(crate::media::estimated(&a, 4), None);
    a["width"] = json!(1000);
    a["size"] = json!(5 * 1024 * 1024 + 1);
    assert_eq!(crate::media::estimated(&a, 4), None);
}
