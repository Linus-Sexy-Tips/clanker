// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    V,
    config::{Config, Tier, secret},
    exa::{self, Web},
    json,
    replay::Chain,
    spend::{Usage, prices},
    string,
    wire::{self, Stream},
};
use anyhow::Result;
use reqwest::Client;
use std::{collections::HashMap, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, sleep, timeout_at},
};
pub struct Providers {
    client: Client,
    keys: HashMap<String, String>,
    exa: String,
    #[cfg(test)]
    pub mock: Option<String>,
}
#[derive(Default, Clone)]
pub struct Frame {
    pub text: String,
    pub status: String,
}
pub trait Billing {
    fn allowed(&self) -> bool;
    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(3600)
    }
    fn record(&self, provider: &str, usage: Usage, cost: Option<i64>);
    fn fault(&self, provider: &str, status: u16);
}
pub enum Outcome {
    Answer(String, bool),
    Notice(String),
    Rebuild,
    Failed,
}
pub fn timeout(t: &Tier) -> Duration {
    Duration::from_secs(
        (60 + t.max_tokens.div_ceil(50) + 10 * (t.searches + t.fetches)).max(180) as u64,
    )
}
fn header_deadline(turn: Instant, now: Instant) -> Instant {
    turn.min(now + Duration::from_secs(60))
}
pub fn turn_timeout(t: &Tier) -> Duration {
    let call = timeout(t);
    call.max((call * 2).min(Duration::from_secs(1800)))
}
fn retry_delay(status: u16, after: Option<&str>, attempt: u64) -> Duration {
    if matches!(status, 429 | 503)
        && let Some(n) = after
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.)
    {
        return Duration::from_secs_f64(n.min(10.));
    }
    Duration::from_millis(500 * attempt)
}
pub(crate) fn request_id(headers: &reqwest::header::HeaderMap) -> Option<&str> {
    ["request-id", "x-request-id"]
        .iter()
        .find_map(|k| headers.get(*k)?.to_str().ok())
        .filter(|s| {
            s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}
impl Providers {
    pub fn load(c: &Config) -> Result<Self> {
        Self::with_secrets(c, secret)
    }
    pub fn with_secrets(c: &Config, secret: impl Fn(&str) -> Result<String>) -> Result<Self> {
        let mut keys = HashMap::new();
        for name in std::iter::once(&c.model.provider)
            .chain(c.pro.provider.iter().filter(|_| c.pro.enabled))
        {
            keys.insert(
                name.clone(),
                secret(match name.as_str() {
                    "neuralwatt" => "NEURALWATT_API_KEY",
                    "anthropic" => "ANTHROPIC_API_KEY",
                    _ => "OPENCODE_API_KEY",
                })?,
            );
        }
        let exa = if c.tools.provider == "exa"
            && (c.tools.web_search.enabled || c.tools.web_fetch.enabled)
        {
            secret("EXA_API_KEY")?
        } else {
            String::new()
        };
        Ok(Self {
            client: crate::http()?,
            keys,
            exa,
            #[cfg(test)]
            mock: None,
        })
    }
    fn endpoint(&self, url: &str) -> String {
        #[cfg(test)]
        if let Some(mock) = &self.mock {
            return format!("{mock}{}", url::Url::parse(url).unwrap().path());
        }
        url.into()
    }
    fn request(&self, t: &Tier, session: &str, body: &V) -> reqwest::RequestBuilder {
        let p = t.provider.as_str();
        let key = &self.keys[p];
        let url = match p {
            "anthropic" => "https://api.anthropic.com/v1/messages",
            "opencode-go" => "https://opencode.ai/inference/go/anthropic/v1/messages",
            "opencode-zen" => "https://opencode.ai/inference/anthropic/v1/messages",
            _ => "https://api.neuralwatt.com/v1/chat/completions",
        };
        let r = self
            .client
            .post(self.endpoint(url))
            .timeout(timeout(t))
            .json(body);
        if p == "neuralwatt" {
            return r.bearer_auth(key).header("X-NW-Conversation-ID", session);
        }
        let r = r.header("anthropic-version", "2026-10-21");
        if p == "anthropic" {
            r.header("x-api-key", key)
        } else {
            r.bearer_auth(key).header("x-opencode-session", session)
        }
    }
    pub async fn run(
        &self,
        c: &Config,
        t: &Tier,
        chain: &mut Chain,
        bill: &(dyn Billing + Sync),
        tx: &watch::Sender<Frame>,
    ) -> Outcome {
        let deadline = bill.deadline();
        let mut web = Web::new(&chain.messages, &chain.search_urls, t.searches, t.fetches);
        for m in &chain.messages {
            if m["role"] == "assistant" {
                web.sources.documents(crate::array(&m["content"]))
            }
        }
        let mut text = String::new();
        let nw = t.provider == "neuralwatt";
        let mut pauses = 0;
        let mut reusable = true;
        let checkpoint = if chain.replayed {
            chain.messages.len().saturating_sub(1)
        } else {
            0
        };
        for turn in 0..=(t.searches + t.fetches + 3) {
            let body = wire::body(c, t, &chain.messages, checkpoint);
            let mut retries = 0;
            let mut broken = false;
            let stream = loop {
                if Instant::now() >= deadline {
                    return Outcome::Failed;
                }
                if !bill.allowed() {
                    return stopped(&mut web, &text);
                }
                let r = timeout_at(
                    header_deadline(deadline, Instant::now()),
                    self.request(t, &chain.session, &body).send(),
                )
                .await
                .ok()
                .and_then(Result::ok);
                let id = r
                    .as_ref()
                    .and_then(|r| request_id(r.headers()))
                    .map(str::to_owned);
                let status = r.as_ref().map_or(0, |r| r.status().as_u16());
                if !(200..300).contains(&status) {
                    tracing::warn!(
                        provider = t.provider,
                        status,
                        request_id = id,
                        kind = if status == 0 { "transport" } else { "http" },
                        "provider request failed"
                    );
                    let may_retry = r
                        .as_ref()
                        .and_then(|r| r.headers().get("x-should-retry"))
                        .is_none_or(|v| v != "false");
                    if may_retry && matches!(status, 0 | 408 | 409 | 429 | 500..=599) && retries < 2
                    {
                        retries += 1;
                        let delay = retry_delay(
                            status,
                            r.as_ref()
                                .and_then(|r| r.headers().get("retry-after")?.to_str().ok()),
                            retries,
                        );
                        drop(r);
                        if timeout_at(deadline, sleep(delay)).await.is_err() {
                            return Outcome::Failed;
                        }
                        continue;
                    }
                    if status == 400 && turn == 0 && chain.replayed {
                        return Outcome::Rebuild;
                    }
                    let detail = if let Some(r) = r {
                        timeout_at(deadline, r.text())
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .unwrap_or_default()
                            .to_lowercase()
                    } else {
                        String::new()
                    };
                    let credit = [
                        "allowance",
                        "credit",
                        "spend",
                        "billing",
                        "budget",
                        "usage limit",
                        "quota",
                    ]
                    .iter()
                    .any(|s| detail.contains(s));
                    if credit || matches!(status, 401..=403) {
                        bill.fault(&t.provider, if credit { 402 } else { status })
                    }
                    return Outcome::Failed;
                }
                let mut state = Stream::default();
                let ok = matches!(
                    timeout_at(deadline, read(r.unwrap(), nw, &mut state, &text, tx)).await,
                    Ok(Ok(()))
                );
                if !ok {
                    tracing::warn!(
                        provider = t.provider,
                        status,
                        request_id = id,
                        kind = "interrupted_stream",
                        "provider stream failed"
                    );
                }
                state.finish(nw);
                if ok
                    || !state.usage.is_null()
                    || !state.blocks.is_empty()
                    || !state.text.is_empty()
                {
                    let (usage, cost) = Usage::parse(
                        &t.provider,
                        &state.usage,
                        if t.provider == "anthropic" {
                            prices(&c.prices, &t.model)
                        } else {
                            c.prices.get(&t.model).cloned()
                        },
                    );
                    chain.tokens += usage.output as usize;
                    let known = usage.cost;
                    bill.record(
                        &t.provider,
                        usage,
                        if ok { cost } else { cost.or(Some(known)) },
                    );
                }
                if ok {
                    break state;
                }
                if broken || !state.text.is_empty() || !state.blocks.is_empty() {
                    return Outcome::Failed;
                }
                broken = true;
                if timeout_at(deadline, sleep(Duration::from_secs(1)))
                    .await
                    .is_err()
                {
                    return Outcome::Failed;
                }
            };

            if stream.stop == "refusal" {
                return Outcome::Notice("Sorry, I can't help with that request.".into());
            }
            web.sources.collect(&stream.blocks, &mut text);
            for b in &stream.blocks {
                if b["type"] == "tool_use"
                    || b["type"] == "server_tool_use"
                    || string(&b["type"]).ends_with("_tool_result")
                {
                    chain.tokens += b.to_string().len().div_ceil(2)
                }
            }
            chain
                .messages
                .push(json!({"role":"assistant","content":stream.blocks}));
            match stream.stop.as_str() {
                "end_turn" => {
                    if text.trim().is_empty() {
                        return Outcome::Notice(
                            "Sorry, I couldn't come up with an answer. Please try rephrasing."
                                .into(),
                        );
                    }
                    chain.search_urls = web.search_urls;
                    return Outcome::Answer(web.sources.finish(&text), reusable);
                }
                "max_tokens" => {
                    return incomplete(
                        &mut web,
                        &text,
                        "Answer cut off: it reached the length limit.",
                    );
                }
                "pause_turn" => pauses += 1,
                "tool_use" => {
                    let mut results = vec![];
                    let mut used = false;
                    for tool in stream.blocks.iter().filter(|b| b["type"] == "tool_use") {
                        let mut result = json!({"type":"tool_result","tool_use_id":tool["id"],"content":"Web request failed. Try another source.","is_error":true});
                        let request = web.request(&c.tools, tool);
                        if let Ok((path, body)) = request {
                            if Instant::now() >= deadline {
                                return Outcome::Failed;
                            }
                            if !bill.allowed() {
                                return stopped(&mut web, &text);
                            }
                            used = true;
                            tx.send_replace(Frame {
                                text: text.clone(),
                                status: wire::status(tool),
                            });
                            match timeout_at(
                                deadline,
                                exa::post(
                                    &self.client,
                                    &self.endpoint("https://api.exa.ai"),
                                    &self.exa,
                                    path,
                                    &body,
                                ),
                            )
                            .await
                            .unwrap_or(Err(0))
                            {
                                Ok((v, cost)) => {
                                    bill.record(
                                        "exa",
                                        Usage {
                                            search: i64::from(path == "search"),
                                            fetch: i64::from(path == "contents"),
                                            ..Default::default()
                                        },
                                        cost,
                                    );
                                    let content = web.results(&c.tools, path, &body, &v);
                                    if content.is_empty() {
                                        result["content"] = json!(if path == "search" {
                                            "No matching search results."
                                        } else {
                                            "No readable page content."
                                        });
                                    } else {
                                        result["content"] = json!(content);
                                        result["is_error"] = json!(false)
                                    }
                                }
                                Err(status) => {
                                    tracing::warn!(
                                        provider = "exa",
                                        status,
                                        kind = "web_request",
                                        "web request failed"
                                    );
                                    bill.fault("exa", status)
                                }
                            }
                        } else if let Err(reason) = request {
                            result["content"] = json!(reason);
                            reusable = false
                        }
                        chain.tokens += result.to_string().len().div_ceil(2);
                        results.push(result);
                    }
                    if results.is_empty() {
                        return Outcome::Failed;
                    }
                    chain
                        .messages
                        .push(json!({"role":"user","content":results}));
                    if !used {
                        pauses += 1
                    }
                }
                _ => {
                    return incomplete(
                        &mut web,
                        &text,
                        "Answer stopped early for an unexpected reason. Ask again to get the rest.",
                    );
                }
            }
            if pauses > 3 {
                break;
            }
        }
        incomplete(
            &mut web,
            &text,
            "I stopped here: this needed more web lookups than I can do in one answer.",
        )
    }
}
fn stopped(web: &mut Web, text: &str) -> Outcome {
    incomplete(web, text, "I stopped here: the spending limit was reached.")
}
fn incomplete(web: &mut Web, text: &str, note: &str) -> Outcome {
    if text.trim().is_empty() {
        Outcome::Notice(note.into())
    } else {
        Outcome::Answer(web.sources.with_note(text, note), false)
    }
}
async fn read(
    mut response: reqwest::Response,
    nw: bool,
    state: &mut Stream,
    prefix: &str,
    tx: &watch::Sender<Frame>,
) -> Result<()> {
    let mut buf = Vec::new();
    let mut total = 0;
    let mut scanned = 0;
    while let Some(bytes) = response.chunk().await? {
        total += bytes.len();
        anyhow::ensure!(total <= 64 * 1024 * 1024, "stream too large");
        buf.extend_from_slice(&bytes);
        let mut start = 0;
        for (i, &b) in buf.iter().enumerate().skip(scanned) {
            if b == b'\n' {
                state.line(std::str::from_utf8(&buf[start..i])?.trim_end(), nw)?;
                start = i + 1
            }
        }
        buf.drain(..start);
        scanned = buf.len();
        if !state.text.is_empty() || !state.status.is_empty() {
            tx.send_replace(Frame {
                text: format!("{prefix}{}", state.text),
                status: state.status.clone(),
            });
        }
    }
    if !buf.is_empty() {
        state.line(std::str::from_utf8(&buf)?.trim_end(), nw)?
    }
    if nw && state.done && state.stop.is_empty() {
        state.stop = "end_turn".into()
    }
    anyhow::ensure!(
        state.done
            && !state.stop.is_empty()
            && (!nw
                || !state.usage.is_null()
                || !state.text.is_empty()
                || state.stop == "tool_use"
                || state.stop == "refusal"),
        "incomplete stream"
    );
    Ok(())
}
#[cfg(test)]
mod tests;
