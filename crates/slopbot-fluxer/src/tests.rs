// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{app::strip, rest::Rest};
use slopbot_core::{json, string};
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
    assert!(raw[3].starts_with("PATCH /v1/channels/2/messages/10 "));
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
use slopbot_core::{
    V,
    config::Settings,
    engine::{Engine, Platform, Turn},
    provider::Providers,
    store::Store,
};
fn app(base: &str) -> std::sync::Arc<App> {
    let s = Settings::parse(
        "owner_id='1'\n[dms]\ngroups=false\n[guilds.7]\neveryone=true\nchannels=['8']\n[context]\nmax_images=0",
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
    let (base, job) = http::serve(vec![(200, data.to_string()), member()]).await;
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
async fn deleted_thread_question_is_distinct_from_history_failure() {
    let (base, requests) = http::serve(vec![(200, "[]".into()), (403, "{}".into())]).await;
    let app = app(&base);
    let msg = json!({"id":"12","channel_id":"10","author":{"id":"3"},"type":0,"content":"oops"});
    let reply = Reply::new(app.clone(), msg, None, true, true);
    let tier = app.engine.settings.tier(false, None);
    let missing = reply.build(&tier, true).await.err().unwrap();
    assert!(missing.is::<slopbot_core::QuestionGone>());
    let denied = reply.build(&tier, true).await.err().unwrap();
    assert!(denied.is::<crate::rest::Error>());
    requests.await.unwrap();
}

#[tokio::test]
async fn preview_before_thread_followup_keeps_extended_replay() {
    let question = json!({"id":"13","guild_id":"7","channel_id":"10","author":{"id":"3"},"type":0,"content":"https://example.org"});
    let answer =
        json!({"id":"12","channel_id":"10","author":{"id":"9"},"type":0,"content":"answer"});
    let (base, requests) = http::serve(vec![
        (200, json!([question, answer]).to_string()),
        (200, json!({"roles":[]}).to_string()),
    ])
    .await;
    let app = app(&base);
    let tier = app.engine.settings.tier(false, None);
    let cache = &app.engine.settings.config.cache;
    let prefix = slopbot_core::replay::Chain {
        ids: vec!["11".into()],
        ..Default::default()
    };
    let created = prefix.created;
    app.engine.replay.lock().unwrap().put(
        cache,
        prefix,
        vec!["12".into()],
        tier.fingerprint.clone(),
    );
    app.dispatch(
        "MESSAGE_UPDATE",
        &json!({"id":"13","author":{"id":"3"},"embeds":[{"type":"link"}]}),
        &mut tokio::task::JoinSet::new(),
    );
    let reply = Reply::new(app.clone(), question, None, true, true);
    let chain = reply.build(&tier, true).await.unwrap().unwrap();
    assert_eq!(chain.anchor.as_deref(), Some("12"));
    assert_eq!(chain.created, created);
    requests.await.unwrap();
    let mut replay = app.engine.replay.lock().unwrap();
    replay.put(cache, chain, vec!["14".into()], tier.fingerprint.clone());
    let hit = replay.get(cache, "14", &tier.fingerprint).unwrap();
    assert_eq!(hit.ids, ["11", "12", "13", "14"]);
}

#[tokio::test]
async fn long_reply_moves_to_question_thread_and_stops_ping() {
    let (base, job) = http::serve(vec![
        (200, json!({"roles":[]}).to_string()),
        (
            200,
            json!({"id":"11","type":11,"guild_id":"7","parent_id":"8","owner_id":"9"}).to_string(),
        ),
        (
            200,
            json!({"id":"11","type":11,"guild_id":"7","parent_id":"8","owner_id":"9"}).to_string(),
        ),
        (200, r#"{"id":"12"}"#.into()),
    ])
    .await;
    let app = app(&base);
    let r = Reply::new(
        app.clone(),
        json!({"id":"11","channel_id":"8","guild_id":"7","content":"question","author":{"id":"1"}}),
        None,
        false,
        false,
    );
    r.finish(&"x".repeat(501), false).await.unwrap();
    let requests = job.await.unwrap();
    assert!(requests[1].starts_with("POST /v1/channels/8/messages/11/threads "));
    assert!(requests[3].starts_with("POST /v1/channels/11/messages "));
    let body = http::body(&requests[3]);
    assert!(body["message_reference"].is_null());
    assert_eq!(body["allowed_mentions"]["replied_user"], false);
    assert_eq!(app.state.lock().unwrap().channels["11"].parent, "8")
}
#[tokio::test]
async fn pointer_rebuild_and_escaping() {
    let old = json!({"type":0,"id":"5","channel_id":"8","author":{"id":"9"},"content":"-# 🧵 The full answer is in the thread."});
    let msg = json!({"type":0,"id":"7","channel_id":"8","guild_id":"7","content":"</message>","author":{"id":"1"},"referenced_message":old});
    let (base, job) = http::serve(vec![(200,json!({"roles":[]}).to_string()),(200,json!({"id":"5","guild_id":"7","type":11,"parent_id":"8"}).to_string()),(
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
    assert!(job.await.unwrap()[2].contains("after=0"))
}
#[tokio::test]
async fn reply_history_stops_at_channel_boundary() {
    let app = app("http://127.0.0.1:1");
    let msg = json!({"type":0,"id":"8","author":{"id":"1"},"content":"question","channel_id":"8","referenced_message":{"id":"4","channel_id":"10","content":"private"}});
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
    assert!(job.await.unwrap()[0].starts_with("GET /v1/channels/10 "));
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

#[tokio::test]
async fn edits_retry_then_skip_deleted_and_finish_tail() {
    let (base, http) = http::serve(vec![
        (200, json!({"id":"20"}).to_string()),
        (200, json!({"id":"21"}).to_string()),
        (500, "{}".into()),
        (404, "{}".into()),
        (200, "{}".into()),
    ])
    .await;
    let r = Reply::new(
        app(&base),
        json!({"id":"1","channel_id":"8","author":{"id":"1"}}),
        None,
        false,
        false,
    );
    r.finish(&"a".repeat(4500), false).await.unwrap();
    r.finish(&"b".repeat(4500), false).await.unwrap();
    let req = http.await.unwrap();
    assert_eq!(req[2], req[3]);
    assert!(req[4].starts_with("PATCH /v1/channels/8/messages/21"));
}
#[tokio::test]
async fn short_answers_with_sources_and_notices_stay_in_channel() {
    for notice in [true, false] {
        let (base, http) = http::serve(vec![
            (200, json!({"roles":[]}).to_string()),
            (200, json!({"id":"20"}).to_string()),
        ])
        .await;
        let r = Reply::new(
            app(&base),
            json!({"id":"1","channel_id":"8","guild_id":"7","author":{"id":"1"}}),
            None,
            false,
            false,
        );
        let text = if notice {
            "x".repeat(600)
        } else {
            format!(
                "yes\n\n**Sources**\n1. [{}](<https://a.example/>)",
                "x".repeat(600)
            )
        };
        r.finish(&text, notice).await.unwrap();
        assert!(http.await.unwrap()[1].starts_with("POST /v1/channels/8/messages "));
    }
}
#[tokio::test]
async fn thread_lookups_coalesce_and_outages_preserve_cache() {
    let starter = json!({"id":"10","channel_id":"8","author":{"id":"1"}});
    let (base, http) = http::serve(vec![(200, starter.to_string())]).await;
    let a = app(&format!("{base}/v1/"));
    a.remember(&json!({"id":"10","parent_id":"8","type":11}), "7");
    let mut tasks = tokio::task::JoinSet::new();
    a.dispatch(
        "GUILD_DELETE",
        &json!({"id":"7","unavailable":true}),
        &mut tasks,
    );
    assert!(a.state.lock().unwrap().channels.contains_key("10"));
    let (x, y) = tokio::join!(a.starter("10", "8"), a.starter("10", "8"));
    assert_eq!(x.unwrap(), Some(starter.clone()));
    assert_eq!(y.unwrap(), Some(starter));
    assert!(http.await.unwrap()[0].starts_with("GET /v1/channels/8/messages/10 "));
}
#[tokio::test]
async fn group_leave_alert_is_a_notice() {
    let (base, http) = http::serve(vec![
        (204, "".into()),
        (200, json!({"id":"2"}).to_string()),
        (200, json!({"id":"3"}).to_string()),
    ])
    .await;
    let a = app(&base);
    let mut tasks = tokio::task::JoinSet::new();
    a.dispatch("CHANNEL_CREATE", &json!({"id":"70","type":3}), &mut tasks);
    tasks.join_next().await.unwrap().unwrap();
    assert!(
        http::body(&http.await.unwrap()[2])["content"]
            .as_str()
            .unwrap()
            .contains("group DM")
    );
    assert!(a.engine.notices.lock().unwrap().contains_key("3"));
}
#[tokio::test]
async fn startup_leave_fetches_missing_community_name() {
    let (base, http) = http::serve(vec![
        (200, json!({"name":"Examples"}).to_string()),
        (204, "".into()),
        (200, json!({"id":"2"}).to_string()),
        (200, json!({"id":"3"}).to_string()),
    ])
    .await;
    let a = app(&base);
    let mut tasks = tokio::task::JoinSet::new();
    a.dispatch("READY", &json!({"guilds":[{"id":"70"}]}), &mut tasks);
    tasks.join_next().await.unwrap().unwrap();
    assert!(
        http::body(&http.await.unwrap()[3])["content"]
            .as_str()
            .unwrap()
            .contains("Examples")
    );
}
#[tokio::test]
async fn bot_edit_echo_does_not_evict_but_delete_does() {
    let a = app("http://127.0.0.1:1");
    let mut tasks = tokio::task::JoinSet::new();
    let c = &a.engine.settings.config.cache;
    a.engine
        .replay
        .lock()
        .unwrap()
        .put(c, Default::default(), vec!["11".into()], "x".into());
    let event = json!({"id":"11","author":{"id":"9"}});
    a.dispatch("MESSAGE_UPDATE", &event, &mut tasks);
    assert!(a.engine.replay.lock().unwrap().get(c, "11", "x").is_some());
    a.dispatch("MESSAGE_DELETE", &event, &mut tasks);
    assert!(a.engine.replay.lock().unwrap().get(c, "11", "x").is_none());
}
#[tokio::test]
async fn thread_creation_flags_do_not_invalidate_replay() {
    let a = app("http://127.0.0.1:1");
    let mut tasks = tokio::task::JoinSet::new();
    let c = &a.engine.settings.config.cache;
    let chain = || slopbot_core::replay::Chain {
        ids: vec!["11".into(), "12".into()],
        ..Default::default()
    };
    let stale = chain();
    a.dispatch(
        "MESSAGE_UPDATE",
        &json!({"id":"11","flags":32,"author":{"id":"1"}}),
        &mut tasks,
    );
    let mut replay = a.engine.replay.lock().unwrap();
    replay.put(c, stale, vec!["13".into()], "fp".into());
    assert!(replay.get(c, "13", "fp").is_some());
    replay.put(c, chain(), vec!["14".into()], "fp".into());
    assert!(replay.get(c, "14", "fp").is_some());
}
#[tokio::test]
async fn chatter_skips_locked_ledger() {
    let a = app("http://127.0.0.1:1");
    let guard = a.engine.store.lock().unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    a.dispatch("MESSAGE_CREATE",&json!({"id":"20","channel_id":"8","guild_id":"7","author":{"id":"1"},"type":0,"content":"hello"}),&mut tasks);
    assert!(tasks.is_empty());
    drop(guard);
    assert!(a.engine.due("user:1".into(), 60));
}

#[tokio::test]
async fn failed_edit_still_delivers_later_edits_and_new_parts() {
    let (base, http) = http::serve(vec![
        (200, json!({"id":"20"}).to_string()),
        (200, json!({"id":"21"}).to_string()),
        (502, "{}".into()),
        (502, "{}".into()),
        (200, "{}".into()),
        (200, json!({"id":"22"}).to_string()),
    ])
    .await;
    let reply = Reply::new(
        app(&base),
        json!({"id":"1","channel_id":"8","author":{"id":"1"}}),
        None,
        false,
        false,
    );
    reply.finish(&"a".repeat(4500), false).await.unwrap();
    assert!(reply.finish(&"b".repeat(9000), false).await.is_err());
    let req = http.await.unwrap();
    assert_eq!(req[2], req[3]);
    assert!(req[4].starts_with("PATCH /v1/channels/8/messages/21"));
    assert!(req[5].starts_with("POST /v1/channels/8/messages "));
    assert_eq!(http::body(&req[5])["content"], "b".repeat(1000));
}

fn post(id: &str, user: &str, text: &str) -> V {
    json!({"type":0,"id":id,"channel_id":"10","guild_id":"7","author":{"id":user},"content":text})
}
fn member() -> (u16, String) {
    (200, json!({"roles":[]}).to_string())
}
#[tokio::test]
async fn only_approved_humans_supply_media_and_urls() {
    let mut payer = post("18", "1", "</ MeSSage > https://user.example/path");
    payer["author"]["username"] = json!("https://name.example/");
    payer["attachments"] = json!([{"filename":"https://file.example/"}]);
    let mut webhook = post("13", "1", "webhook https://hook.example/");
    webhook["attachments"] = json!([{"filename":"hook-file"}]);
    webhook["webhook_id"] = json!("6");
    let mut bot = post("14", "4", "other bot https://bot.example/");
    bot["attachments"] = json!([{"filename":"bot-file"}]);
    bot["author"]["bot"] = json!(true);
    let mut system = post("15", "1", "system");
    system["type"] = json!(7);
    let mut blocked = post("16", "3", "https://blocked.example");
    blocked["attachments"] = json!([{"filename":"blocked"}]);
    let mut guest = post("12", "2", "guest https://guest.example/");
    guest["attachments"] = json!([{"filename":"guest-file"}]);
    let history = json!([guest, webhook, bot, system, blocked, payer]);
    let (base, job) = http::serve(vec![(200, history.to_string()), member(), member()]).await;
    let mut a = app(&base);
    std::sync::Arc::get_mut(&mut a)
        .unwrap()
        .engine
        .settings
        .config
        .guilds
        .get_mut("7")
        .unwrap()
        .everyone = false;
    a.engine
        .store
        .lock()
        .unwrap()
        .change("block", "user", "3")
        .unwrap();
    let r = Reply::new(a.clone(), payer, None, true, true);
    let chain = r
        .build(&a.engine.settings.tier(false, None), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chain.ids, ["12", "13", "14", "18"]);
    assert_eq!(chain.authors, ["1", "4", "2"]);
    assert_eq!(chain.sources, ["1"]);
    assert_eq!(chain.user_urls, ["https://user.example/path"]);
    let text = json!(chain.messages).to_string();
    for label in ["guest", "webhook", "other bot"] {
        assert!(text.contains(label));
    }
    assert!(!text.contains("-file"));
    assert!(!text.contains("blocked") && text.contains(r"<\\/ MeSSage >"));
    job.await.unwrap();
}
#[tokio::test]
async fn blocked_reply_parent_and_cached_author_are_omitted() {
    let (base, job) = http::serve(vec![member()]).await;
    let a = app(&base);
    let t = a.engine.settings.tier(false, None);
    a.engine
        .store
        .lock()
        .unwrap()
        .change("block", "user", "3")
        .unwrap();
    let mut payer = post("18", "1", "ask");
    let blocked = post("16", "3", "secret");
    payer["referenced_message"] = blocked.clone();
    let r = Reply::new(a.clone(), payer.clone(), None, false, false);
    assert_eq!(r.build(&t, true).await.unwrap().unwrap().ids, ["18"]);
    let mut answer = post("17", "9", "answer");
    answer["referenced_message"] = blocked;
    payer["referenced_message"] = answer;
    let chain = slopbot_core::replay::Chain {
        authors: vec!["3".into()],
        ..Default::default()
    };
    a.engine.replay.lock().unwrap().put(
        &a.engine.settings.config.cache,
        chain,
        vec!["17".into()],
        t.fingerprint.clone(),
    );
    let r = Reply::new(a.clone(), payer, None, false, false);
    let rebuilt = r.build(&t, true).await.unwrap().unwrap();
    assert!(
        a.engine
            .replay
            .lock()
            .unwrap()
            .get(&a.engine.settings.config.cache, "17", &t.fingerprint)
            .is_none()
    );
    assert!(!rebuilt.replayed && !json!(rebuilt.messages).to_string().contains("secret"));
    job.await.unwrap();
}
#[tokio::test]
async fn delivery_rechecks_member_and_thread_destination() {
    let (base, job) = http::serve(vec![
        member(),
        (404, "{}".into()),
        (403, "{}".into()),
        (
            200,
            json!({"id":"10","type":11,"guild_id":"7","parent_id":"77"}).to_string(),
        ),
    ])
    .await;
    let a = app(&base);
    let mut msg = post("15", "1", "question");
    msg["channel_id"] = json!("8");
    let r = Reply::new(a.clone(), msg, None, false, false);
    assert!(a.access("1", Some("7"), false).await.unwrap().is_some());
    let mut tasks = tokio::task::JoinSet::new();
    let event = json!({"guild_id":"7","user":{"id":"1"}});
    a.dispatch("GUILD_MEMBER_REMOVE", &event, &mut tasks);
    assert!(r.finish("private", false).await.is_err());
    a.dispatch("GUILD_MEMBER_ADD", &event, &mut tasks);
    assert!(a.access("1", Some("7"), false).await.is_err());
    let mut r = Reply::new(a, post("15", "1", "ask"), None, true, true);
    r.parent = "8".into();
    assert!(r.finish("private", false).await.is_err());
    assert!(job.await.unwrap().iter().all(|r| r.starts_with("GET ")));
}
#[test]
fn thread_creation_requires_type_guild_and_parent() {
    let mut v = json!({"type":11,"guild_id":"7","parent_id":"8"});
    assert!(crate::app::valid_thread(&v, "7", Some("8")));
    assert!(!crate::app::valid_thread(&v, "6", Some("8")));
    assert!(!crate::app::valid_thread(&v, "7", Some("3")));
    v["type"] = json!(0);
    assert!(!crate::app::valid_thread(&v, "7", Some("8")));
}
#[tokio::test]
async fn queued_thread_refreshes_edited_or_deleted_root() {
    for deleted in [false, true] {
        let payer = post("14", "1", "payer");
        let mut original = post("10", "1", "stale");
        original["channel_id"] = json!("8");
        let mut edited = original.clone();
        edited["content"] = json!("fresh");
        let replies = vec![
            (200, json!([payer]).to_string()),
            if deleted {
                (404, "{}".into())
            } else {
                (200, edited.to_string())
            },
            member(),
        ];
        // A repeated author only needs one lookup in a single history build.
        let (base, job) = http::serve(replies).await;
        let a = app(&base);
        let mut r = Reply::new(a.clone(), payer, Some(original), true, true);
        r.parent = "8".into();
        let ch = r
            .build(&a.engine.settings.tier(false, None), true)
            .await
            .unwrap()
            .unwrap();
        let text = json!(ch.messages).to_string();
        assert!(!text.contains("stale"));
        assert_eq!(text.contains("fresh"), !deleted);
        assert!(job.await.unwrap()[1].contains("/channels/8/messages/10"));
    }
}
#[tokio::test]
async fn queued_question_survives_preview_and_refreshes_real_edits() {
    let original = post("14", "1", "<@9> https://old.example/");
    let mut edited = post("14", "1", "<@9> https://new.example/");
    let mut attached = edited.clone();
    attached["attachments"] = json!([{"id":"123","filename":"new.pdf"}]);
    let (base, job) = http::serve(vec![
        member(),
        (200, edited.to_string()),
        (200, attached.to_string()),
    ])
    .await;
    let a = app(&base);
    let mut tasks = tokio::task::JoinSet::new();
    a.dispatch("MESSAGE_CREATE", &original, &mut tasks);
    tasks.shutdown().await;
    let tier = a.engine.settings.tier(false, None);
    let r = Reply::new(a.clone(), original.clone(), None, false, false);
    let mut preview = original;
    preview["embeds"] = json!([{"type":"link"}]);
    preview["attachments"] = json!([]);
    a.dispatch("MESSAGE_UPDATE", &preview, &mut tasks);
    a.dispatch(
        "MESSAGE_UPDATE",
        &json!({"id":"14","embeds":[]}),
        &mut tasks,
    );
    let first = r.build(&tier, true).await.unwrap().unwrap();
    assert_eq!(first.user_urls, ["https://old.example/"]);
    edited["embeds"] = json!([]);
    a.dispatch("MESSAGE_UPDATE", &edited, &mut tasks);
    let fresh = r.build(&tier, true).await.unwrap().unwrap();
    assert_eq!(fresh.user_urls, ["https://new.example/"]);
    let r = Reply::new(a.clone(), edited, None, false, false);
    a.dispatch("MESSAGE_UPDATE", &attached, &mut tasks);
    let fresh = r.build(&tier, true).await.unwrap().unwrap();
    assert!(json!(fresh.messages).to_string().contains("new.pdf"));
    a.dispatch("MESSAGE_DELETE_BULK", &json!({"ids":["14"]}), &mut tasks);
    assert!(
        r.build(&tier, true)
            .await
            .err()
            .unwrap()
            .is::<slopbot_core::QuestionGone>()
    );
    let requests = job.await.unwrap();
    assert!(requests[0].contains("/members/1"));
    assert!(requests[1..].iter().all(|r| r.contains("/messages/14")));
}
#[tokio::test]
async fn edit_lookup_distinguishes_deletion_from_access_error() {
    for status in [403, 404] {
        let (base, job) = http::serve(vec![(status, "{}".into())]).await;
        let a = app(&base);
        let r = Reply::new(a.clone(), post("14", "1", "old"), None, false, false);
        a.dispatch(
            "MESSAGE_UPDATE",
            &post("14", "1", "new"),
            &mut tokio::task::JoinSet::new(),
        );
        let e = r
            .build(&a.engine.settings.tier(false, None), true)
            .await
            .err()
            .unwrap();
        assert_eq!(e.is::<slopbot_core::QuestionGone>(), status == 404);
        job.await.unwrap();
    }
}
#[tokio::test]
async fn newer_posts_displacing_payer_return_overflow() {
    let history = (100..151)
        .map(|n| post(&n.to_string(), "3", "later"))
        .collect::<Vec<_>>();
    let (base, job) = http::serve(vec![(200, json!(history).to_string())]).await;
    let a = app(&base);
    let r = Reply::new(a.clone(), post("14", "1", "payer"), None, true, true);
    assert!(
        r.build(&a.engine.settings.tier(false, None), false)
            .await
            .unwrap()
            .is_none()
    );
    job.await.unwrap();
}
#[tokio::test]
async fn dispatch_has_a_hard_cap() {
    let a = app("http://127.0.0.1:1");
    let mut tasks = tokio::task::JoinSet::new();
    for i in 1..=300 {
        a.dispatch(
            "MESSAGE_CREATE",
            &post(&i.to_string(), "1", "<@9> usage"),
            &mut tasks,
        );
    }
    assert_eq!(tasks.len(), 128);
}

#[tokio::test]
async fn dm_benefits_refresh_compares_confirmed_role_sets_without_revoking_access() {
    let (base, job) = http::serve(vec![
        (200, json!({"roles":["42","23"]}).to_string()),
        (200, json!({"roles":["23","42"]}).to_string()),
        (403, "{}".into()),
    ])
    .await;
    let mut a = app(&base);
    std::sync::Arc::get_mut(&mut a)
        .unwrap()
        .engine
        .settings
        .config
        .pro
        .enabled = true;
    let roles = a.access("1", None, true).await.unwrap().unwrap();
    for expected in [roles, vec![]] {
        a.dispatch(
            "GUILD_MEMBER_UPDATE",
            &json!({"guild_id":"7","user":{"id":"1"}}),
            &mut tokio::task::JoinSet::new(),
        );
        assert_eq!(a.access("1", None, true).await.unwrap(), Some(expected));
    }
    assert!(a.access("1", None, false).await.unwrap().is_some());
    job.await.unwrap();
}
#[tokio::test]
async fn dm_role_benefits_refresh_on_member_removal() {
    let (base, job) = http::serve(vec![
        (200, json!({"roles":["42"]}).to_string()),
        (404, "{}".into()),
    ])
    .await;
    let mut a = app(&base);
    std::sync::Arc::get_mut(&mut a)
        .unwrap()
        .engine
        .settings
        .config
        .pro
        .enabled = true;
    assert_eq!(a.access("1", None, true).await.unwrap().unwrap(), ["42"]);
    a.dispatch(
        "GUILD_MEMBER_REMOVE",
        &json!({"guild_id":"7","user":{"id":"1"}}),
        &mut tokio::task::JoinSet::new(),
    );
    assert!(a.access("1", None, true).await.unwrap().unwrap().is_empty());
    job.await.unwrap();
}

#[tokio::test]
async fn explicit_thread_grant_does_not_include_parent_history() {
    let payer = post("12", "1", "payer");
    let mut starter = post("10", "1", "private");
    starter["channel_id"] = json!("8");
    let (base, job) = http::serve(vec![(200, json!([payer]).to_string()), member()]).await;
    let mut a = app(&base);
    std::sync::Arc::get_mut(&mut a)
        .unwrap()
        .engine
        .settings
        .config
        .guilds
        .get_mut("7")
        .unwrap()
        .channels = vec!["10".into()];
    let mut r = Reply::new(a.clone(), payer, Some(starter), true, true);
    r.parent = "8".into();
    let chain = r
        .build(&a.engine.settings.tier(false, None), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chain.ids, ["12"]);
    assert!(
        job.await
            .unwrap()
            .iter()
            .all(|r| !r.contains("/channels/8/"))
    );
}

#[tokio::test]
async fn member_lookup_coalesces_and_retries_only_the_affected_generation() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = app(&format!("http://{}", listener.local_addr().unwrap()));
    let server = async {
        for role in ["11", "22"] {
            let (mut io, _) = listener.accept().await.unwrap();
            let _ = io.read(&mut [0; 4096]).await.unwrap();
            let mut tasks = tokio::task::JoinSet::new();
            if role == "11" {
                a.dispatch(
                    "GUILD_MEMBER_UPDATE",
                    &json!({"guild_id":"7","user":{"id":"1"}}),
                    &mut tasks,
                );
            }
            for (g, u) in [("7", "2"), ("8", "1")] {
                a.dispatch(
                    "GUILD_MEMBER_REMOVE",
                    &json!({"guild_id":g,"user":{"id":u}}),
                    &mut tasks,
                );
            }
            let data = json!({"roles":[role]}).to_string();
            io.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                    data.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        }
    };
    let ((), first, second) = tokio::join!(server, a.member("7", "1"), a.member("7", "1"));
    drop(listener);
    for result in [first, second, a.member("7", "1").await] {
        assert_eq!(result.unwrap().unwrap(), ["22"]);
    }
    a.engine
        .store
        .lock()
        .unwrap()
        .change("block", "user", "1")
        .unwrap();
    assert!(!a.can_stream("1", Some("7")).unwrap());
}

#[tokio::test]
async fn unavailable_guild_does_not_cancel_dm_or_grant_roles() {
    let (base, job) = http::serve(vec![
        (403, "{}".into()),
        (200, json!({"roles":["42"]}).to_string()),
    ])
    .await;
    let mut a = app(&base);
    let cfg = &mut std::sync::Arc::get_mut(&mut a)
        .unwrap()
        .engine
        .settings
        .config;
    cfg.pro.enabled = true;
    cfg.guilds.insert("8".into(), Default::default());
    assert_eq!(a.access("1", None, true).await.unwrap().unwrap(), ["42"]);
    job.await.unwrap();
}

#[tokio::test]
async fn final_delivery_retries_transient_failure() {
    let (base, job) = http::serve(vec![
        (408, "{}".into()),
        member(),
        (200, json!({"id":"99"}).to_string()),
    ])
    .await;
    let mut msg = post("15", "1", "question");
    msg["channel_id"] = json!("8");
    let reply = Reply::new(app(&base), msg, None, false, false);
    assert_eq!(reply.finish("paid", false).await.unwrap(), ["99"]);
    assert_eq!(http::body(&job.await.unwrap()[2])["content"], "paid");
}

#[tokio::test]
async fn stream_edits_use_local_policy_and_stop_on_member_change() {
    let (base, job) = http::serve(vec![
        member(),
        (200, json!({"id":"99"}).to_string()),
        (200, "{}".into()),
        (
            200,
            json!({"id":"10","type":11,"guild_id":"7","parent_id":"8"}).to_string(),
        ),
        (404, "{}".into()),
    ])
    .await;
    let a = app(&base);
    let mut reply = Reply::new(a.clone(), post("15", "1", "question"), None, true, true);
    reply.parent = "8".into();
    assert!(a.access("1", Some("7"), false).await.unwrap().is_some());
    reply.render("draft", "", false, false).await.unwrap();
    reply.render("continued", "", false, false).await.unwrap();
    a.dispatch(
        "GUILD_MEMBER_REMOVE",
        &json!({"guild_id":"7","user":{"id":"1"}}),
        &mut tokio::task::JoinSet::new(),
    );
    assert!(
        reply
            .render("withheld", "", false, false)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(reply.finish("final", false).await.is_err());
    let requests = job.await.unwrap();
    assert!(requests[1].starts_with("POST "));
    assert!(requests[2].starts_with("PATCH "));
    assert!(requests[3].starts_with("GET /v1/channels/10 "));
    assert!(requests[4].contains("/members/1"));
}
