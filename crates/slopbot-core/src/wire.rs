// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    V, array,
    config::{Config, Tier},
    json, string,
};
use anyhow::{Result, ensure};
use std::collections::BTreeMap;
fn definitions(c: &Config, t: &Tier, nw: bool) -> Vec<V> {
    let mut tools = vec![];
    let (s, f) = (&c.tools.web_search, &c.tools.web_fetch);
    for (name, limit, key, desc, a, b) in [
        (
            "web_search",
            t.searches,
            "query",
            "Search the web for current information.",
            &s.allowed_domains,
            &s.blocked_domains,
        ),
        (
            "web_fetch",
            t.fetches,
            "url",
            "Read an exact URL from this conversation or search results.",
            &f.allowed_domains,
            &f.blocked_domains,
        ),
    ] {
        if limit == 0 {
            continue;
        }
        let mut tool = if c.tools.provider == "exa" {
            let schema =
                json!({"type":"object","properties":{(key):{"type":"string"}},"required":[key]});
            if nw {
                json!({"type":"function","function":{"name":name,"description":desc,"parameters":schema}})
            } else {
                json!({"name":name,"description":desc,"input_schema":schema})
            }
        } else {
            let mut x = json!({"name":name,"type":format!("{name}_20260318"),"max_uses":limit,"allowed_callers":["direct"]});
            if !a.is_empty() {
                x["allowed_domains"] = json!(a)
            }
            if !b.is_empty() {
                x["blocked_domains"] = json!(b)
            }
            if key == "url" {
                x["max_content_tokens"] = json!(f.max_content_tokens);
                if f.citations {
                    x["citations"] = json!({"enabled":true})
                }
            } else if let Some(loc) = &s.user_location {
                let mut l = json!(loc);
                l.as_object_mut().unwrap().retain(|_, v| !v.is_null());
                l["type"] = json!("approximate");
                x["user_location"] = l
            }
            x
        };
        tools.push(tool.take())
    }
    tools
}
fn chat_messages(system: &str, messages: &[V]) -> Vec<V> {
    let mut out = vec![json!({"role":"system","content":system})];
    for msg in messages {
        let mut parts = vec![];
        let mut calls = vec![];
        let mut thought = vec![];
        for b in array(&msg["content"]) {
            match string(&b["type"]){
 "text"=>parts.push(json!({"type":"text","text":b["text"]})),
 "image"=>parts.push(json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{}",string(&b["source"]["media_type"]),string(&b["source"]["data"]))}})),
 "thinking"=>thought.push(string(&b["thinking"])),
 "tool_use"=>calls.push(json!({"id":b["id"],"type":"function","function":{"name":b["name"],"arguments":b["input"].to_string()}})),
 "tool_result"=>out.push(json!({"role":"tool","tool_call_id":b["tool_use_id"],"content":b["content"]})),_=>{}
 }
        }
        if parts.is_empty() && calls.is_empty() {
            continue;
        }
        let content = if parts.is_empty() {
            V::Null
        } else if parts.iter().all(|p| p["type"] == "text") {
            json!(
                parts
                    .iter()
                    .map(|p| string(&p["text"]))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            )
        } else {
            json!(parts)
        };
        let mut m = json!({"role":msg["role"],"content":content});
        if !thought.is_empty() {
            m["reasoning_content"] = json!(thought.join("\n\n"))
        }
        if !calls.is_empty() {
            m["tool_calls"] = json!(calls)
        }
        out.push(m)
    }
    out
}
pub fn body(c: &Config, t: &Tier, messages: &[V], checkpoint: usize) -> V {
    let nw = matches!(t.provider.as_str(), "neuralwatt" | "lyber");
    let tools = definitions(c, t, nw);
    let mut b = json!({"model":t.model,"max_tokens":t.max_tokens,"stream":true});
    if !tools.is_empty() {
        b["tools"] = json!(tools)
    }
    if nw {
        b["messages"] = json!(chat_messages(&t.system, messages));
        b["stream_options"] = json!({"include_usage":true});
        b["reasoning_effort"] = json!(t.effort)
    } else {
        b["thinking"] = json!({"type":"adaptive","display":"omitted"});
        b["output_config"] = json!({"effort":t.effort});
        b["system"] = json!([{"type":"text","text":t.system,"cache_control":{"type":"ephemeral","ttl":c.cache.system_ttl}}]);
        b["cache_control"] = json!({"type":"ephemeral"});
        b["messages"] = json!(messages);
        if checkpoint > 0
            && let Some(m) = b["messages"].as_array_mut().unwrap()[..checkpoint]
                .iter_mut()
                .rev()
                .find(|m| m["role"] == "user")
            && let Some(last) = m
                .get_mut("content")
                .and_then(V::as_array_mut)
                .and_then(|a| a.last_mut())
                .and_then(V::as_object_mut)
        {
            last.insert("cache_control".into(), json!({"type":"ephemeral"}));
        }
    }
    b
}
#[derive(Debug)]
pub struct Limit;
impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("provider output limit")
    }
}
impl std::error::Error for Limit {}
#[derive(Default)]
pub struct Budget {
    retained: usize,
    blocks: usize,
    citations: usize,
    arguments: usize,
}
impl Budget {
    pub fn charge(used: &mut usize, add: usize, max: usize) -> Result<()> {
        *used = used.checked_add(add).filter(|n| *n <= max).ok_or(Limit)?;
        Ok(())
    }
}
#[derive(Default)]
pub struct Stream {
    pub budget: Budget,
    pub usage: V,
    pub blocks: Vec<V>,
    pub text: String,
    pub stop: String,
    pub done: bool,
    pub status: String,
    partial: BTreeMap<usize, String>,
    calls: BTreeMap<usize, V>,
    thought: String,
}
fn append(v: &mut V, x: &V) {
    if let V::String(s) = v {
        s.push_str(string(x))
    } else {
        *v = json!(string(x))
    }
}
// A dense array can allocate millions of Values before retained_value runs.
// Count containers and separators before decoding, ignoring string payloads
// (a single base64 PDF can span nearly the entire response budget).
fn event_json(raw: &str) -> Result<V> {
    const MAX_STRUCTURE: usize = 16 * 1024;
    if raw.len() > MAX_STRUCTURE {
        let mut bytes = raw.bytes();
        let mut quoted = false;
        let mut structure = 0;
        while let Some(b) = bytes.next() {
            match b {
                b'\\' if quoted => {
                    bytes.next();
                }
                b'"' => quoted = !quoted,
                b'[' | b'{' | b',' if !quoted => {
                    Budget::charge(&mut structure, 1, MAX_STRUCTURE)?;
                }
                _ => {}
            }
        }
    }
    Ok(serde_json::from_str(raw)?)
}
impl Stream {
    fn merge(&mut self, v: &V) {
        if let Some(o) = v.as_object() {
            for (k, x) in o {
                if !x.is_null() {
                    self.usage[k] = x.clone()
                }
            }
        }
    }
    pub fn line(&mut self, line: &str, nw: bool) -> Result<()> {
        if nw
            && let Some(raw) = line.strip_prefix(": cost ")
            && let Ok(v) = event_json(raw)
        {
            self.usage["request_cost_usd"] = v["request_cost_usd"].clone()
        }
        if nw
            && let Some(raw) = line.strip_prefix(": energy ")
            && let Ok(v) = event_json(raw)
        {
            tracing::info!(
                joules = v["energy_joules"].as_f64(),
                kwh = v["energy_kwh"].as_f64(),
                "energy"
            )
        }
        let Some(raw) = line.strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if raw == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        if raw.is_empty() {
            return Ok(());
        }
        let mut v = event_json(raw)?;
        ensure!(v["error"].is_null(), "stream error");
        // JSON arrays and maps may cost far more than their wire representation.
        // Ordinary token deltas retain strings, not their JSON envelopes.
        let retained = if nw
            && v["usage"].is_null()
            && v["choices"][0]["delta"]["tool_calls"].is_null()
            || !nw && v["type"] == "content_block_delta" && v["delta"]["type"] != "citations_delta"
        {
            raw.len()
        } else {
            crate::replay::retained_value(&v).ok_or(Limit)?
        };
        Budget::charge(&mut self.budget.retained, retained, 256 * 1024 * 1024)?;
        if nw {
            self.merge(&v["usage"]);
            let choice = &v["choices"][0];
            let d = &choice["delta"];
            self.text += string(&d["content"]);
            self.thought += d["reasoning_content"]
                .as_str()
                .unwrap_or(string(&d["reasoning"]));
            for call in array(&d["tool_calls"]) {
                let i = call["index"].as_u64().unwrap_or(0) as usize;
                if !self.calls.contains_key(&i) {
                    Budget::charge(&mut self.budget.blocks, 1, 512)?;
                }
                Budget::charge(
                    &mut self.budget.arguments,
                    string(&call["function"]["arguments"]).len(),
                    512 * 1024,
                )?;
                let b = self
                    .calls
                    .entry(i)
                    .or_insert_with(|| json!({"type":"tool_use","id":format!("call_{i}")}));
                if call["id"].is_string() {
                    b["id"] = call["id"].clone()
                }
                let name = &call["function"]["name"];
                if name.is_string() && b["name"] != *name {
                    append(&mut b["name"], name);
                }
                *self.partial.entry(i).or_default() += string(&call["function"]["arguments"]);
            }
            if let Some(stop) = choice["finish_reason"].as_str() {
                self.stop = match stop {
                    "stop" => "end_turn",
                    "length" => "max_tokens",
                    "tool_calls" | "function_call" => "tool_use",
                    "content_filter" => "refusal",
                    "" => "",
                    _ => "end_turn",
                }
                .into()
            }
            return Ok(());
        }
        let i = v["index"].as_u64().unwrap_or(0) as usize;
        let d = &v["delta"];
        match string(&v["type"]) {
            "message_start" => self.merge(&v["message"]["usage"]),
            "content_block_start" => {
                ensure!(i == self.blocks.len(), "block order");
                let b = &v["content_block"];
                ensure!(b.is_object(), "invalid content block");
                Budget::charge(&mut self.budget.blocks, 1, 512)?;
                Budget::charge(
                    &mut self.budget.citations,
                    array(&b["citations"]).len(),
                    512,
                )?;
                self.text += string(&b["text"]);
                self.blocks.push(v["content_block"].take());
                self.status.clear();
            }
            "content_block_delta" => {
                let b = self
                    .blocks
                    .get_mut(i)
                    .and_then(V::as_object_mut)
                    .ok_or_else(|| anyhow::anyhow!("bad block"))?;
                match string(&d["type"]) {
                    "text_delta" => {
                        self.text += string(&d["text"]);
                        append(b.entry("text").or_insert(V::Null), &d["text"])
                    }
                    "thinking_delta" => {
                        append(b.entry("thinking").or_insert(V::Null), &d["thinking"])
                    }
                    "signature_delta" => {
                        append(b.entry("signature").or_insert(V::Null), &d["signature"])
                    }
                    "input_json_delta" => {
                        Budget::charge(
                            &mut self.budget.arguments,
                            string(&d["partial_json"]).len(),
                            512 * 1024,
                        )?;
                        *self.partial.entry(i).or_default() += string(&d["partial_json"])
                    }
                    "citations_delta" => {
                        Budget::charge(&mut self.budget.citations, 1, 512)?;
                        b.entry("citations")
                            .or_insert_with(|| json!([]))
                            .as_array_mut()
                            .ok_or_else(|| anyhow::anyhow!("invalid citations"))?
                            .push(d["citation"].clone());
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(s) = self.partial.remove(&i)
                    && !s.is_empty()
                {
                    let b = self
                        .blocks
                        .get_mut(i)
                        .ok_or_else(|| anyhow::anyhow!("invalid block index"))?;
                    b.as_object_mut()
                        .ok_or_else(|| anyhow::anyhow!("invalid block"))?
                        .insert(
                            "input".into(),
                            serde_json::from_str(&s).unwrap_or(json!({})),
                        );
                }
                if let Some(b) = self.blocks.get(i) {
                    self.status = status(b);
                }
            }
            "message_delta" => {
                self.merge(&v["usage"]);
                if let Some(reason) = d["stop_reason"].as_str() {
                    self.stop = reason.into()
                }
            }
            "message_stop" => self.done = true,
            _ => {}
        }
        Ok(())
    }
    pub fn finish(&mut self, nw: bool) {
        if nw {
            if !self.thought.is_empty() {
                self.blocks
                    .push(json!({"type":"thinking","thinking":self.thought}))
            }
            if !self.text.is_empty() {
                self.blocks.push(json!({"type":"text","text":self.text}))
            }
            for (i, mut b) in std::mem::take(&mut self.calls) {
                b["input"] = serde_json::from_str(self.partial.get(&i).map_or("", String::as_str))
                    .unwrap_or(json!({}));
                self.blocks.push(b)
            }
        }
    }
}
pub fn status(tool: &V) -> String {
    let x = &tool["input"];
    match string(&tool["name"]) {
        "web_search" => format!(
            "🔎 searching: {}",
            crate::render::plain(crate::render::cut(string(&x["query"]), 160))
        ),
        "web_fetch" => format!(
            "📄 reading: {}",
            url::Url::parse(string(&x["url"]))
                .ok()
                .and_then(|u| u.host_str().map(String::from))
                .unwrap_or_default()
        ),
        _ => String::new(),
    }
}
