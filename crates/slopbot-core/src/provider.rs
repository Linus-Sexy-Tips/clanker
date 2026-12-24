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
#[async_trait::async_trait]
pub trait Billing {
    /// Only a confirmed loss of the asker's access returns Ok(false).
    /// Errors interrupt the turn with a note, subject to delivery checks.
    async fn authorized(&self, _authors: &[String]) -> Result<bool> {
        Ok(true)
    }
    fn stop_reason(&self) -> Option<&'static str>;
    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(3600)
    }
    fn record(&self, provider: &str, usage: Usage, cost: Option<i64>);
    fn fault(&self, provider: &str, status: u16, detail: Option<&str>);
}
pub enum Outcome {
    Answer(String, bool),
    Notice(String),
    Rebuild,
    AccessChanged,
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
                    "lyber" => "LYBER_API_KEY",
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
            "lyber" => "https://api.lyber.ai/v1/chat/completions",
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
        if p == "lyber" {
            return r.bearer_auth(key);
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
        let mut web = Web::new(&chain.user_urls, &chain.search_urls, t.searches, t.fetches);
        for m in &chain.messages {
            if m["role"] == "assistant" {
                web.sources.documents(crate::array(&m["content"]))
            }
        }
        let mut text = String::new();
        let nw = matches!(t.provider.as_str(), "neuralwatt" | "lyber");
        let mut pauses = 0;
        let mut reusable = true;
        let checkpoint = if chain.replayed {
            chain.messages.len().saturating_sub(1)
        } else {
            0
        };
        let mut budget = wire::Budget::default();
        let mut remaining = t.clone();
        let mut web_refused = false;
        let pdf_tokens = c.tools.web_fetch.max_content_tokens;
        for turn in 0..=(t.searches + t.fetches + 3) {
            let body = wire::body(c, &remaining, &chain.messages, checkpoint);
            if estimate(&body, pdf_tokens) > t.max_request_tokens {
                return incomplete(&mut web, &text, "The request reached its context limit.");
            }
            let mut retries = 0;
            let mut broken = false;
            let stream = loop {
                if Instant::now() >= deadline {
                    return Outcome::Failed;
                }
                if let Some(outcome) =
                    access_stop(bill.authorized(&chain.authors).await, &mut web, &text)
                {
                    return outcome;
                }
                if let Some(reason) = bill.stop_reason() {
                    return incomplete(&mut web, &text, reason);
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
                    if matches!(status, 400 | 413) && turn == 0 && chain.replayed {
                        return Outcome::Rebuild;
                    }
                    if status == 413 {
                        return incomplete(
                            &mut web,
                            &text,
                            "The request reached its context limit.",
                        );
                    }
                    let detail = if let Some(r) = r {
                        timeout_at(deadline, crate::bounded_body(r, 64 * 1024))
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .map(|v| String::from_utf8_lossy(&v).to_lowercase())
                            .unwrap_or_default()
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
                        bill.fault(&t.provider, if credit { 402 } else { status }, None)
                    }
                    return Outcome::Failed;
                }
                let mut state = Stream::default();
                state.budget = std::mem::take(&mut budget);
                let read = timeout_at(deadline, read(r.unwrap(), nw, &mut state, &text, tx)).await;
                budget = std::mem::take(&mut state.budget);
                let limited = matches!(&read,Ok(Err(e)) if e.is::<wire::Limit>());
                let ok = matches!(read, Ok(Ok(())));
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
                    if c.tools.provider != "exa" {
                        // A pause can split a server tool request from its result.
                        // Count results, including any for the previous response.
                        let completed =
                            |kind: &str| state.blocks.iter().filter(|b| b["type"] == kind).count();
                        remaining.searches = remaining
                            .searches
                            .saturating_sub(completed("web_search_tool_result"));
                        remaining.fetches = remaining
                            .fetches
                            .saturating_sub(completed("web_fetch_tool_result"));
                    }
                    chain.tokens = chain.tokens.saturating_add(usage.output as usize);
                    let known = usage.cost;
                    bill.record(
                        &t.provider,
                        usage,
                        if ok { cost } else { cost.or(Some(known)) },
                    );
                }
                if limited {
                    text.push_str(&state.text);
                    return incomplete(
                        &mut web,
                        &text,
                        "Answer stopped at the response size limit.",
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
                    chain.tokens += estimate(b, pdf_tokens);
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
                        if web_refused {
                            result["content"] = json!(
                                "Web request refused by the search provider's content policy. Do not retry web search."
                            );
                            reusable = false;
                            chain.tokens += result.to_string().len().div_ceil(2);
                            results.push(result);
                            continue;
                        }
                        let request = web.request(&c.tools, tool);
                        if let Ok((path, body)) = request {
                            if Instant::now() >= deadline {
                                return Outcome::Failed;
                            }
                            if let Some(outcome) =
                                access_stop(bill.authorized(&chain.authors).await, &mut web, &text)
                            {
                                return outcome;
                            }
                            if let Some(reason) = bill.stop_reason() {
                                return incomplete(&mut web, &text, reason);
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
                            .unwrap_or(Err(exa::Fault {
                                status: 0,
                                tag: None,
                            })) {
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
                                Err(fault) => {
                                    tracing::warn!(
                                        provider = "exa",
                                        status = fault.status,
                                        tag = fault.tag.as_deref(),
                                        kind = "web_request",
                                        "web request failed"
                                    );
                                    bill.fault("exa", fault.status, fault.tag.as_deref());
                                    if fault.content_refusal() {
                                        web_refused = true;
                                        web.disable();
                                        remaining.searches = 0;
                                        remaining.fetches = 0;
                                        reusable = false;
                                        result["content"] = json!(
                                            "Web request refused by the search provider's content policy. Do not retry web search."
                                        );
                                    }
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
// Match the history estimate of two UTF-8 bytes per token, including
// structural overhead. Base64 images are billed by patches, not bytes.
fn estimate(v: &V, pdf_tokens: usize) -> usize {
    fn bytes(v: &V, pdf_tokens: usize) -> usize {
        match v {
            V::Array(a) => 2 + a.iter().map(|v| bytes(v, pdf_tokens) + 1).sum::<usize>(),
            V::Object(_)
                if v["type"] == "image" && v["source"]["type"] == "base64"
                    || v["type"] == "image_url"
                        && string(&v["image_url"]["url"]).starts_with("data:image/") =>
            {
                9600
            }
            V::Object(o) => {
                // Native fetch doesn't report PDF page tokens. Reserve the configured
                // per-fetch allowance for the binary payload and count all text normally.
                let pdf = v["type"] == "base64" && v["media_type"] == "application/pdf";
                let mut total = 2;
                for (key, value) in o {
                    total += key.len() + 4;
                    total += if pdf && key == "data" && value.is_string() {
                        2 * pdf_tokens
                    } else {
                        bytes(value, pdf_tokens)
                    };
                }
                total
            }
            V::String(s) => s.len() + 2,
            V::Number(n) => n.as_str().len(),
            _ => 5,
        }
    }
    bytes(v, pdf_tokens).div_ceil(2)
}
fn access_stop(access: Result<bool>, web: &mut Web, text: &str) -> Option<Outcome> {
    match access {
        Ok(true) => None,
        Ok(false) => Some(Outcome::AccessChanged),
        Err(_) => Some(incomplete(
            web,
            text,
            "Answer interrupted. I couldn't confirm access to continue. Please try again.",
        )),
    }
}
fn incomplete(web: &mut Web, text: &str, note: &str) -> Outcome {
    if text.trim().is_empty() {
        Outcome::Notice(note.into())
    } else {
        Outcome::Answer(web.sources.with_note(text, note), false)
    }
}
const RESPONSE_BYTES: usize = 48 * 1024 * 1024;
async fn read(
    mut response: reqwest::Response,
    nw: bool,
    state: &mut Stream,
    prefix: &str,
    tx: &watch::Sender<Frame>,
) -> Result<()> {
    let mut buf = Vec::new();
    let mut last = None;
    let mut received = 0;
    anyhow::ensure!(
        response
            .content_length()
            .is_none_or(|n| n <= RESPONSE_BYTES as u64),
        wire::Limit
    );
    while let Some(bytes) = response.chunk().await? {
        // Charge the chunk before buffering any part of it. A native PDF
        // result can occupy nearly the whole response in one SSE line.
        wire::Budget::charge(&mut received, bytes.len(), RESPONSE_BYTES)?;
        for segment in bytes.split_inclusive(|b| *b == b'\n') {
            buf.extend_from_slice(segment);
            if segment.ends_with(b"\n") {
                state.line(std::str::from_utf8(&buf)?.trim_end(), nw)?;
                buf.clear();
            }
        }
        if (!state.text.is_empty() || !state.status.is_empty())
            && (tx.borrow().status != state.status
                || last.is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(250)))
        {
            last = Some(Instant::now());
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
