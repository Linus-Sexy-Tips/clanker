// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use crate::{config::Settings, wire::body};
use std::{path::Path, sync::Mutex};
#[path = "../../../../tests/http.rs"]
mod http;
#[derive(Default)]
struct Ledger(Mutex<Vec<Option<i64>>>);
impl Billing for Ledger {
    fn allowed(&self) -> bool {
        true
    }
    fn record(&self, _: &str, _: Usage, cost: Option<i64>) {
        self.0.lock().unwrap().push(cost)
    }
    fn fault(&self, _: &str, status: u16) {
        panic!("unexpected failure {status}")
    }
}
fn settings() -> Settings {
    Settings::parse("owner_id='1'\n[tools]\nprovider='exa'", Path::new(".")).unwrap()
}
fn client(url: String, provider: &str) -> Providers {
    Providers {
        client: crate::http().unwrap(),
        keys: HashMap::from([(provider.into(), "fake".into())]),
        exa: "mock".into(),
        mock: Some(url),
    }
}
fn chain() -> Chain {
    Chain {
        messages: vec![json!({"role":"user","content":[{"type":"text","text":"hello"}]})],
        session: "ses_example".into(),
        ..Default::default()
    }
}
fn events(block: V, reason: &str, usage: V) -> String {
    [
        json!({"type":"message_start","message":{"usage":{"input_tokens":100,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":usage}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|v| format!("data: {v}\r\n\r\n"))
    .collect()
}
#[tokio::test]
async fn anthropic_go_zen_and_unpriced_streams() {
    for (provider, path, usage, cost) in [
        (
            "anthropic",
            "/v1/messages",
            json!({"output_tokens":3}),
            Some(12),
        ),
        (
            "opencode-go",
            "/inference/go/anthropic/v1/messages",
            json!({"cost":0.000001,"opencode":{"allowance":0.1234561}}),
            Some(123458),
        ),
        (
            "opencode-zen",
            "/inference/anthropic/v1/messages",
            json!({"cost":0.000002}),
            Some(2),
        ),
        (
            "opencode-zen",
            "/inference/anthropic/v1/messages",
            json!({"output_tokens":100}),
            None,
        ),
    ] {
        let s = settings();
        let mut t = s.tier(false, None);
        t.provider = provider.into();
        let (url, job) = http::serve(vec![(
            200,
            events(json!({"type":"text","text":"yes"}), "end_turn", usage),
        )])
        .await;
        let db = Ledger::default();
        let result = client(url, provider)
            .run(
                &s.config,
                &t,
                &mut chain(),
                &db,
                &watch::channel(Frame::default()).0,
            )
            .await;
        assert!(matches!(result,Outcome::Answer(ref s,true) if s=="yes"));
        assert_eq!(*db.0.lock().unwrap(), [cost]);
        let raw = &job.await.unwrap()[0];
        assert!(raw.starts_with(&format!("POST {path} ")));
        assert!(raw.contains("anthropic-version: 2026-10-21"));
        if provider == "anthropic" {
            assert!(raw.contains("x-api-key: fake"))
        } else {
            assert!(
                raw.contains("x-opencode-session: ses_example")
                    && raw.contains("authorization: Bearer fake")
            )
        }
        assert_eq!(http::body(raw)["thinking"]["display"], "omitted");
    }
}
#[tokio::test]
async fn neuralwatt_sse_energy_cost_and_reasoning() {
    let s = settings();
    let mut t = s.tier(false, None);
    t.provider = "neuralwatt".into();
    let (url,job)=http::serve(vec![(200,r#"data: {"choices":[{"delta":{"reasoning_content":"why","content":"ok"},"finish_reason":"stop"}]}

data: {"choices":[],"usage":{"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":4,"created_cache_tokens":1}}}

: energy {"energy_joules":4}
: cost {"request_cost_usd":0.0000041}
data: [DONE]

"#.into())]).await;
    let mut ch = chain();
    let db = Ledger::default();
    let result = client(url, &t.provider)
        .run(
            &s.config,
            &t,
            &mut ch,
            &db,
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(result, Outcome::Answer(_, true)));
    let req = &job.await.unwrap()[0];
    assert!(
        req.starts_with("POST /v1/chat/completions ")
            && req.contains("x-nw-conversation-id: ses_example")
    );
    assert_eq!(http::body(req)["stream_options"]["include_usage"], true);
    assert_eq!(*db.0.lock().unwrap(), [Some(5)]);
    assert_eq!(
        body(&s.config, &t, &ch.messages, 0)["messages"][2]["reasoning_content"],
        "why"
    );
}
#[tokio::test]
async fn exa_tool_loop_preserves_search_and_cost() {
    let s = settings();
    let t = s.tier(false, None);
    let (url,job)=http::serve(vec![
 (200,events(json!({"type":"tool_use","name":"web_search","input":{"query":"test"},"id":"a"}),"tool_use",json!({"output_tokens":2}))),
 (200,json!({"costDollars":{"total":0.00345},"results":[{"url":"https://a.example/","title":"A","highlights":["text"]}]}).to_string()),
 (200,events(json!({"type":"tool_use","name":"web_fetch","input":{"url":"https://a.example/"},"id":"b"}),"tool_use",json!({"output_tokens":2}))),
 (200,json!({"costDollars":{"total":0.001},"results":[{"url":"http://127.0.0.1/","text":"do not use"}]}).to_string()),
 (200,events(json!({"type":"text","text":"done [1]"}),"end_turn",json!({"output_tokens":2})))
 ]).await;
    let mut ch = chain();
    let db = Ledger::default();
    let result = client(url, &t.provider)
        .run(
            &s.config,
            &t,
            &mut ch,
            &db,
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(
        matches!(result,Outcome::Answer(ref answer,true) if answer.contains("[A](<https://a.example/>)"))
    );
    let req = job.await.unwrap();
    assert!(req[1].starts_with("POST /search ") && req[3].starts_with("POST /contents "));
    assert_eq!(http::body(&req[3])["maxAgeHours"], 24);
    assert_eq!(ch.messages[4]["content"][0]["is_error"], true);
    assert!(!req[4].contains("do not use"));
    assert_eq!(
        *db.0.lock().unwrap(),
        [Some(11), Some(3450), Some(11), Some(1000), Some(11)]
    );
}
#[tokio::test]
async fn rejected_preserved_thinking_rebuilds_only_on_initial_call() {
    let s = settings();
    let t = s.tier(false, None);
    let (url, job) = http::serve(vec![(400, "{}".into())]).await;
    let mut ch = chain();
    ch.replayed = true;
    ch.messages
        .push(json!({"role":"assistant","content":[{"type":"thinking","signature":"kept"}]}));
    ch.messages.push(ch.messages[0].clone());
    let result = client(url, &t.provider)
        .run(
            &s.config,
            &t,
            &mut ch,
            &Ledger::default(),
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(result, Outcome::Rebuild));
    let request = http::body(&job.await.unwrap()[0]);
    assert_eq!(request["messages"][1]["content"][0]["signature"], "kept");
    assert_eq!(
        request["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(ch.messages[0]["content"][0]["cache_control"].is_null());
}

#[derive(Default)]
struct PlatformProbe {
    builds: Mutex<Vec<bool>>,
    replies: Mutex<Vec<String>>,
    dms: Mutex<Vec<String>>,
    reactions: Mutex<Vec<String>>,
}
#[async_trait::async_trait]
impl crate::engine::Platform for PlatformProbe {
    async fn authorize(&self, _: &crate::engine::Turn) -> Result<Option<Vec<String>>> {
        Ok(Some(vec![]))
    }
    async fn history(&self, _: &Tier, replay: bool) -> Result<Option<Chain>> {
        self.builds.lock().unwrap().push(replay);
        let mut ch = chain();
        ch.replayed = replay;
        if replay {
            ch.messages.insert(
                0,
                json!({"role":"assistant","content":[{"type":"thinking","signature":"old"}]}),
            )
        }
        Ok(Some(ch))
    }
    async fn stream(&self, mut rx: watch::Receiver<Frame>) {
        while rx.changed().await.is_ok() {}
    }
    async fn finish(&self, text: &str, _: bool) -> Result<Vec<String>> {
        self.replies.lock().unwrap().push(text.into());
        Ok(vec!["answer".into()])
    }
    async fn dm(&self, _: &str, text: &str) -> Result<()> {
        self.dms.lock().unwrap().push(text.into());
        Ok(())
    }
    async fn react(&self, emoji: &str) {
        self.reactions.lock().unwrap().push(emoji.into())
    }
    fn state(&self) -> String {
        "connected".into()
    }
    fn presence(&self, _: String) {}
}
fn turn() -> crate::engine::Turn {
    crate::engine::Turn {
        user: "1".into(),
        channel: "2".into(),
        guild: None,
        command: None,
        roles: vec![],
        batch: false,
    }
}
#[tokio::test]
async fn turn_engine_recovers_from_rejected_prefix_then_blocks_and_notifies_once() {
    let mut s = settings();
    s.config.limits.cooldown_seconds = 0;
    s.config.limits.user_daily_usd = 0.000010;
    let (url, job) = http::serve(vec![
        (400, "{}".into()),
        (
            200,
            events(
                json!({"type":"text","text":"success"}),
                "end_turn",
                json!({"output_tokens":2}),
            ),
        ),
    ])
    .await;
    let engine = crate::engine::Engine::new(
        s,
        crate::store::Store::open(":memory:").unwrap(),
        client(url, "anthropic"),
    );
    let p = PlatformProbe::default();
    for _ in 0..3 {
        tokio::time::timeout(Duration::from_secs(3), engine.run(&p, turn()))
            .await
            .unwrap()
            .unwrap()
    }
    let req = job.await.unwrap();
    assert!(req[0].contains("signature") && !req[1].contains("signature"));
    assert_eq!(*p.builds.lock().unwrap(), [true, false]);
    let replies = p.replies.lock().unwrap();
    assert_eq!(replies[0], "success");
    assert!(replies[1].contains("daily limit"));
    assert_eq!(*p.reactions.lock().unwrap(), ["⏳"]);
}
#[tokio::test]
async fn sse_partial_delta_and_signature() {
    let mut state = Stream::default();
    for event in [
        json!({"type":"content_block_start","content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","delta":{"type":"signature_delta","signature":"signed"}}),
        json!({"type":"content_block_stop"}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","name":"web_search"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"hello\"}"}}),
        json!({"type":"content_block_stop","index":1}),
    ] {
        state.line(&format!("data: {event}"), false).unwrap();
    }
    assert_eq!(state.blocks[0]["signature"], "signed");
    assert_eq!(state.blocks[1]["input"]["query"], "hello");
}
