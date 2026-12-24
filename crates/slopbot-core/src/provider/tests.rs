// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use crate::{config::Settings, wire::body};
use std::{path::Path, sync::Mutex};
#[path = "../../../../tests/http.rs"]
mod http;
#[derive(Default)]
struct Ledger(
    Mutex<Vec<Option<i64>>>,
    Option<Instant>,
    Mutex<Vec<(String, u16, Option<String>)>>,
);
impl Billing for Ledger {
    fn deadline(&self) -> Instant {
        self.1
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(300))
    }
    fn stop_reason(&self) -> Option<&'static str> {
        None
    }
    fn record(&self, _: &str, _: Usage, cost: Option<i64>) {
        self.0.lock().unwrap().push(cost)
    }
    fn fault(&self, provider: &str, status: u16, detail: Option<&str>) {
        self.2
            .lock()
            .unwrap()
            .push((provider.into(), status, detail.map(str::to_owned)));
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
async fn lyber_chat_completions_reasoning_and_prices() {
    let mut s = settings();
    s.config.prices.insert(
        "deepseek-v4.1-flash-1214-abliterated".into(),
        crate::config::Prices {
            input: 0.30,
            output: 1.20,
            cache_write_5m: 0.30,
            cache_write_1h: 0.30,
            cache_read: 0.02,
            long_context: None,
        },
    );
    let mut t = s.tier(false, None);
    t.provider = "lyber".into();
    t.model = "deepseek-v4.1-flash-1214-abliterated".into();
    let (url, job) = http::serve(vec![(
        200,
        r#"data: {"choices":[{"delta":{"reasoning":"plan"},"finish_reason":null}]}

data: {"choices":[{"delta":{"content":"ok"},"finish_reason":null}]}

data: {"choices":[{"delta":{},"finish_reason":"stop"}]}

data: {"choices":[],"usage":{"prompt_tokens":300,"completion_tokens":50,"prompt_tokens_details":{"cached_tokens":200,"created_cache_tokens":50}}}

data: [DONE]

"#
        .into(),
    )])
    .await;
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
    assert!(matches!(result, Outcome::Answer(ref a, true) if a == "ok"));
    let req = &job.await.unwrap()[0];
    assert!(
        req.starts_with("POST /v1/chat/completions ")
            && req.contains("authorization: Bearer fake")
            && !req.contains("x-nw-conversation-id")
    );
    assert_eq!(http::body(req)["stream_options"]["include_usage"], true);
    // 50 fresh*0.30 + 50 write*0.30 + 200 read*0.02 + 50 output*1.20 = 15 + 15 + 4 + 60 = 94
    assert_eq!(*db.0.lock().unwrap(), [Some(94)]);
    assert_eq!(
        body(&s.config, &t, &ch.messages, 0)["messages"][2]["reasoning_content"],
        "plan"
    );
}
#[tokio::test]
async fn exa_prohibited_content_stops_web_tools_and_reports_tag() {
    let s = settings();
    let t = s.tier(false, None);
    let two_tools = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"web_search","input":{"query":"first"}}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"b","name":"web_search","input":{"query":"second"}}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ]
    .into_iter()
    .map(|v| format!("data: {v}\n\n"))
    .collect::<String>();
    let (url, job) = http::serve(vec![
        (200, two_tools),
        (
            403,
            json!({"requestId":"req1","tag":"PROHIBITED_CONTENT","error":"refused"}).to_string(),
        ),
        (
            200,
            events(
                json!({"type":"text","text":"answer without search"}),
                "end_turn",
                json!({"output_tokens":3}),
            ),
        ),
    ])
    .await;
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
    assert!(matches!(result, Outcome::Answer(ref a, false) if a == "answer without search"));
    let reqs = job.await.unwrap();
    // Only 1 Exa request sent (second tool call in batch skipped), then 1 follow-up model call with no tools.
    assert_eq!(reqs.len(), 3);
    assert!(reqs[1].starts_with("POST /search "));
    let follow = http::body(&reqs[2]);
    assert!(follow.get("tools").is_none());
    assert_eq!(
        *db.2.lock().unwrap(),
        vec![("exa".into(), 403, Some("PROHIBITED_CONTENT".into()))]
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

#[derive(Clone, Copy)]
enum Change {
    BlockAuthor,
    LostRole,
    LookupFailed,
    Denied,
}
#[derive(Default)]
struct PlatformProbe<'a> {
    change: Option<(Change, &'a crate::engine::Engine)>,
    checks: std::sync::atomic::AtomicUsize,
    denied: bool,
    overflow: bool,
    too_long: bool,
    history_error: bool,
    question_gone: bool,
    notices: Mutex<Vec<bool>>,
    builds: Mutex<Vec<bool>>,
    replies: Mutex<Vec<String>>,
    dms: Mutex<Vec<String>>,
    reactions: Mutex<Vec<String>>,
}
#[async_trait::async_trait]
impl crate::engine::Platform for PlatformProbe<'_> {
    async fn authorize(&self, _: &crate::engine::Turn) -> Result<Option<Vec<String>>> {
        if let Some((change, engine)) = self.change {
            // Initial authorization and first provider call both succeed.
            if self
                .checks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                < 2
            {
                return Ok(Some(vec!["42".into()]));
            }
            return match change {
                Change::BlockAuthor => {
                    engine.store.lock().unwrap().change("block", "user", "2")?;
                    Ok(Some(vec!["42".into()]))
                }
                Change::LostRole => Ok(Some(vec![])),
                Change::LookupFailed => anyhow::bail!("roles unavailable"),
                Change::Denied => Ok(None),
            };
        }
        Ok((!self.denied).then(Vec::new))
    }
    async fn history(&self, _: &Tier, replay: bool) -> Result<Option<Chain>> {
        self.builds.lock().unwrap().push(replay);
        if self.question_gone {
            anyhow::bail!(crate::QuestionGone);
        }
        if self.history_error {
            anyhow::bail!("history unavailable");
        }
        if self.too_long || self.overflow && replay {
            return Ok(None);
        }
        let mut ch = chain();
        ch.author("2", false);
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
    async fn finish(&self, text: &str, notice: bool) -> Result<Vec<String>> {
        self.notices.lock().unwrap().push(notice);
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
    async fn presence(&self, _: String) {}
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
async fn interrupted_continuations_explain_partial_answers_unless_access_was_revoked() {
    for change in [
        Change::BlockAuthor,
        Change::LostRole,
        Change::LookupFailed,
        Change::Denied,
    ] {
        let response = if matches!(change, Change::LostRole) {
            // Exercise the separate authorization before an Exa call.
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":"partial"}}
data: {"type":"content_block_stop","index":0}
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"a","name":"web_search","input":{"query":"q"}}}
data: {"type":"content_block_stop","index":1}
data: {"type":"message_delta","delta":{"stop_reason":"tool_use"}}
data: {"type":"message_stop"}
"#.into()
        } else {
            events(
                json!({"type":"text","text":"partial"}),
                "pause_turn",
                json!({}),
            )
        };
        let (url, job) = http::serve(vec![(200, response)]).await;
        let engine = crate::engine::Engine::new(
            settings(),
            crate::store::Store::open(":memory:").unwrap(),
            client(url, "anthropic"),
        );
        let probe = PlatformProbe {
            change: Some((change, &engine)),
            ..Default::default()
        };
        engine.run(&probe, turn()).await.unwrap();
        job.await.unwrap();
        let replies = probe.replies.lock().unwrap();
        if matches!(change, Change::Denied) {
            assert!(replies.is_empty());
        } else {
            assert_eq!(replies.len(), 1);
            assert!(replies[0].starts_with("partial") && replies[0].contains("interrupted"));
            assert_eq!(*probe.notices.lock().unwrap(), [false]);
            let fp = engine.settings.tier(false, None).fingerprint;
            assert!(engine.replay_for("answer", &fp).unwrap().is_none());
        }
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

#[test]
fn retry_after_deadline_and_sanitized_request_ids() {
    let now = Instant::now();
    for (turn, cap) in [(30, 30), (100, 60)] {
        assert_eq!(
            header_deadline(now + Duration::from_secs(turn), now),
            now + Duration::from_secs(cap)
        );
    }
    assert_eq!(retry_delay(429, Some("999"), 1), Duration::from_secs(10));
    assert_eq!(
        retry_delay(503, Some("1.5"), 1),
        Duration::from_millis(1500)
    );
    assert_eq!(retry_delay(502, Some("3"), 1), Duration::from_millis(500));
    let mut t = settings().tier(false, None);
    t.max_tokens = 128000;
    assert!(turn_timeout(&t) >= timeout(&t));
    let mut h = reqwest::header::HeaderMap::new();
    h.insert("request-id", "bad id with spaces".parse().unwrap());
    assert_eq!(request_id(&h), None);
    h.insert("request-id", "req-123".parse().unwrap());
    assert_eq!(request_id(&h), Some("req-123"));
}
#[tokio::test]
async fn interrupted_streams_and_truncated_exa_are_not_unpriced() {
    let s = settings();
    let mut t = s.tier(false, None);
    t.provider = "opencode-zen".into();
    for extra in ["", "data: {\"type\":\"error\",\"error\":{}}\n"] {
        let data = events(
            json!({"type":"text","text":"partial"}),
            "end_turn",
            json!({"output_tokens":2}),
        );
        let data = format!(
            "{}{extra}",
            data.split("data: {\"type\":\"message_stop\"}")
                .next()
                .unwrap()
        );
        let (url, job) = http::serve(vec![(200, data), (200, "{\"results\":[".into())]).await;
        let db = Ledger::default();
        let p = client(url.clone(), &t.provider);
        assert!(matches!(
            p.run(
                &s.config,
                &t,
                &mut chain(),
                &db,
                &watch::channel(Frame::default()).0
            )
            .await,
            Outcome::Failed
        ));
        assert_eq!(*db.0.lock().unwrap(), [Some(0)]);
        assert!(
            exa::post(&p.client, &url, "mock", "search", &json!({}))
                .await
                .is_err()
        );
        job.await.unwrap();
    }
}
#[tokio::test]
async fn cutoff_and_denied_tools_are_answers_after_overflow() {
    for reject in [false, true] {
        let mut responses = vec![];
        if reject {
            responses.push((200,events(json!({"type":"tool_use","id":"a","name":"web_fetch","input":{"url":"https://unknown.example"}}),"tool_use",json!({"output_tokens":1}))));
        }
        responses.push((
            200,
            events(
                json!({"type":"text","text":"answer"}),
                if reject { "end_turn" } else { "max_tokens" },
                json!({"output_tokens":1}),
            ),
        ));
        let (url, job) = http::serve(responses).await;
        let engine = crate::engine::Engine::new(
            settings(),
            crate::store::Store::open(":memory:").unwrap(),
            client(url, "anthropic"),
        );
        let p = PlatformProbe {
            overflow: true,
            ..Default::default()
        };
        engine.run(&p, turn()).await.unwrap();
        assert_eq!(*p.builds.lock().unwrap(), [true, false]);
        assert_eq!(*p.notices.lock().unwrap(), [false]);
        let requests = job.await.unwrap();
        if reject {
            assert!(requests[1].contains("exact URL"));
        }
    }
}
#[tokio::test]
async fn deleted_question_ends_turn_without_a_notice() {
    let engine = crate::engine::Engine::new(
        settings(),
        crate::store::Store::open(":memory:").unwrap(),
        client("unused".into(), "anthropic"),
    );
    let p = PlatformProbe {
        question_gone: true,
        ..Default::default()
    };
    engine.run(&p, turn()).await.unwrap();
    assert_eq!(*p.builds.lock().unwrap(), [true]);
    assert!(p.replies.lock().unwrap().is_empty());
}
#[tokio::test]
async fn history_failure_never_blames_provider() {
    let mut s = settings();
    s.config.limits.cooldown_seconds = 0;
    let engine = crate::engine::Engine::new(
        s,
        crate::store::Store::open(":memory:").unwrap(),
        client("unused".into(), "anthropic"),
    );
    let p = PlatformProbe {
        history_error: true,
        ..Default::default()
    };
    for _ in 0..3 {
        assert!(engine.run(&p, turn()).await.is_err());
    }
    assert!(p.dms.lock().unwrap().is_empty());
    assert_eq!(*p.notices.lock().unwrap(), [true; 3]);
    assert!(
        p.replies
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.starts_with("Sorry, something went wrong"))
    );
}
#[tokio::test]
async fn shutdown_does_not_report_a_spend_limit() {
    let engine = crate::engine::Engine::new(
        settings(),
        crate::store::Store::open(":memory:").unwrap(),
        client("unused".into(), "anthropic"),
    );
    engine.shutdown();
    let p = PlatformProbe::default();
    engine.run(&p, turn()).await.unwrap();
    let replies = p.replies.lock().unwrap();
    assert_eq!(replies.len(), 1);
    assert!(replies[0].contains("shutting down") && !replies[0].contains("limit"));
}
#[test]
fn repeated_function_names_and_unknown_stop() {
    let mut stream = Stream::default();
    for part in ["{", "}"] {
        let chunk = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"web_fetch","arguments":part}}]},"finish_reason":"pause_turn"}]});
        stream.line(&format!("data: {chunk}"), true).unwrap();
    }
    stream.finish(true);
    assert_eq!(stream.blocks[0]["name"], "web_fetch");
    assert_eq!(stream.stop, "end_turn");
}

#[tokio::test]
async fn deadline_preserves_partial_usage() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 8192];
        socket.read_exact(&mut buf[..1]).await.unwrap();
        let prefix = "HTTP/1.1 200 OK\r\nContent-Length: 10000\r\n\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"output_tokens\":1}}}\n";
        socket.write_all(prefix.as_bytes()).await.unwrap();
        sleep(Duration::from_secs(5)).await;
    });
    let s = settings();
    let t = s.tier(false, None);
    let db = Ledger(
        Default::default(),
        Some(Instant::now() + Duration::from_millis(500)),
        Default::default(),
    );
    let result = client(url, &t.provider)
        .run(
            &s.config,
            &t,
            &mut chain(),
            &db,
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(result, Outcome::Failed));
    assert_eq!(*db.0.lock().unwrap(), [Some(11)]);
    task.abort();
}
#[tokio::test]
async fn empty_search_reports_specific_tool_error() {
    let (url, job) = http::serve(vec![
        (
            200,
            events(
                json!({"type":"tool_use","id":"1","name":"web_search","input":{"query":"q"}}),
                "tool_use",
                json!({"output_tokens":1}),
            ),
        ),
        (
            200,
            json!({"results":[],"costDollars":{"total":0}}).to_string(),
        ),
        (
            200,
            events(
                json!({"type":"text","text":"none"}),
                "end_turn",
                json!({"output_tokens":2}),
            ),
        ),
    ])
    .await;
    let s = settings();
    let t = s.tier(false, None);
    let result = client(url, &t.provider)
        .run(
            &s.config,
            &t,
            &mut chain(),
            &Ledger::default(),
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(result, Outcome::Answer(_, true)));
    assert!(job.await.unwrap()[2].contains("No matching search results."));
}

#[tokio::test]
async fn missing_exa_cost_remains_unknown() {
    for path in ["search", "contents"] {
        let (url, job) = http::serve(vec![(
            200,
            json!({"results":[{"url":"https://example.org/"}]}).to_string(),
        )])
        .await;
        let (_, cost) = exa::post(&crate::http().unwrap(), &url, "test", path, &json!({}))
            .await
            .unwrap();
        assert_eq!(cost, None);
        job.await.unwrap();
    }
}

#[tokio::test]
async fn command_refresh_and_ledger_block_prevent_mutation() {
    for denied in [true, false] {
        let s = settings();
        let db = crate::store::Store::open(":memory:").unwrap();
        if !denied {
            db.change("block", "user", "1").unwrap();
        }
        let engine = crate::engine::Engine::new(s, db, client("unused".into(), "anthropic"));
        let p = PlatformProbe {
            denied,
            ..Default::default()
        };
        let mut r = turn();
        r.command = Some(crate::commands::Command::Setting(
            "presence".into(),
            Some("updated".into()),
        ));
        let _ = engine.run(&p, r).await;
        assert!(
            engine
                .store
                .lock()
                .unwrap()
                .setting("presence")
                .unwrap()
                .is_none()
        );
        assert!(p.replies.lock().unwrap().is_empty());
    }
}
#[test]
fn dense_sse_arrays_hit_the_limit_before_json_decoding() {
    let mut line = String::from("data: {\"type\":\"content_block_delta\",\"extra\":[");
    line.push_str(&"0,".repeat(20 * 1024 * 1024));
    // The missing closing brackets would be a syntax error after allocating the array.
    let mut stream = Stream::default();
    assert!(stream.line(&line, false).unwrap_err().is::<wire::Limit>());
    let text = r#"\"[,{"#.repeat(20_000);
    let block = json!({"type":"content_block_start","content_block":{"type":"text","text":text}});
    stream.line(&format!("data: {block}"), false).unwrap();
    assert_eq!(stream.text, text);
}
#[test]
fn malformed_blocks_and_excessive_arguments_fail_cleanly() {
    let mut stream = Stream::default();
    for block in [json!(1), json!(false), json!([]), V::Null] {
        assert!(
            stream
                .line(
                    &format!(
                        "data: {}",
                        json!({"type":"content_block_start","content_block":block})
                    ),
                    false
                )
                .is_err()
        );
    }
    let huge = json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"x".repeat(524289)}}]}}]});
    assert!(
        stream
            .line(&format!("data: {huge}"), true)
            .unwrap_err()
            .is::<wire::Limit>()
    );
    let mut stream = Stream::default();
    for i in 0..512 {
        let v = json!({"type":"content_block_start","index":i,"content_block":{"type":"text"}});
        stream.line(&format!("data: {v}"), false).unwrap();
    }
    assert!(
        stream
            .line(
                r#"data: {"type":"content_block_start","index":512,"content_block":{}}"#,
                false
            )
            .is_err()
    );
}
#[tokio::test]
async fn oversized_response_stops_without_retry() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let job = tokio::spawn(async move {
        let (mut io, _) = listener.accept().await.unwrap();
        let _ = io.read(&mut [0; 4096]).await.unwrap();
        io.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                48 * 1024 * 1024 + 1
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    });
    let s = settings();
    let result = client(url, "anthropic")
        .run(
            &s.config,
            &s.tier(false, None),
            &mut chain(),
            &Ledger::default(),
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(result, Outcome::Notice(note) if note.contains("size limit")));
    job.await.unwrap();
}
#[tokio::test]
async fn native_pdf_fits_in_a_single_sse_line() {
    let data = "a".repeat(2 * 1024 * 1024);
    let block = json!({"type":"web_fetch_tool_result","tool_use_id":"fetch",
        "content":{"type":"web_fetch_result","content":{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":data}}}});
    let (url, job) = http::serve(vec![(200, events(block.clone(), "end_turn", json!({})))]).await;
    let mut state = Stream::default();
    read(
        crate::http().unwrap().get(url).send().await.unwrap(),
        false,
        &mut state,
        "",
        &watch::channel(Frame::default()).0,
    )
    .await
    .unwrap();
    assert_eq!(state.blocks, [block]);
    job.await.unwrap();
}
#[test]
fn full_length_token_stream_fits_both_budgets() {
    let chunk = json!({"id":"chatcmpl-1234567890","object":"chat.completion.chunk","model":"deepseek-v4.1-flash",
        "choices":[{"index":0,"delta":{"reasoning_content":"word"},"finish_reason":null}]});
    let line = format!("data: {chunk}\r\n\r\n");
    assert!(line.len() * 128_000 <= RESPONSE_BYTES);
    let mut state = Stream::default();
    for _ in 0..128_000 {
        state.line(&line, true).unwrap();
    }
}
#[tokio::test]
async fn native_status_bypasses_text_throttle() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut rx) = watch::channel(Frame::default());
    let job = tokio::spawn(async move {
        let (mut io, _) = listener.accept().await.unwrap();
        let _ = io.read(&mut [0; 4096]).await.unwrap();
        io.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let blocks = [
            (json!({"type":"text","text":"Looking"}), ""),
            (
                json!({"type":"server_tool_use","name":"web_search","input":{"query":"query"}}),
                "searching",
            ),
            (
                json!({"type":"server_tool_use","name":"web_fetch","input":{"url":"https://example.org"}}),
                "reading",
            ),
        ];
        for (index, (block, expected)) in blocks.into_iter().enumerate() {
            let start = json!({"type":"content_block_start","index":index,"content_block":block});
            let stop = json!({"type":"content_block_stop","index":index});
            io.write_all(format!("data: {start}\n\ndata: {stop}\n\n").as_bytes())
                .await
                .unwrap();
            let frame = tokio::time::timeout(
                Duration::from_secs(2),
                rx.wait_for(|f| f.text == "Looking" && f.status.contains(expected)),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(frame.status.contains(expected));
        }
        io.write_all(b"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\ndata: {\"type\":\"message_stop\"}\n").await.unwrap();
    });
    read(
        crate::http().unwrap().get(url).send().await.unwrap(),
        false,
        &mut Stream::default(),
        "",
        &tx,
    )
    .await
    .unwrap();
    job.await.unwrap();
}
#[tokio::test]
async fn paused_pdf_uses_fetch_allowance_but_text_still_counts() {
    let mut s = settings();
    s.config.tools.provider = "anthropic".into();
    let t = s.tier(false, None);
    let data = "a".repeat(512 * 1024);
    let block = json!({"type":"web_fetch_tool_result","tool_use_id":"fetch",
        "content":{"type":"web_fetch_result","content":{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":data}}}});
    let (url, job) = http::serve(vec![
        (200, events(block.clone(), "pause_turn", json!({}))),
        (
            200,
            events(json!({"type":"text","text":"done"}), "end_turn", json!({})),
        ),
    ])
    .await;
    let mut ch = chain();
    let result = client(url, "anthropic")
        .run(
            &s.config,
            &t,
            &mut ch,
            &Ledger::default(),
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(result, Outcome::Answer(ref text, true) if text == "done"));
    let requests = job.await.unwrap();
    assert_eq!(http::body(&requests[1])["messages"][1]["content"][0], block);
    let allowance = s.config.tools.web_fetch.max_content_tokens;
    assert!((allowance..t.chain).contains(&ch.tokens));
    let mut body = body(&s.config, &t, &ch.messages, 0);
    body["messages"][0]["content"][0]["text"] = json!(data);
    assert!(estimate(&body, allowance) > t.max_request_tokens);
}
#[tokio::test]
async fn continuation_checks_request_budget_and_remaining_native_tools() {
    for limit in [true, false] {
        let mut s = settings();
        s.config.tools.provider = "anthropic".into();
        let mut t = s.tier(false, None);
        t.searches = 2;
        if limit {
            t.max_request_tokens = estimate(
                &body(&s.config, &t, &chain().messages, 0),
                s.config.tools.web_fetch.max_content_tokens,
            ) + 10;
        }
        let mut responses = vec![(
            200,
            events(
                json!({"type":"web_search_tool_result","tool_use_id":"a","content":[]}),
                "pause_turn",
                json!({"server_tool_use":{"web_search_requests":1}}),
            ),
        )];
        if !limit {
            responses.push((
                200,
                events(json!({"type":"text","text":"fine"}), "end_turn", json!({})),
            ));
        }
        let (url, job) = http::serve(responses).await;
        let result = client(url, "anthropic")
            .run(
                &s.config,
                &t,
                &mut chain(),
                &Ledger::default(),
                &watch::channel(Frame::default()).0,
            )
            .await;
        let requests = job.await.unwrap();
        if limit {
            assert!(matches!(result, Outcome::Notice(_)))
        } else {
            assert_eq!(http::body(&requests[1])["tools"][0]["max_uses"], 1);
        }
    }
}
#[tokio::test]
async fn body_limits_reject_length_and_chunked_excess() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for headers in [
        "Content-Length: 9\r\n\r\n123456789",
        "Transfer-Encoding: chunked\r\n\r\n4\r\n1234\r\n5\r\n56789\r\n0\r\n\r\n",
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let job = tokio::spawn(async move {
            let (mut io, _) = listener.accept().await.unwrap();
            let mut req = [0; 2048];
            let _ = io.read(&mut req).await.unwrap();
            io.write_all(format!("HTTP/1.1 200 OK\r\n{headers}").as_bytes())
                .await
                .unwrap();
        });
        let res = crate::http().unwrap().get(url).send().await.unwrap();
        assert!(crate::bounded_body(res, 8).await.is_err());
        job.await.unwrap();
    }
}

#[test]
fn request_ids_are_bounded_and_log_safe() {
    let mut headers = reqwest::header::HeaderMap::new();
    for value in ["a b".to_owned(), "secret=value".into(), "x".repeat(129)] {
        headers.insert("request-id", value.parse().unwrap());
        assert_eq!(request_id(&headers), None);
    }
    headers.insert("request-id", "abc-123".parse().unwrap());
    assert_eq!(request_id(&headers), Some("abc-123"));
}

#[tokio::test]
async fn persistent_history_overflow_sends_too_long_notice() {
    let engine = crate::engine::Engine::new(
        settings(),
        crate::store::Store::open(":memory:").unwrap(),
        client("unused".into(), "anthropic"),
    );
    let p = PlatformProbe {
        too_long: true,
        ..Default::default()
    };
    engine.run(&p, turn()).await.unwrap();
    assert_eq!(*p.builds.lock().unwrap(), [true, false]);
    assert!(p.replies.lock().unwrap()[0].contains("too long"));
}

#[tokio::test]
async fn paused_fetch_stays_available_until_result_arrives() {
    let mut s = settings();
    s.config.tools.provider = "anthropic".into();
    let mut t = s.tier(false, None);
    t.fetches = 1;
    let (url, job) = http::serve(vec![
        (
            200,
            events(
                json!({"type":"server_tool_use","name":"web_fetch","id":"a"}),
                "pause_turn",
                json!({}),
            ),
        ),
        (
            200,
            events(
                json!({"type":"web_fetch_tool_result","tool_use_id":"a","content":[]}),
                "pause_turn",
                json!({}),
            ),
        ),
        (
            200,
            events(
                json!({"type":"text","text":"answer"}),
                "end_turn",
                json!({}),
            ),
        ),
    ])
    .await;
    let result = client(url, "anthropic")
        .run(
            &s.config,
            &t,
            &mut chain(),
            &Ledger::default(),
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(result, Outcome::Answer(_, true)));
    let requests = job.await.unwrap();
    let fetch = |i: usize| {
        crate::array(&http::body(&requests[i])["tools"])
            .iter()
            .find(|v| v["name"] == "web_fetch")
            .map(|v| v["max_uses"].clone())
    };
    assert_eq!(fetch(1), Some(json!(1)));
    assert_eq!(fetch(2), None);
}

#[tokio::test]
async fn ledger_read_failure_warns_before_history_or_spending() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let db = crate::store::Store::open(&path).unwrap();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch("DROP TABLE usage")
        .unwrap();
    let engine = crate::engine::Engine::new(settings(), db, client("unused".into(), "anthropic"));
    let p = PlatformProbe::default();
    assert!(engine.run(&p, turn()).await.is_err());
    assert!(p.builds.lock().unwrap().is_empty());
    assert!(p.replies.lock().unwrap()[0].contains("couldn't check the spending limit"));
}

#[tokio::test]
async fn blocking_a_text_only_author_evicts_all_their_replays() {
    let engine = crate::engine::Engine::new(
        settings(),
        crate::store::Store::open(":memory:").unwrap(),
        client("unused".into(), "anthropic"),
    );
    let cache = &engine.settings.config.cache;
    for (author, answer) in [("2", "a"), ("2", "b"), ("3", "c")] {
        let mut ch = chain();
        ch.author(author, false);
        engine
            .replay
            .lock()
            .unwrap()
            .put(cache, ch, vec![answer.into()], "fp".into());
    }
    let mut cmd = turn();
    cmd.command = Some(crate::commands::Command::Change(
        "block".into(),
        "user".into(),
        "2".into(),
    ));
    engine.run(&PlatformProbe::default(), cmd).await.unwrap();
    let mut replay = engine.replay.lock().unwrap();
    for key in ["a", "b", "c"] {
        assert_eq!(replay.get(cache, key, "fp").is_some(), key == "c");
    }
}

#[tokio::test]
async fn payload_too_large_rebuilds_replay_and_keeps_paused_text() {
    let s = settings();
    let t = s.tier(false, None);
    let (url, job) = http::serve(vec![(413, "{\"error\":\"too large\"}".into())]).await;
    let mut replayed = chain();
    replayed.replayed = true;
    let out = client(url, "anthropic")
        .run(
            &s.config,
            &t,
            &mut replayed,
            &Ledger::default(),
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(out, Outcome::Rebuild));
    assert_eq!(job.await.unwrap().len(), 1);

    let (url, job) = http::serve(vec![
        (
            200,
            events(
                json!({"type":"text","text":"partial answer"}),
                "pause_turn",
                json!({"output_tokens":5}),
            ),
        ),
        (413, "{\"error\":\"too large\"}".into()),
    ])
    .await;
    let out = client(url, "anthropic")
        .run(
            &s.config,
            &t,
            &mut chain(),
            &Ledger::default(),
            &watch::channel(Frame::default()).0,
        )
        .await;
    assert!(matches!(
        out,
        Outcome::Answer(ref body, false)
            if body.contains("partial answer")
                && body.contains("The request reached its context limit.")
    ));
    assert_eq!(job.await.unwrap().len(), 2);
}
