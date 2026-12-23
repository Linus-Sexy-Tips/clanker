// SPDX-License-Identifier: AGPL-3.0-or-later

use slopbot_core::{
    commands::{Command, execute, parse, target},
    config::{Cache, Config, Settings},
    exa::{Web, valid},
    json,
    render::{Sources, split, units},
    replay::{Chain, Replay, session},
    spend::*,
    store::{Row, Store},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};
fn load(extra: &str) -> Settings {
    Settings::parse(&format!("owner_id='1'\n{extra}"), Path::new("/config")).unwrap()
}
#[test]
fn example_and_defaults() {
    let a = Settings::parse(
        include_str!("../../../slopbot-fluxer.example.toml"),
        Path::new("/config"),
    )
    .unwrap();
    let b = load("");
    assert_eq!(
        a.tier(false, None).fingerprint,
        b.tier(false, None).fingerprint
    );
    assert_eq!(b.tier(false, None).model, "claude-haiku-5-5");
    assert_eq!(b.tier(true, None).model, "claude-sonnet-5-5");
    assert!(b.config.limits.enabled);
    assert_eq!(b.heartbeat, Path::new("/data/heartbeat"));
    assert_eq!(b.config.presence.custom_status, "Mention SlopBot to ask");
    assert_eq!(
        b.config.source_url,
        "https://github.com/Linus-Sexy-Tips/slopbot"
    );
    assert_eq!(a.config.source_url, b.config.source_url);
    assert!(b.base.starts_with("You are SlopBot,"));
}
#[test]
fn invalid_configs() {
    for extra in [
        "[limits]\ntypo=true",
        "[model]\nprovider='opencode-go'",
        "[model]\nname='no-price'",
        "[access]\nblocked_users=['1']",
        "[context]\nmax_chain_tokens=95000",
        "[tools.web_search]\nallowed_domains=['x']\nblocked_domains=['y']",
        "[cache]\nreplay_max_mb=0",
        "[pro]\nenabled=true\nprovider='neuralwatt'",
        "[[limits.overrides]]\nuser='2'\nrole='3'\nuser_daily_usd=1",
        "timezone='bad/zone'",
    ] {
        assert!(
            Settings::parse(&format!("owner_id='1'\n{extra}"), Path::new(".")).is_err(),
            "{extra}"
        )
    }
}
#[test]
fn config_relative_paths_and_tiers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("base"), "custom").unwrap();
    let s=Settings::parse("owner_id='1'\n[model]\nprovider='opencode-zen'\nname='m'\nsystem_prompt_file='base'\n[pro]\nenabled=true\nmodel='m2'\n[health]\nheartbeat_file='health'\n[tools]\nprovider='exa'",dir.path()).unwrap();
    assert_eq!(s.heartbeat, dir.path().join("health"));
    let t = s.tier(true, Some("friendly"));
    assert!(t.system.starts_with("custom") && t.system.ends_with("friendly"));
    assert_eq!(t.provider, "opencode-zen");
    assert_eq!((t.max_tokens, t.searches, t.fetches), (16000, 10, 5));
}
#[test]
fn vancouver_midnights() {
    let zone = load("timezone='America/Vancouver'").zone;
    for ymd in [
        "2026-04-01",
        "2026-11-02",
        "2026-12-31",
        "2027-01-01",
        "2027-07-01",
        "2030-12-01",
    ] {
        let date = |time: &str| {
            format!("{ymd}T{time}Z")
                .parse::<jiff::Timestamp>()
                .unwrap()
                .to_zoned_datetime(zone.clone())
                .date()
                .to_string()
        };
        assert_ne!(date("06:59:59"), ymd);
        assert_eq!(date("07:00:00"), ymd)
    }
}
#[test]
fn model_cost_boundaries() {
    let p = prices(&Default::default(), "claude-haiku-5-5");
    for (n, cost) in [(100000, 10000), (100001, 50001)] {
        assert_eq!(
            Usage::parse(
                "anthropic",
                &json!({"input_tokens":n,"output_tokens":0}),
                p.clone()
            )
            .1,
            Some(cost)
        );
    }
    let (u, cost) = Usage::parse(
        "anthropic",
        &json!({"input_tokens":0,"output_tokens":1,"cache_creation_input_tokens":50,"cache_creation":{"ephemeral_1h_input_tokens":20,"ephemeral_5m_input_tokens":1},"server_tool_use":{"web_search_requests":2}}),
        p,
    );
    assert_eq!((u.long, u.short, cost), (20, 30, Some(20009)));
    assert_eq!(micros(&json!(0.000003), &json!(0.000007)), Some(10));
    assert_eq!(micros(&json!(-1), &json!(0)), None);
    assert_eq!(micros(&json!(0), &json!(0)), Some(0));
}
#[test]
fn metadata_and_no_fallback() {
    let (u, cost) = Usage::parse(
        "opencode-go",
        &json!({"opencode":{"tokens":{"input":20,"output":11,"cache_read":55,"cache_write_5m":3},"allowance":0.07},"cost":0.000001}),
        None,
    );
    assert_eq!(
        (u.input, u.output, u.read, u.short, cost),
        (20, 11, 55, 3, Some(70001))
    );
    let (u, cost) = Usage::parse(
        "neuralwatt",
        &json!({"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":8,"created_cache_tokens":7}}),
        None,
    );
    assert_eq!((u.input, u.read, u.short, cost), (0, 8, 2, None));
}
#[test]
fn caps_disabled_preserve_spend_and_omit_marks() {
    let mut db = Store::open(":memory:").unwrap();
    let day = "2026-12-22";
    let mut c = load("[limits]\nenabled=false\nmonthly_usd=1\nuser_daily_usd=0").config;
    db.write(Row {
        ts: 1,
        user: "5".into(),
        day: day.into(),
        usage: Usage {
            cost: 900000,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();
    assert_eq!(db.totals("5", day).unwrap(), (900000, 900000));
    assert_eq!(blocked(&db, &c, "5", day, 0).unwrap(), None);
    assert_eq!(percent(&db, &c, day, 900000).unwrap(), None);
    c.limits.enabled = true;
    assert_eq!(blocked(&db, &c, "5", day, 0).unwrap(), Some("daily"));
    for (cost, expected) in [
        (900000, Some(80)),
        (950000, None),
        (1000000, Some(100)),
        (1100000, None),
    ] {
        assert_eq!(percent(&db, &c, day, cost).unwrap(), expected)
    }
    c.limits.monthly_usd = 0.;
    assert_eq!(blocked(&db, &c, "1", day, 10).unwrap(), Some("monthly"))
}
#[test]
fn permission_precedence_and_override_caps() {
    let s = load(
        "[access]\nusers=['4']\nblocked_users=['3']\n[guilds.7]\neveryone=true\nroles=['9']\n[pro]\nenabled=true\nroles=['9']\n[[limits.overrides]]\nrole='9'\nuser_daily_usd=15",
    );
    let c = &s.config;
    let db = Store::open(":memory:").unwrap();
    let roles = ["9".into()];
    let p = db.policy(c).unwrap();
    assert!(p.allowed(c, "2", Some("7"), &[]));
    assert!(!p.allowed(c, "2", None, &roles));
    assert!(!p.allowed(c, "3", Some("7"), &roles));
    assert_eq!(daily(c, "2", &roles, p.pro(c, "2", &roles)), 15000000);
    db.change("revoke", "community", "7").unwrap();
    db.change("remove", "user", "2").unwrap();
    db.change("revoke", "user", "4").unwrap();
    let p = db.policy(c).unwrap();
    assert!(!p.allowed(c, "2", Some("7"), &[]));
    assert!(!p.pro(c, "2", &roles));
    assert!(p.allowed(c, "4", Some("7"), &roles));
    assert!(!p.allowed(c, "4", None, &[]));
}
#[test]
fn operator_commands_and_audit() {
    let s = load("[pro]\nenabled=true\n[guilds.7]");
    let db = Store::open(":memory:").unwrap();
    let run = |user: &str, raw: &str| {
        execute(
            &s,
            &db,
            user,
            &[],
            parse(raw, true, target).unwrap(),
            &slopbot_core::commands::StatusContext {
                connection: "connected".into(),
                uptime_secs: 632,
                group_names: [("7".into(), "Test Guild".into())].into(),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let help = run("1", "help").text;
    assert!(
        help.contains("**SlopBot** is an AI assistant: a bot, not a person.")
            && help.contains("\n- Mention me with a question")
            && help.contains("\nOwner commands:\n- `personality`:")
            && help.contains(&format!(
                "Source code (AGPL-3.0): <{}>",
                s.config.source_url
            ))
    );
    run("1", "admin add user <@!2>");
    assert!(run("2", "grant community 7").audit);
    assert!(!run("2", "revoke user 1").audit);
    assert!(!run("2", "pro add user 2").audit);
    assert!(run("2", "personality reset").text.contains("owner"));
    assert!(run("2", "block user 4").audit);
    assert!(db.policy(&s.config).unwrap().blocked.contains("4"));
    run("2", "unblock user 4");
    run("2", "pro add role <@&9>");
    run("2", "grant user 4");
    run("2", "revoke user 4");
    run("1", "personality set Keep\n  spaces");
    assert_eq!(
        run("1", "personality").text,
        "**Personality and style** (custom):\n> Keep\n>   spaces"
    );
    assert_eq!(
        run("1", "presence set hello   there").presence.unwrap(),
        "hello there"
    );
    assert_eq!(run("1", "presence clear").presence.unwrap(), "");
    assert_eq!(
        run("1", "presence reset").presence.unwrap(),
        s.config.presence.custom_status
    );
    let status = run("1", "status").text;
    assert!(
        status.contains("**SlopBot ")
            && status.contains("up 10 min, gateway connected")
            && status.contains("Communities: Test Guild (7)")
            && status.contains(
                "Cache today: n/a of prompt tokens read from cache (0 read, 0 written, 0 uncached)"
            )
            && status.contains("Requests: 0 running, 0 waiting. Replay cache: 0 turns.")
    );
    for cmd in [
        "usage",
        "usage all",
        "reset 2",
        "pro",
        "access",
        "status",
        "pro remove role 9",
        "admin remove user 2",
    ] {
        assert!(!run("1", cmd).text.is_empty())
    }
    assert!(!db.policy(&s.config).unwrap().admins.contains("2"));
    assert_eq!(
        parse("grant role <@3>", true, target),
        Some(Command::Invalid)
    );
    assert!(parse("admin advice", true, target).is_none());
    assert!(parse("grant user 4", false, target).is_none());
}
#[test]
fn replay_exact_append_invalidation_and_lifetime() {
    let mut r = Replay::default();
    let c = Cache::default();
    let ch = Chain {
        messages: vec![
            json!({"role":"assistant","content":[{"type":"thinking","signature":"exact"}]}),
        ],
        session: session("1"),
        ids: vec!["1".into()],
        ..Default::default()
    };
    r.put(&c, ch.clone(), vec!["2".into(), "3".into()], "a".into());
    assert!(r.get(&c, "2", "b").is_none());
    let hit = r.get(&c, "3", "a").unwrap();
    assert_eq!(hit.messages, ch.messages);
    assert!(hit.replayed);
    r.put(&c, (*hit).clone(), vec!["4".into()], "a".into());
    r.invalidate("1");
    assert!(r.get(&c, "4", "a").is_none());
    r.put(
        &c,
        Chain {
            created: Instant::now() - Duration::from_secs(1201),
            ..ch
        },
        vec!["5".into()],
        "a".into(),
    );
    assert!(r.get(&c, "5", "a").is_none())
}
#[test]
fn exa_domain_and_provenance() {
    let rules = ["*.bücher.example/docs".into()];
    assert!(valid("https://a.xn--bcher-kva.example/docs/a", &rules, &[]).is_some());
    for u in [
        "https://bücher.example/docs/%2e%2e/x",
        "https://bücher.example/docs2",
        "http://10.0.0.1",
        "https://user@bücher.example/docs",
        "file:///tmp/a",
    ] {
        assert!(valid(u, &rules, &[]).is_none())
    }
    assert!(valid("https://bücher.example/docs/a", &[], &rules).is_none());
    let mut tools = Config::default().tools;
    tools.provider = "exa".into();
    let mut web = Web::new(
        &slopbot_core::exa::user_urls("https://human.example/path."),
        &[],
        1,
        3,
    );
    for (url, ok) in [
        ("https://model.example", false),
        ("https://page.example", false),
        ("https://human.example/path#section", true),
        ("https://human.example/path", true),
    ] {
        assert_eq!(
            web.request(&tools, &json!({"name":"web_fetch","input":{"url":url}}))
                .is_ok(),
            ok
        )
    }
}
#[test]
fn utf16_and_fences() {
    let input = format!("\x60\x60\x60rs\n{}\n\x60\x60\x60", "🙂".repeat(6200));
    let parts = split(&input, 4000);
    assert_eq!(parts.len(), 4);
    assert!(parts.iter().all(|p| units(p) <= 4000
        && p.starts_with("\x60\x60\x60rs")
        && p.ends_with("\x60\x60\x60")));
    assert_eq!(parts.join("").matches('🙂').count(), 6200);
    assert!(split(" \n", 4000).is_empty())
}
#[test]
fn exa_citations_exclude_code_and_links() {
    let mut s = Sources::default();
    s.add("https://a.example/", "A");
    s.add("https://b.example/", "B");
    s.add("https://c.example/", "C");
    let text = s.finish("First [3], [1][1], \x60[2]\x60, arr[2], [2](https://x.example).");
    assert!(text.starts_with("First [1], [2], \x60[2]\x60"));
    assert!(!text.contains("b.example"));
    assert!(text.contains("1. [C](<https://c.example/>)"))
}
#[test]
fn anthropic_citation_and_document_index() {
    let mut s = Sources::default();
    let mut text = String::new();
    s.collect(&[json!({"type":"web_fetch_tool_result","content":{"url":"https://example.org","content":{"title":"Doc"}}}),json!({"type":"text","text":"yes ","citations":[{"document_index":0,"document_title":"Doc"},{"url":"https://example.org/"}]})],&mut text);
    assert_eq!(
        s.finish(&text),
        "yes [1]\n\n**Sources**\n1. [Doc](<https://example.org/>)"
    );
}

#[test]
fn default_personality_matches_v091() {
    let s = load("");
    assert_eq!(
        s.personality,
        "- Write for a chat window: short, direct and conversational. Lead with the answer. Expand only when the question needs it or someone asks for detail.\n- If a question is ambiguous, answer the most likely reading and mention the assumption briefly, instead of asking several clarifying questions.\n- If you don't know something and can't find it, say so."
    );
    assert!(s.tier(false, None).system.ends_with(&s.personality));
}
#[test]
fn path_errors_exclude_values() {
    for (extra, key) in [
        ("[limits]\nmax_queue=257", "limits.max_queue"),
        ("[tools.web_fetch]\nmax_uses=11", "tools.web_fetch.max_uses"),
        ("[model]\nmax_tokens='sensitive'", "model.max_tokens"),
        ("[pro]\nunknown=true", "pro.unknown: unknown field"),
        ("[model]\nnmae='sensitive'", "model.nmae: unknown field"),
        (
            "[[limits.overrides]]\nuser='2'",
            "limits.overrides[0].user_daily_usd: missing field",
        ),
        ("[guilds.123]\neveryone='sensitive'", "guilds.123.everyone"),
        (
            "api_url='http://sensitive.example'",
            "non-local Fluxer URLs must use https://",
        ),
        (
            "gateway_url='ws://sensitive.example'",
            "non-local Fluxer URLs must use wss://",
        ),
        (
            "[[limits.overrides]]\nuser='no'\nuser_daily_usd=3",
            "limits.overrides[0].user",
        ),
    ] {
        let e = Settings::parse(&format!("owner_id='1'\n{extra}"), Path::new("."))
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains(key) && !e.contains("sensitive"), "{e}");
    }
}
#[test]
fn token_rates_require_explicit_fallback() {
    let rates = prices(&Default::default(), "claude-sonnet-5-5");
    for (provider, usage) in [
        (
            "opencode-go",
            json!({"opencode":{"tokens":{"input":1,"output":2}}}),
        ),
        ("opencode-zen", json!({"input_tokens":1,"output_tokens":2})),
        (
            "neuralwatt",
            json!({"prompt_tokens":1,"completion_tokens":2}),
        ),
        ("lyber", json!({"prompt_tokens":1,"completion_tokens":2})),
    ] {
        assert_eq!(Usage::parse(provider, &usage, None).1, None);
        assert_eq!(Usage::parse(provider, &usage, rates.clone()).1, Some(22));
    }
}
#[test]
fn late_cache_put_does_not_revive_deleted_input_or_output() {
    let c = Cache::default();
    for id in ["question", "answer"] {
        let mut r = Replay::default();
        let in_flight = Chain {
            ids: vec!["question".into()],
            ..Default::default()
        };
        r.invalidate(id);
        r.put(&c, in_flight, vec!["answer".into()], "fp".into());
        assert!(r.get(&c, "answer", "fp").is_none());
    }
}
#[test]
fn punctuation_domain_policy_budget_and_fetch_citations() {
    let mut tools = load("[tools]\nprovider='exa'\n[tools.web_fetch]\ncitations=false")
        .config
        .tools;
    let mut web = Web::new(
        &slopbot_core::exa::user_urls(
            "HTTPS://a.example/a? https://a.example/b: (https://a.example/c). [https://a.example/d](https://a.example/e) <https://a.example/f>",
        ),
        &[],
        1,
        6,
    );
    assert!(
        web.request(&tools, &json!({"name":"web_search","input":{"query":" "}}))
            .is_err()
    );
    assert_eq!(web.search, 1);
    let fetch =
        |s: &str| json!({"name":"web_fetch","input":{"url":format!("https://a.example/{s}")}});
    assert!(
        web.request(&tools, &fetch("unknown"))
            .unwrap_err()
            .contains("exact URL")
    );
    assert_eq!(web.fetch, 6);
    for name in ["a", "b", "c", "d", "e", "f"] {
        web.request(&tools, &fetch(name)).unwrap();
    }
    assert!(
        web.request(&tools, &fetch("a"))
            .unwrap_err()
            .contains("remaining")
    );
    let content = web.results(
        &tools,
        "contents",
        &json!({}),
        &json!({"results":[{"url":"https://a.example/a","text":"page"}]}),
    );
    assert!(!content.contains("[1]"));
    assert_eq!(web.sources.finish("answer"), "answer");
    tools
        .web_fetch
        .blocked_domains
        .push("a.example/private".into());
    assert!(
        valid(
            "https://a.example/%2570rivate/a",
            &[],
            &tools.web_fetch.blocked_domains
        )
        .is_none()
    );
}
#[test]
fn incomplete_citations_and_overflow_do_not_alias() {
    let mut sources = Sources::default();
    for i in 1..=11 {
        sources.add(&format!("https://s.example/{i}"), &format!("link{i}"));
    }
    let text = sources.with_note(
        "[11] [2] [3] [4] [5] [6] [7] [8] [9] [10] [1]\n\x60\x60\x60\x60rs\nx",
        "cut",
    );
    assert!(text.contains("x\n\x60\x60\x60\x60\n\n_(cut)_\n\n**Sources**"));
    assert_eq!(text.matches("[1]").count(), 1);
    assert!(text.contains("1. [link11]") && !text.contains("[link1]"));
}
#[test]
fn fence_width_and_single_line_blocks() {
    let input = format!(
        "\x60\x60\x60x\x60\x60\x60\n{}\n\x60\x60\x60\x60rs\n{}\n\x60\x60\x60\x60",
        "a".repeat(65),
        "🙂".repeat(100)
    );
    let parts = split(&input, 40);
    assert_eq!(parts.join("").matches('🙂').count(), 100);
    assert!(parts.iter().all(|p| units(p) <= 40));
    assert_eq!(parts.join("").matches("\x60\x60\x60x").count(), 1);
    assert!(
        parts
            .iter()
            .filter(|p| p.contains('🙂'))
            .all(|p| p.ends_with("\x60\x60\x60\x60"))
    );
}
#[test]
fn role_grants_do_not_imply_dm_and_usage_names_reset() {
    let s = load("[guilds.7]\nroles=['3']");
    let db = Store::open(":memory:").unwrap();
    let run = |user: &str, k: &str| {
        execute(
            &s,
            &db,
            user,
            &["3".into()],
            Command::Basic(k.into()),
            &slopbot_core::commands::StatusContext::default(),
        )
        .unwrap()
        .text
    };
    assert!(!run("2", "help").contains("DM me"));
    assert!(run("1", "access").contains("<@&3>"));
    assert!(run("1", "usage").contains("Monthly reset"));
    assert!(run("1", "help").contains("DM me"));
}
#[test]
fn shared_burst_window_and_image_limits() {
    let t = tokio::time::Instant::now();
    for (last, expected) in [(0, 3), (14, 15)] {
        assert_eq!(
            slopbot_core::batch_deadline(t, t + Duration::from_secs(last)),
            t + Duration::from_secs(expected)
        );
    }
    assert!(!slopbot_core::image::supported(
        "image/jpeg",
        &json!(10),
        &json!(1),
        &json!(1),
        0
    ));
}

#[test]
fn ambiguous_paths_only_matter_for_applicable_path_rules() {
    for url in [
        "https://a.example/docs/100%25",
        "https://a.example/docs/caf%E9",
    ] {
        assert!(valid(url, &[], &[]).is_some());
        assert!(valid(url, &["a.example".into()], &["b.example/private".into()]).is_some());
        assert!(valid(url, &["a.example/docs".into()], &[]).is_none());
        assert!(valid(url, &[], &["a.example/private".into()]).is_none());
    }
}

#[test]
fn nested_shorter_fence_does_not_end_citation_protection() {
    let mut sources = Sources::default();
    sources.add("https://one.example/", "One");
    sources.add("https://two.example/", "Two");
    let code = "\x60\x60\x60\x60md\n\x60\x60\x60\n[1]\n\x60\x60\x60\n\x60\x60\x60\x60";
    let text = sources.finish(&format!("[2]\n{code}\n[1]"));
    assert!(text.starts_with(&format!("[1]\n{code}\n[2]")));
}

#[test]
fn endpoints_and_diagnostics_reject_unsafe_values() {
    for raw in [
        "api_url='http://remote.example'",
        "api_url='https://sensitive@remote.example'",
        "gateway_url='ws://remote.example'",
        "[guilds.sensitive]\neveryone=true",
        "[prices.sensitive]\ninput='sensitive'",
        "typo='sensitive'",
    ] {
        let err = Settings::parse(&format!("owner_id='1'\n{raw}"), Path::new("."))
            .err()
            .unwrap();
        assert!(!err.to_string().contains("sensitive"), "{err}");
    }
    assert!(
        Settings::parse(
            "owner_id='1'\napi_url='http://[::1]'\ngateway_url='ws://localhost'",
            Path::new(".")
        )
        .is_ok()
    );
}
#[test]
fn closing_tags_are_escaped_for_both_platforms() {
    for tag in [
        "</message>",
        "</MESSAGE >",
        "</ \tMessage foo>",
        "</\nmessage>",
    ] {
        assert!(slopbot_core::escape_message(tag).starts_with(r"<\/"));
    }
}
#[test]
fn release_verifies_before_publishing_and_rejects_bad_digests() {
    use std::process::Command;
    let workflow = include_str!("../../../.github/workflows/release.yml");
    assert!(workflow.contains("uses: ./.github/workflows/ci.yml"));
    assert!(workflow.contains("native:\n    needs: verify"));
    assert!(workflow.contains("arch: [amd64, arm64]"));
    assert!(workflow.contains("image: [slopbot-fluxer, slopbot-matrix]"));
    assert!(workflow.contains("matrix.arch }}.spdx.json"));
    assert!(
        include_str!("../../../docs/deploy.md").contains("four SPDX software bills of materials")
    );
    let script = workflow
        .split("      - id: index\n        run: |\n")
        .nth(1)
        .unwrap()
        .split("          version=")
        .next()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    for arch in ["amd64", "arm64"] {
        std::fs::write(dir.path().join(format!("test-{arch}.spdx.json")), "{}").unwrap();
    }
    std::fs::write(
        dir.path().join("amd64"),
        format!("sha256:{}\n", "a".repeat(64)),
    )
    .unwrap();
    let good = format!("sha256:{}\n", "b".repeat(64));
    for (digest, ok) in [
        (good.clone(), true),
        (format!("{good}extra"), false),
        ("sha256:bad\n".into(), false),
        (good.replace('b', "z"), false),
    ] {
        std::fs::write(dir.path().join("arm64"), digest).unwrap();
        assert_eq!(
            Command::new("bash")
                .args(["-ec", script])
                .env("NAME", "test")
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success(),
            ok
        );
    }
}
