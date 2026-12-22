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
            api_url: "https://api.fluxer.app/v1".into(),
            gateway_url: Default::default(),
            timezone: "UTC".into(),
            data_dir: "/data".into(),
            source_url: "https://github.com/Linus-Sexy-Tips/clanker".into(),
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
            custom_status: "@mention me to ask".into(),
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
    let s = match file {
        Some(path) => {
            fs::read_to_string(path).with_context(|| format!("cannot read {name}_FILE"))?
        }
        None => direct.unwrap_or_default(),
    };
    ensure!(!s.trim().is_empty(), "missing {name}");
    Ok(s.trim().into())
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
    pub system: String,
    pub fingerprint: String,
}
impl Settings {
    pub fn parse(text: &str, dir: &Path) -> Result<Self> {
        let c: Config = toml::from_str(text).map_err(|e: toml::de::Error| {
            anyhow::anyhow!("invalid TOML or config key at {:?}", e.span())
        })?;
        Self::validate(c, dir, id, id)
    }
    pub fn validate(
        mut c: Config,
        dir: &Path,
        id: fn(&str) -> bool,
        group_id: fn(&str) -> bool,
    ) -> Result<Self> {
        let zone = TimeZone::get(&c.timezone)?;
        ensure!(
            id(&c.owner_id) && !c.access.blocked_users.contains(&c.owner_id),
            "invalid or blocked owner"
        );
        for (key, g) in &c.guilds {
            ensure!(
                group_id(key) && g.roles.iter().chain(&g.channels).all(|x| id(x)),
                "invalid guild IDs"
            )
        }
        ensure!(
            c.access
                .users
                .iter()
                .chain(&c.access.blocked_users)
                .chain(&c.pro.users)
                .chain(&c.pro.roles)
                .all(|x| id(x)),
            "invalid user or role"
        );
        for (s, schemes) in [
            (c.api_url.as_str(), ["http", "https"]),
            (
                c.gateway_url
                    .as_deref()
                    .unwrap_or("wss://gateway.fluxer.app"),
                ["ws", "wss"],
            ),
        ] {
            let u = Url::parse(s)?;
            ensure!(
                schemes.contains(&u.scheme()) && u.host().is_some() && !s.contains(['?', '#']),
                "invalid endpoint"
            )
        }
        Url::parse(&c.source_url)?;
        if !c.health.ping_url.is_empty() {
            ensure!(
                matches!(Url::parse(&c.health.ping_url)?.scheme(), "http" | "https"),
                "invalid ping URL"
            )
        }
        ensure!(
            !c.data_dir.is_empty()
                && matches!(c.log.level.as_str(), "debug" | "info" | "warn" | "error")
                && matches!(
                    c.presence.status.as_str(),
                    "online" | "idle" | "dnd" | "invisible"
                )
                && c.presence.custom_status.encode_utf16().count() <= 128
                && c.replies.thread_after_chars <= 4000,
            "invalid runtime settings"
        );
        let l = &c.limits;
        let money = |n| (0.0..=1_000_000.).contains(&n);
        ensure!(
            money(l.user_daily_usd)
                && money(l.monthly_usd)
                && money(c.pro.user_daily_usd)
                && matches!(l.notice.as_str(), "reply" | "dm")
                && l.cooldown_seconds <= 3600
                && (1..=64).contains(&l.max_concurrent)
                && l.max_queue <= 256,
            "invalid limits"
        );
        for o in &l.overrides {
            ensure!(
                o.user.is_some() != o.role.is_some()
                    && o.user.as_deref().or(o.role.as_deref()).is_some_and(id)
                    && money(o.user_daily_usd),
                "invalid override"
            )
        }
        ensure!(
            matches!(c.cache.system_ttl.as_str(), "1h" | "5m")
                && c.cache.replay_ttl_seconds <= 86400
                && (1..=4096).contains(&c.cache.replay_max_mb),
            "invalid cache"
        );
        ensure!(
            (1..=200).contains(&c.context.max_messages)
                && c.context.max_images <= 20
                && c.model.personality.encode_utf16().count() <= 2000,
            "invalid context or personality"
        );
        let (s, f) = (&c.tools.web_search, &c.tools.web_fetch);
        ensure!(
            matches!(c.tools.provider.as_str(), "anthropic" | "exa")
                && (1000..=100000).contains(&f.max_content_tokens),
            "invalid tools"
        );
        for (a, b) in [
            (&s.allowed_domains, &s.blocked_domains),
            (&f.allowed_domains, &f.blocked_domains),
        ] {
            ensure!(
                (a.is_empty() || b.is_empty())
                    && a.len() + b.len() <= 100
                    && a.iter().chain(b).all(|d| (1..=253).contains(&d.len())),
                "invalid domain lists"
            )
        }
        if let Some(loc) = &s.user_location {
            if let Some(z) = &loc.timezone {
                TimeZone::get(z)?;
            }
            ensure!(
                loc.city
                    .iter()
                    .chain(&loc.region)
                    .all(|x| (1..=255).contains(&x.len()))
                    && loc
                        .country
                        .as_ref()
                        .is_none_or(|x| x.len() == 2 && x.bytes().all(|b| b.is_ascii_uppercase())),
                "invalid user location"
            )
        }
        for (k, p) in &c.prices {
            let valid = |a: [f64; 5]| a.iter().all(|n| n.is_finite() && *n >= 0.);
            ensure!(
                !k.is_empty()
                    && valid([
                        p.input,
                        p.output,
                        p.cache_read,
                        p.cache_write_5m,
                        p.cache_write_1h
                    ])
                    && p.long_context.as_ref().is_none_or(|v| v.threshold > 0
                        && valid([
                            v.input,
                            v.output,
                            v.cache_read,
                            v.cache_write_5m,
                            v.cache_write_1h
                        ])),
                "invalid prices"
            )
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
        for (provider, name, effort, max, chain, request, search, fetch, active) in [
            (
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
                    "anthropic" | "opencode-go" | "opencode-zen" | "neuralwatt"
                ) && matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh" | "max"),
                "invalid provider or effort"
            );
            let name = name
                .as_deref()
                .filter(|n| !n.is_empty())
                .context("model ID required")?;
            ensure!(
                (1024..=128000).contains(&max)
                    && (1000..=900000).contains(&chain)
                    && (10000..=1000000).contains(&request)
                    && (1..=10).contains(&search)
                    && (1..=10).contains(&fetch),
                "invalid tier limits"
            );
            if !active {
                continue;
            }
            ensure!(
                3000 + chain
                    + usize::from(s.enabled) * search * 4000
                    + usize::from(f.enabled) * fetch * f.max_content_tokens
                    <= request,
                "request budget exceeded"
            );
            ensure!(
                provider == "anthropic" || c.tools.provider == "exa" || !(s.enabled || f.enabled),
                "use Exa for non-Anthropic models"
            );
            ensure!(
                provider != "anthropic" || crate::spend::prices(&c.prices, name).is_some(),
                "unknown model prices"
            );
            ensure!(
                name != "claude-haiku-5-5"
                    || c.prices.get(name).is_none_or(|r| r.long_context.is_some()),
                "missing long_context prices"
            );
        }
        let base = if c.model.system_prompt_file.is_empty() {
            include_str!("prompt.txt").trim().into()
        } else {
            fs::read_to_string(dir.join(&c.model.system_prompt_file))?
                .trim()
                .to_owned()
        };
        ensure!(!base.is_empty(), "empty system prompt");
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
            searches: if s.enabled { search } else { 0 },
            fetches: if f.enabled { fetch } else { 0 },
            system,
            fingerprint,
        }
    }
}
