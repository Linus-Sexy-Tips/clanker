// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Method};
use slopbot_core::{V, config::id, json, string};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::Mutex,
    time::{Instant, sleep, sleep_until},
};
use uuid::Uuid;

#[derive(Default)]
struct Rates {
    recent: VecDeque<Instant>,
    global: Option<Instant>,
    routes: HashMap<String, String>,
    reset: HashMap<String, Instant>,
    locks: HashMap<String, Weak<Mutex<()>>>,
}
pub struct Rest {
    pub client: Client,
    pub base: String,
    pub token: String,
    rates: Mutex<Rates>,
}
#[derive(Debug)]
pub struct Error(pub u16, pub String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fluxer HTTP {}", self.0)
    }
}
impl std::error::Error for Error {}
fn route(method: &Method, path: &str) -> (String, String) {
    let mut parts: Vec<_> = path
        .split('?')
        .next()
        .unwrap()
        .trim_matches('/')
        .split('/')
        .collect();
    let major = if matches!(parts.first(), Some(&"channels" | &"guilds")) && parts.len() > 1 {
        parts[..2].join("/")
    } else {
        "global".into()
    };
    for p in parts.iter_mut().skip(2) {
        if id(p) || p.starts_with('%') {
            *p = ":id"
        }
    }
    (major, format!("{method} {}", parts.join("/")))
}
fn seconds(raw: &str) -> Option<Duration> {
    let n = raw.parse::<f64>().ok()?;
    (0.0..=60.).contains(&n).then(|| Duration::from_secs_f64(n))
}
impl Rest {
    pub fn new(base: &str, token: String) -> Result<Self> {
        Ok(Self {
            client: slopbot_core::http()?,
            token,
            base: {
                let base = base.trim_end_matches('/');
                if !url::Url::parse(base)?.path().ends_with("/v1") {
                    format!("{base}/v1")
                } else {
                    base.into()
                }
            },
            rates: Default::default(),
        })
    }
    async fn throttle(&self, route: &str) {
        loop {
            let mut r = self.rates.lock().await;
            let now = Instant::now();
            while r
                .recent
                .front()
                .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(1))
            {
                r.recent.pop_front();
            }
            let bucket = r.routes.get(route).map_or(route, String::as_str);
            let mut wait = r.global.max(r.reset.get(bucket).copied());
            if r.recent.len() >= 50 {
                wait = wait.max(Some(r.recent[0] + Duration::from_secs(1)))
            }
            if let Some(t) = wait
                && t > now
            {
                drop(r);
                sleep_until(t).await;
                continue;
            }
            r.recent.push_back(now);
            break;
        }
    }
    pub async fn get(&self, path: &str) -> Result<V> {
        self.call(Method::GET, path, V::Null).await
    }
    pub async fn call(&self, method: Method, path: &str, body: V) -> Result<V> {
        let (major, route) = route(&method, path);
        let lock = {
            let mut rates = self.rates.lock().await;
            if rates.locks.len() > 2000 {
                rates.locks.retain(|_, l| l.strong_count() > 0)
            }
            let weak = rates.locks.entry(major.clone()).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let l = Arc::new(Mutex::new(()));
                *weak = Arc::downgrade(&l);
                l
            })
        };
        let _guard = lock.lock().await;
        let retry = method == Method::GET || body["nonce"].is_string();
        let (mut limits, mut failed) = (0, 0);
        loop {
            self.throttle(&route).await;
            let mut req = self
                .client
                .request(method.clone(), format!("{}{path}", self.base))
                .timeout(Duration::from_secs(20))
                .header("Authorization", format!("Bot {}", self.token));
            if !body.is_null() {
                req = req.json(&body)
            }
            let res = req.send().await;
            if retry
                && failed < 2
                && res
                    .as_ref()
                    .ok()
                    .is_none_or(|r| r.status().is_server_error())
            {
                failed += 1;
                sleep(Duration::from_millis(500 * failed)).await;
                continue;
            }
            let res = res.map_err(|_| Error(0, String::new()))?;
            let status = res.status();
            let headers = res.headers().clone();
            let header = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
            let bytes = slopbot_core::bounded_body(
                res,
                if status.is_success() {
                    8 * 1024 * 1024
                } else {
                    64 * 1024
                },
            )
            .await
            .map_err(|_| Error(0, String::new()))?;
            let v: V = serde_json::from_slice(&bytes).unwrap_or_default();
            let bucket = match header("x-ratelimit-bucket") {
                "" => route.clone(),
                s => format!("{major}/{s}"),
            };
            let mut rates = self.rates.lock().await;
            if rates.routes.len() >= 20000 || rates.reset.len() >= 20000 {
                rates.routes.clear();
                rates.reset.retain(|_, t| *t > Instant::now())
            }
            ensure!(rates.reset.len() < 20000, "too many rate buckets");
            rates.routes.insert(route.clone(), bucket.clone());
            if status.as_u16() == 429 && limits < 3 && !path.ends_with("/typing") {
                let wait = seconds(
                    v["retry_after"]
                        .as_str()
                        .unwrap_or(&v["retry_after"].to_string()),
                )
                .or_else(|| seconds(header("retry-after")))
                .context("invalid retry delay")?;
                let until = Instant::now() + wait;
                if v["global"] == true || header("x-ratelimit-global") == "true" {
                    rates.global = rates.global.max(Some(until))
                } else {
                    rates.reset.insert(bucket, until);
                }
                limits += 1;
                continue;
            }
            if header("x-ratelimit-remaining") == "0"
                && let Some(delay) = seconds(header("x-ratelimit-reset-after"))
            {
                rates.reset.insert(bucket, Instant::now() + delay);
            }
            if !status.is_success() {
                tracing::warn!(
                    status = status.as_u16(),
                    kind = "fluxer_http",
                    "Fluxer HTTP request failed"
                );
                bail!(Error(status.as_u16(), string(&v["code"]).into()))
            }
            return Ok(v);
        }
    }
    pub async fn send(
        &self,
        ch: &str,
        guild: Option<&str>,
        reply: Option<&str>,
        edit: Option<&str>,
        text: &str,
        ping: bool,
    ) -> Result<String> {
        ensure!(
            !text.trim().is_empty() && id(ch) && edit.is_none_or(id) && reply.is_none_or(id),
            "invalid message"
        );
        let mut b =
            json!({"content":text,"flags":4,"allowed_mentions":{"parse":[],"replied_user":ping}});
        if let Some(mid) = edit {
            self.call(Method::PATCH, &format!("/channels/{ch}/messages/{mid}"), b)
                .await?;
            return Ok(mid.into());
        }
        b["nonce"] = json!(Uuid::new_v4().simple().to_string());
        if let Some(mid) = reply {
            b["message_reference"] = json!({"channel_id":ch,"message_id":mid});
            if let Some(g) = guild {
                b["message_reference"]["guild_id"] = json!(g)
            }
        }
        let path = format!("/channels/{ch}/messages");
        let sent = match self.call(Method::POST, &path, b.clone()).await {
            Err(e)
                if reply.is_some()
                    && e.downcast_ref::<Error>()
                        .is_some_and(|e| e.0 == 404 && e.1 == "UNKNOWN_MESSAGE") =>
            {
                b.as_object_mut().unwrap().remove("message_reference");
                b["nonce"] = json!(Uuid::new_v4().simple().to_string());
                self.call(Method::POST, &path, b).await?
            }
            other => other?,
        };
        Ok(sent["id"]
            .as_str()
            .filter(|s| id(s))
            .context("missing message ID")?
            .into())
    }
    pub async fn dm(
        &self,
        engine: &slopbot_core::engine::Engine,
        user: &str,
        text: &str,
    ) -> Result<()> {
        let v = self
            .call(
                Method::POST,
                "/users/@me/channels",
                json!({"recipient_id":user}),
            )
            .await?;
        for part in slopbot_core::render::split(text, 4000) {
            engine.notice(
                self.send(string(&v["id"]), None, None, None, &part, false)
                    .await?,
            );
        }
        Ok(())
    }
}
