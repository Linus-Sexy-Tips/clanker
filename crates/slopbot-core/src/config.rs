// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};
use url::Url;
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub owner_id: String,
    #[serde(skip)]
    pub matrix: bool,
    #[serde(skip)]
    pub admins: Vec<String>,
    pub api_url: String,
    pub allow_private_media: bool,
    pub gateway_url: Option<String>,
    pub timezone: String,
    pub data_dir: String,
    pub source_url: String,
    pub access: Access,
    pub guilds: BTreeMap<String, Guild>,
    pub dms: Dms,
    pub model: Model,
    pub tools: Tools,
    pub context: Context,
    pub cache: Cache,
    pub limits: Limits,
    pub pro: Pro,
    pub prices: BTreeMap<String, Prices>,
    pub replies: Replies,
    pub presence: Presence,
    pub log: Log,
    pub health: Health,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            owner_id: Default::default(),
            matrix: false,
            admins: vec![],
            allow_private_media: false,
            api_url: "https://api.fluxer.app/v1".into(),
            gateway_url: Default::default(),
            timezone: "UTC".into(),
            data_dir: "/data".into(),
            source_url: "https://github.com/Linus-Sexy-Tips/slopbot".into(),
            access: Default::default(),
            guilds: Default::default(),
            dms: Default::default(),
            model: Default::default(),
            tools: Default::default(),
            context: Default::default(),
            cache: Default::default(),
            limits: Default::default(),
            pro: Default::default(),
            prices: Default::default(),
            replies: Default::default(),
            presence: Default::default(),
            log: Default::default(),
            health: Default::default(),
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Access {
    pub users: Vec<String>,
    pub blocked_users: Vec<String>,
    pub guilds_leave_unlisted: bool,
}
impl Default for Access {
    fn default() -> Self {
        Self {
            users: Default::default(),
            blocked_users: Default::default(),
            guilds_leave_unlisted: true,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct Guild {
    pub everyone: bool,
    pub roles: Vec<String>,
    pub channels: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Dms {
    pub enabled: bool,
    pub groups: bool,
}
impl Default for Dms {
    fn default() -> Self {
        Self {
            enabled: true,
            groups: true,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Model {
    pub provider: String,
    pub name: Option<String>,
    pub effort: String,
    pub max_tokens: usize,
    pub system_prompt_file: String,
    pub personality: String,
}
impl Default for Model {
    fn default() -> Self {
        Self {
            provider: "anthropic".into(),
            name: Default::default(),
            effort: "medium".into(),
            max_tokens: 8000,
            system_prompt_file: Default::default(),
            personality: Default::default(),
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tools {
    pub provider: String,
    pub web_search: Search,
    pub web_fetch: Fetch,
}
impl Default for Tools {
    fn default() -> Self {
        Self {
            provider: "anthropic".into(),
            web_search: Default::default(),
            web_fetch: Default::default(),
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    pub enabled: bool,
    pub max_uses: usize,
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub user_location: Option<Location>,
}
impl Default for Search {
    fn default() -> Self {
        Self {
            enabled: true,
            max_uses: 3,
            allowed_domains: Default::default(),
            blocked_domains: Default::default(),
            user_location: Default::default(),
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct Location {
    pub city: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub timezone: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fetch {
    pub enabled: bool,
    pub max_uses: usize,
    pub max_content_tokens: usize,
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub citations: bool,
}
impl Default for Fetch {
    fn default() -> Self {
        Self {
            enabled: true,
            max_uses: 3,
            max_content_tokens: 10000,
            allowed_domains: Default::default(),
            blocked_domains: Default::default(),
            citations: true,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Context {
    pub max_messages: usize,
    pub max_chain_tokens: usize,
    pub max_request_tokens: usize,
    pub max_images: usize,
}
impl Default for Context {
    fn default() -> Self {
        Self {
            max_messages: 50,
            max_chain_tokens: 50000,
            max_request_tokens: 100000,
            max_images: 4,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cache {
    pub system_ttl: String,
    pub replay_ttl_seconds: usize,
    pub replay_max_mb: usize,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            system_ttl: "1h".into(),
            replay_ttl_seconds: 300,
            replay_max_mb: 64,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub enabled: bool,
    pub user_daily_usd: f64,
    pub monthly_usd: f64,
    pub notice: String,
    pub cooldown_seconds: usize,
    pub max_concurrent: usize,
    pub max_queue: usize,
    pub overrides: Vec<Override>,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            enabled: true,
            user_daily_usd: 5.0,
            monthly_usd: 100.0,
            notice: "reply".into(),
            cooldown_seconds: 5,
            max_concurrent: 4,
            max_queue: 8,
            overrides: Default::default(),
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Override {
    pub user: Option<String>,
    pub role: Option<String>,
    pub user_daily_usd: f64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Pro {
    pub enabled: bool,
    pub users: Vec<String>,
    pub roles: Vec<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: String,
    pub max_tokens: usize,
    pub web_search_max_uses: usize,
    pub web_fetch_max_uses: usize,
    pub max_chain_tokens: usize,
    pub max_request_tokens: usize,
    pub user_daily_usd: f64,
}
impl Default for Pro {
    fn default() -> Self {
        Self {
            enabled: Default::default(),
            users: Default::default(),
            roles: Default::default(),
            provider: Default::default(),
            model: Default::default(),
            effort: "high".into(),
            max_tokens: 16000,
            web_search_max_uses: 10,
            web_fetch_max_uses: 5,
            max_chain_tokens: 100000,
            max_request_tokens: 200000,
            user_daily_usd: 10.0,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Prices {
    pub input: f64,
    pub output: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_read: f64,
    pub long_context: Option<Long>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Long {
    pub threshold: usize,
    pub input: f64,
    pub output: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_read: f64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Replies {
    pub thread_after_chars: usize,
}
impl Default for Replies {
    fn default() -> Self {
        Self {
            thread_after_chars: 500,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Presence {
    pub status: String,
    pub custom_status: String,
}
impl Default for Presence {
    fn default() -> Self {
        Self {
            status: "online".into(),
            custom_status: "Mention SlopBot to ask".into(),
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    pub level: String,
}
impl Default for Log {
    fn default() -> Self {
        Self {
            level: "info".into(),
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct Health {
    pub ping_url: String,
    pub heartbeat_file: String,
}

pub fn id(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}
pub fn secret(name: &str) -> Result<String> {
    let direct = env::var(name).ok().filter(|s| !s.is_empty());
    let file = env::var(format!("{name}_FILE"))
        .ok()
        .filter(|s| !s.is_empty());
    ensure!(
        direct.is_none() || file.is_none(),
        "set only one of {name} and {name}_FILE"
    );
    let mut s = match file {
        Some(path) => fs::read_to_string(path)
            .with_context(|| crate::Startup(format!("cannot read {name}_FILE")))?,
        None => direct.unwrap_or_default(),
    };
    ensure!(!s.trim().is_empty(), "missing {name}");
    s.truncate(s.trim_end().len());
    s.drain(..s.len() - s.trim_start().len());
    Ok(s)
}
pub struct Settings {
    pub config: Config,
    pub zone: TimeZone,
    pub heartbeat: PathBuf,
    pub base: String,
    pub personality: String,
}
#[derive(Clone)]
pub struct Tier {
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub max_tokens: usize,
    pub searches: usize,
    pub fetches: usize,
    pub chain: usize,
    pub max_request_tokens: usize,
    pub system: String,
    pub fingerprint: String,
}
pub fn table(text: &str) -> Result<toml::Table> {
    toml::from_str(text).map_err(|e: toml::de::Error| {
        let offset = e.span().map_or(0, |s| s.start);
        let line = text[..text.floor_char_boundary(offset)]
            .bytes()
            .filter(|b| *b == b'\n')
            .count()
            + 1;
        anyhow::anyhow!("invalid TOML syntax near line {line}")
    })
}
pub fn decode<T: serde::de::DeserializeOwned>(value: toml::Value, prefix: &str) -> Result<T> {
    use serde::de::IntoDeserializer;
    serde_path_to_error::deserialize(value.into_deserializer()).map_err(|e| {
        // Serde includes values in type errors. Only copy field names.
        let message = e.inner().message();
        let missing = message
            .strip_prefix("missing field `")
            .and_then(|s| s.split_once('`'))
            .map(|(name, _)| name);
        let mut path = String::new();
        let segments = e.path().iter();
        for seg in segments {
            use serde_path_to_error::Segment;
            match seg {
                Segment::Map { key } => {
                    if !path.is_empty() {
                        path.push('.');
                    }
                    // Dynamic price keys are model IDs, not schema fields.
                    if path != "prices."
                        && (path != "guilds." || id(key))
                        && key.len() <= 128
                        && key
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || "_-!:.@/".contains(ch))
                    {
                        path.push_str(key);
                    } else {
                        path.push_str("<key>");
                    }
                }
                Segment::Seq { index } => path.push_str(&format!("[{index}]")),
                _ => break,
            }
        }
        let reason = if let Some(name) = missing {
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(name);
            "missing field"
        } else if message.starts_with("unknown field") {
            "unknown field"
        } else {
            "invalid value"
        };
        let field = format!("{prefix}{path}");
        anyhow::anyhow!("{}: {reason}", field.trim_end_matches('.'))
    })
}
impl Settings {
    pub fn parse(text: &str, dir: &Path) -> Result<Self> {
        let c = decode(table(text)?.into(), "")?;
        Self::validate(c, dir, id, id)
    }
    pub fn validate(
        mut c: Config,
        dir: &Path,
        id: fn(&str) -> bool,
        group_id: fn(&str) -> bool,
    ) -> Result<Self> {
        let zone = TimeZone::get(&c.timezone).context("timezone: unknown time zone")?;
        let owner = if c.matrix { "matrix.owner" } else { "owner_id" };
        ensure!(id(&c.owner_id), "{owner}: invalid ID");
        let prefix = if c.matrix { "matrix." } else { "" };
        for (key, g) in &c.guilds {
            let group = if c.matrix { "matrix.rooms" } else { "guilds" };
            ensure!(group_id(key), "{group}: invalid ID");
            for (field, values) in [("roles", &g.roles), ("channels", &g.channels)] {
                for (i, v) in values.iter().enumerate() {
                    ensure!(id(v), "{group}.{field}[{i}]: invalid ID");
                }
            }
        }
        for (field, values) in [
            ("access.users", &c.access.users),
            ("access.blocked_users", &c.access.blocked_users),
            ("pro.users", &c.pro.users),
            ("pro.roles", &c.pro.roles),
        ] {
            let prefix = if field.starts_with("access") {
                prefix
            } else {
                ""
            };
            for (i, v) in values.iter().enumerate() {
                ensure!(id(v), "{prefix}{field}[{i}]: invalid ID");
                ensure!(
                    field != "access.blocked_users" || *v != c.owner_id,
                    "{prefix}{field}[{i}]: cannot block owner"
                );
            }
        }
        for (key, raw, schemes) in [
            ("api_url", c.api_url.as_str(), ["http", "https"]),
            (
                "gateway_url",
                c.gateway_url
                    .as_deref()
                    .unwrap_or("wss://gateway.fluxer.app"),
                ["ws", "wss"],
            ),
        ] {
            let url = Url::parse(raw).with_context(|| format!("{key}: invalid URL"))?;
            ensure!(
                url.scheme() != schemes[0]
                    || matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
                "{key}: non-local Fluxer URLs must use {}://",
                schemes[1]
            );
            ensure!(
                schemes.contains(&url.scheme())
                    && url.username().is_empty()
                    && url.password().is_none()
                    && !raw.contains('@')
                    && url.host().is_some()
                    && !raw.contains(['?', '#']),
                "{key}: expected {} or {} endpoint without query or fragment",
                schemes[0],
                schemes[1]
            );
        }
        Url::parse(&c.source_url).context("source_url: invalid URL")?;
        ensure!(
            c.health.ping_url.is_empty()
                || Url::parse(&c.health.ping_url)
                    .is_ok_and(|u| matches!(u.scheme(), "http" | "https")),
            "health.ping_url: expected HTTP or HTTPS URL"
        );
        ensure!(!c.data_dir.is_empty(), "data_dir: cannot be empty");
        ensure!(
            matches!(c.log.level.as_str(), "debug" | "info" | "warn" | "error"),
            "log.level: expected debug, info, warn or error"
        );
        ensure!(
            matches!(
                c.presence.status.as_str(),
                "online" | "idle" | "dnd" | "invisible"
            ),
            "presence.status: expected online, idle, dnd or invisible"
        );
        let l = &c.limits;
        let money = |n| (0.0..=1_000_000.).contains(&n);
        for (key, value) in [
            ("limits.user_daily_usd", l.user_daily_usd),
            ("limits.monthly_usd", l.monthly_usd),
            ("pro.user_daily_usd", c.pro.user_daily_usd),
        ] {
            ensure!(money(value), "{key}: expected 0 to 1000000");
        }
        ensure!(
            matches!(l.notice.as_str(), "reply" | "dm"),
            "limits.notice: expected reply or dm"
        );
        for (i, o) in l.overrides.iter().enumerate() {
            ensure!(
                o.user.is_some() != o.role.is_some(),
                "limits.overrides[{i}]: specify exactly one of user or role"
            );
            for (key, v) in [("user", &o.user), ("role", &o.role)] {
                ensure!(
                    v.as_deref().is_none_or(id),
                    "limits.overrides[{i}].{key}: invalid ID"
                );
            }
            ensure!(
                money(o.user_daily_usd),
                "limits.overrides[{i}].user_daily_usd: expected 0 to 1000000"
            );
        }
        ensure!(
            matches!(c.cache.system_ttl.as_str(), "1h" | "5m"),
            "cache.system_ttl: expected 1h or 5m"
        );
        let (s, f) = (&c.tools.web_search, &c.tools.web_fetch);
        ensure!(
            matches!(c.tools.provider.as_str(), "anthropic" | "exa"),
            "tools.provider: expected anthropic or exa"
        );
        for (key, n, min, max) in [
            ("limits.cooldown_seconds", l.cooldown_seconds, 0, 3600),
            ("limits.max_concurrent", l.max_concurrent, 1, 64),
            ("limits.max_queue", l.max_queue, 0, 256),
            (
                "presence.custom_status",
                c.presence.custom_status.encode_utf16().count(),
                0,
                128,
            ),
            (
                "replies.thread_after_chars",
                c.replies.thread_after_chars,
                0,
                4000,
            ),
            (
                "cache.replay_ttl_seconds",
                c.cache.replay_ttl_seconds,
                0,
                86400,
            ),
            ("cache.replay_max_mb", c.cache.replay_max_mb, 1, 4096),
            ("context.max_messages", c.context.max_messages, 1, 200),
            ("context.max_images", c.context.max_images, 0, 20),
            (
                "model.personality",
                c.model.personality.encode_utf16().count(),
                0,
                2000,
            ),
            (
                "tools.web_fetch.max_content_tokens",
                f.max_content_tokens,
                1000,
                100000,
            ),
        ] {
            ensure!((min..=max).contains(&n), "{key}: expected {min} to {max}");
        }
        for (tool, a, b) in [
            ("web_search", &s.allowed_domains, &s.blocked_domains),
            ("web_fetch", &f.allowed_domains, &f.blocked_domains),
        ] {
            ensure!(
                a.is_empty() || b.is_empty(),
                "tools.{tool}.blocked_domains: conflicts with allowed_domains"
            );
            for (field, values) in [("allowed_domains", a), ("blocked_domains", b)] {
                ensure!(
                    values.len() <= 100,
                    "tools.{tool}.{field}: at most 100 domains"
                );
                for (i, d) in values.iter().enumerate() {
                    ensure!(
                        (1..=253).contains(&d.len()),
                        "tools.{tool}.{field}[{i}]: expected 1 to 253 bytes"
                    );
                }
            }
        }
        if let Some(loc) = &s.user_location {
            if let Some(z) = &loc.timezone {
                TimeZone::get(z)
                    .context("tools.web_search.user_location.timezone: unknown time zone")?;
            }
            for (k, v) in [("city", &loc.city), ("region", &loc.region)] {
                ensure!(
                    v.as_ref().is_none_or(|x| (1..=255).contains(&x.len())),
                    "tools.web_search.user_location.{k}: expected 1 to 255 bytes"
                );
            }
            ensure!(
                loc.country
                    .as_ref()
                    .is_none_or(|x| x.len() == 2 && x.bytes().all(|b| b.is_ascii_uppercase())),
                "tools.web_search.user_location.country: expected two uppercase letters"
            );
        }
        for (k, p) in &c.prices {
            ensure!(!k.is_empty(), "prices: empty model ID");
            let validate = |suffix: &str, values: [f64; 5]| -> Result<()> {
                for (key, n) in [
                    "input",
                    "output",
                    "cache_read",
                    "cache_write_5m",
                    "cache_write_1h",
                ]
                .into_iter()
                .zip(values)
                {
                    ensure!(
                        n.is_finite() && n >= 0.,
                        "prices{suffix}.{key}: expected finite nonnegative price"
                    );
                }
                Ok(())
            };
            validate(
                "",
                [
                    p.input,
                    p.output,
                    p.cache_read,
                    p.cache_write_5m,
                    p.cache_write_1h,
                ],
            )?;
            if let Some(v) = &p.long_context {
                ensure!(
                    v.threshold > 0,
                    "prices.long_context.threshold: must be positive"
                );
                validate(
                    ".long_context",
                    [
                        v.input,
                        v.output,
                        v.cache_read,
                        v.cache_write_5m,
                        v.cache_write_1h,
                    ],
                )?;
            }
        }
        let m = &mut c.model;
        let p = &mut c.pro;
        let pp = p.provider.get_or_insert(m.provider.clone());
        if m.name.is_none() && m.provider == "anthropic" {
            m.name = Some("claude-haiku-5-5".into())
        }
        if p.model.is_none() && (!p.enabled || pp == "anthropic") {
            p.model = Some("claude-sonnet-5-5".into())
        }
        for (tier, provider, name, effort, max, chain, request, search, fetch, active) in [
            (
                "model",
                &m.provider,
                &m.name,
                &m.effort,
                m.max_tokens,
                c.context.max_chain_tokens,
                c.context.max_request_tokens,
                s.max_uses,
                f.max_uses,
                true,
            ),
            (
                "pro",
                &*pp,
                &p.model,
                &p.effort,
                p.max_tokens,
                p.max_chain_tokens,
                p.max_request_tokens,
                p.web_search_max_uses,
                p.web_fetch_max_uses,
                p.enabled,
            ),
        ] {
            ensure!(
                matches!(
                    provider.as_str(),
                    "anthropic" | "opencode-go" | "opencode-zen" | "neuralwatt" | "lyber"
                ),
                "{tier}.provider: unsupported provider"
            );
            ensure!(
                matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh" | "max"),
                "{tier}.effort: unsupported effort"
            );
            let pro = tier == "pro";
            let ctx = if pro { "pro" } else { "context" };
            let field = if pro { "pro.model" } else { "model.name" };
            let name = name
                .as_deref()
                .filter(|n| !n.is_empty())
                .with_context(|| format!("{field}: model ID required"))?;
            ensure!(
                (1024..=128000).contains(&max),
                "{tier}.max_tokens: expected 1024 to 128000"
            );
            ensure!(
                (1000..=900000).contains(&chain),
                "{ctx}.max_chain_tokens: expected 1000 to 900000"
            );
            ensure!(
                (10000..=1000000).contains(&request),
                "{ctx}.max_request_tokens: expected 10000 to 1000000"
            );
            for (key, n) in [("web_search", search), ("web_fetch", fetch)] {
                let path = if pro {
                    format!("pro.{key}_max_uses")
                } else {
                    format!("tools.{key}.max_uses")
                };
                ensure!((1..=10).contains(&n), "{path}: expected 1 to 10");
            }
            if !active {
                continue;
            }
            ensure!(
                3000 + chain
                    + usize::from(s.enabled) * search * 4000
                    + usize::from(f.enabled) * fetch * f.max_content_tokens
                    <= request,
                "{ctx}.max_request_tokens: too small for max_chain_tokens and web budgets"
            );
            ensure!(
                provider == "anthropic" || c.tools.provider == "exa" || !(s.enabled || f.enabled),
                "tools.provider: use Exa for non-Anthropic models"
            );
            ensure!(
                provider != "anthropic" || crate::spend::prices(&c.prices, name).is_some(),
                "{field}: missing model prices"
            );
            ensure!(
                name != "claude-haiku-5-5"
                    || c.prices.get(name).is_none_or(|r| r.long_context.is_some()),
                "prices.long_context: required for Haiku"
            );
        }
        let base = if c.model.system_prompt_file.is_empty() {
            include_str!("prompt.txt").trim().into()
        } else {
            fs::read_to_string(dir.join(&c.model.system_prompt_file))
                .context(crate::Startup(
                    "model.system_prompt_file: unable to read prompt".into(),
                ))?
                .trim()
                .to_owned()
        };
        ensure!(
            !base.is_empty(),
            "model.system_prompt_file: empty system prompt"
        );
        let personality = if c.model.personality.trim().is_empty() {
            include_str!("personality.txt").trim()
        } else {
            c.model.personality.trim()
        }
        .into();
        let heartbeat = if c.health.heartbeat_file.is_empty() {
            Path::new(&c.data_dir).join("heartbeat")
        } else {
            dir.join(&c.health.heartbeat_file)
        };
        Ok(Self {
            config: c,
            zone,
            base,
            personality,
            heartbeat,
        })
    }
    pub fn tier(&self, pro: bool, personality: Option<&str>) -> Tier {
        let c = &self.config;
        let m = &c.model;
        let p = &c.pro;
        let s = &c.tools.web_search;
        let f = &c.tools.web_fetch;
        let (provider, model, effort, max_tokens, chain, search, fetch) = if pro {
            (
                p.provider.clone().unwrap(),
                p.model.clone().unwrap(),
                p.effort.clone(),
                p.max_tokens,
                p.max_chain_tokens,
                p.web_search_max_uses,
                p.web_fetch_max_uses,
            )
        } else {
            (
                m.provider.clone(),
                m.name.clone().unwrap(),
                m.effort.clone(),
                m.max_tokens,
                c.context.max_chain_tokens,
                s.max_uses,
                f.max_uses,
            )
        };
        let mut system = self.base.clone();
        let mut parts = vec![];
        if s.enabled {
            parts.push(format!(
                "run up to {search} web search{}",
                if search == 1 { "" } else { "es" }
            ))
        }
        if f.enabled {
            parts.push(format!(
                "fetch up to {fetch} page{}",
                if fetch == 1 { "" } else { "s" }
            ))
        }
        if !parts.is_empty() {
            system += &format!(
                "\n\n## Web budget\n\nFor each answer you can {}. Calls past that fail, so plan your lookups to fit: start with the ones most likely to settle the question, skip ones that would repeat what you already have, and once the budget is used up, answer with what you found.",
                parts.join(" and ")
            );
            if c.tools.provider == "exa" {
                system += " Results are numbered like [1]; cite the ones you use inline with [1] and don't add your own list of links."
            }
        }
        system += &format!(
            "\n\n## Personality and style\n\n{}",
            personality.unwrap_or(&self.personality).trim()
        );
        use sha2::{Digest, Sha256};
        let fingerprint = hex::encode(Sha256::digest(
            serde_json::to_vec(&(
                &provider,
                &model,
                &effort,
                max_tokens,
                &system,
                &c.tools,
                &c.cache.system_ttl,
            ))
            .unwrap(),
        ));
        Tier {
            provider,
            model,
            effort,
            max_tokens,
            chain,
            max_request_tokens: if pro {
                p.max_request_tokens
            } else {
                c.context.max_request_tokens
            },
            searches: if s.enabled { search } else { 0 },
            fetches: if f.enabled { fetch } else { 0 },
            system,
            fingerprint,
        }
    }
}
