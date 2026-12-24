// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    V, array,
    config::Tools,
    json,
    render::{Sources, cut},
    spend::micros,
    string,
};
use percent_encoding::percent_decode_str;
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock, time::Duration};
use url::Url;
fn path(s: &str) -> String {
    let decoded = percent_decode_str(s).decode_utf8_lossy().replace('\\', "/");
    let mut parts = Vec::new();
    for p in decoded.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(p),
        }
    }
    parts.join("/")
}
pub fn valid(raw: &str, allowed: &[String], blocked: &[String]) -> Option<String> {
    let u = Url::parse(raw.trim()).ok()?;
    let host = u.domain()?.trim_end_matches('.');
    if !matches!(u.scheme(), "http" | "https")
        || !u.username().is_empty()
        || u.password().is_some()
        || u.as_str().len() > 2048
        || !host.contains('.')
        || [".localhost", ".local", ".internal", ".ts.net"]
            .iter()
            .any(|d| host.ends_with(d))
    {
        return None;
    }
    let matches = |rule: &str, deny: bool| {
        let raw = rule
            .trim()
            .split_once("://")
            .map_or(rule.trim(), |p| p.1)
            .trim_start_matches("*.");
        let Ok(r) = Url::parse(&format!("https://{raw}")) else {
            return false;
        };
        let domain = r.domain().unwrap_or("").trim_end_matches('.');
        if host != domain && !host.ends_with(&format!(".{domain}")) {
            return false;
        }
        let b = path(r.path());
        if b.is_empty() {
            return true;
        }
        // Ambiguous paths cannot satisfy an allow rule or bypass a deny rule.
        if !percent_decode_str(u.path())
            .decode_utf8()
            .is_ok_and(|p| !p.contains('%'))
        {
            return deny;
        }
        let a = path(u.path());
        a == b || a.starts_with(&format!("{b}/"))
    };
    if (!allowed.is_empty() && !allowed.iter().any(|r| matches(r, false)))
        || blocked.iter().any(|r| matches(r, true))
    {
        None
    } else {
        Some(u.into())
    }
}
fn canonical(s: &str) -> String {
    s.split('#').next().unwrap_or("").to_owned()
}
pub struct Web {
    pub sources: Sources,
    known: HashSet<String>,
    pub search_urls: Vec<String>,
    pub search: usize,
    pub fetch: usize,
}
pub fn user_urls(text: &str) -> Vec<String> {
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s<>\[\]"'\x60]+"#).unwrap());
    let mut urls = vec![];
    for item in URL.find_iter(text) {
        let mut raw = item.as_str();
        let mut extra = raw
            .matches(')')
            .count()
            .saturating_sub(raw.matches('(').count());
        loop {
            raw = raw.trim_end_matches(['.', ',', ';', ':', '!', '?']);
            if extra == 0 || !raw.ends_with(')') {
                break;
            }
            raw = &raw[..raw.len() - 1];
            extra -= 1;
        }
        if let Some(u) = valid(raw, &[], &[]) {
            urls.push(canonical(&u));
        }
    }
    urls
}
impl Web {
    pub fn new(users: &[String], saved: &[String], search: usize, fetch: usize) -> Self {
        let known = users.iter().chain(saved).cloned().collect();
        Self {
            search_urls: saved.to_vec(),
            sources: Sources::default(),
            known,
            search,
            fetch,
        }
    }
    pub fn disable(&mut self) {
        self.search = 0;
        self.fetch = 0;
    }
    pub fn request(&mut self, c: &Tools, tool: &V) -> Result<(&'static str, V), &'static str> {
        let s = &c.web_search;
        let f = &c.web_fetch;
        if c.provider != "exa" {
            return Err("Web tools are unavailable.");
        }
        match string(&tool["name"]) {
            "web_search" if self.search > 0 => {
                let q = string(&tool["input"]["query"]).trim();
                if q.is_empty() {
                    return Err("Supply a nonempty search query.");
                }
                self.search -= 1;
                let mut body = json!({"query":q,"type":"auto","numResults":8,"contents":{"highlights":{"maxCharacters":1000}}});
                if !s.allowed_domains.is_empty() {
                    body["includeDomains"] = json!(s.allowed_domains)
                }
                if !s.blocked_domains.is_empty() {
                    body["excludeDomains"] = json!(s.blocked_domains)
                }
                if let Some(cc) = s.user_location.as_ref().and_then(|l| l.country.as_ref()) {
                    body["userLocation"] = json!(cc)
                }
                Ok(("search", body))
            }
            "web_fetch" if self.fetch > 0 => {
                let u = valid(
                    string(&tool["input"]["url"]),
                    &f.allowed_domains,
                    &f.blocked_domains,
                )
                .ok_or("URL is invalid or blocked by domain policy.")?;
                if !self.known.contains(&canonical(&u)) {
                    return Err("Use an exact URL from a user message or search result.");
                }
                self.fetch -= 1;
                Ok((
                    "contents",
                    json!({"urls":[u],"text":{"maxCharacters":2*f.max_content_tokens},"maxAgeHours":24}),
                ))
            }
            "web_fetch" => Err("No fetches remaining."),
            "web_search" => Err("No searches remaining."),
            _ => Err("Unknown web tool."),
        }
    }
    pub fn results(&mut self, c: &Tools, path: &str, body: &V, v: &V) -> String {
        let search = path == "search";
        let (a, b, budget) = if search {
            (
                &c.web_search.allowed_domains,
                &c.web_search.blocked_domains,
                8000,
            )
        } else {
            (
                &c.web_fetch.allowed_domains,
                &c.web_fetch.blocked_domains,
                2 * c.web_fetch.max_content_tokens,
            )
        };
        let mut text = String::new();
        for r in array(&v["results"]).iter().take(if search { 8 } else { 1 }) {
            let Some(u) = valid(r["url"].as_str().unwrap_or(string(&body["urls"][0])), a, b) else {
                continue;
            };
            let title = cut(string(&r["title"]), 200)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let date = cut(string(&r["publishedDate"]), 10);
            if text.len() + title.len() + u.len() + date.len() + 32 > budget {
                continue;
            }
            if !search && string(&r["text"]).trim().is_empty() {
                continue;
            }
            if search && self.known.insert(canonical(&u)) {
                self.search_urls.push(canonical(&u));
            }
            if !search && c.web_fetch.citations {
                self.sources.fetched.push(u.clone())
            }
            let marker = if search || c.web_fetch.citations {
                format!("[{}] ", self.sources.add(&u, &title))
            } else {
                String::new()
            };
            let highlights = array(&r["highlights"])
                .iter()
                .filter_map(V::as_str)
                .collect::<Vec<_>>()
                .join("\n…\n");
            let snippet = if search && !highlights.is_empty() {
                &highlights
            } else {
                string(&r["text"])
            };
            text += &format!("{marker}{title} {date}\n{u}\n{snippet}\n");
            if text.len() >= budget {
                text.truncate(text.floor_char_boundary(budget - 14));
                text += "\n[Truncated]";
                break;
            }
        }
        text
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub status: u16,
    pub tag: Option<String>,
}
impl Fault {
    pub fn content_refusal(&self) -> bool {
        self.status == 403
            && matches!(
                self.tag.as_deref(),
                Some("PROHIBITED_CONTENT" | "CONTENT_FILTER_ERROR")
            )
    }
}
fn error_tag(bytes: &[u8]) -> Option<String> {
    let v: V = serde_json::from_slice(bytes).ok()?;
    let t = v["tag"].as_str()?.trim();
    (!t.is_empty()
        && t.len() <= 64
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| t.to_owned())
}
pub async fn post(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    path: &str,
    body: &V,
) -> Result<(V, Option<i64>), Fault> {
    let r = client
        .post(format!("{}/{path}", base.trim_end_matches('/')))
        .header("x-api-key", key)
        .timeout(Duration::from_secs(20))
        .json(body)
        .send()
        .await
        .map_err(|_| Fault {
            status: 0,
            tag: None,
        })?;
    if !r.status().is_success() {
        let status = r.status().as_u16();
        let req_id = crate::provider::request_id(r.headers()).map(str::to_owned);
        let tag = crate::bounded_body(r, 16 * 1024)
            .await
            .ok()
            .and_then(|b| error_tag(&b));
        tracing::warn!(
            provider = "exa",
            kind = "http",
            status,
            tag = tag.as_deref(),
            request_id = req_id.as_deref(),
            "web request failed"
        );
        return Err(Fault { status, tag });
    }
    let bytes = crate::bounded_body(r, 4 * 1024 * 1024)
        .await
        .map_err(|_| Fault {
            status: 0,
            tag: None,
        })?;
    let v: V = serde_json::from_slice(&bytes).map_err(|_| Fault {
        status: 0,
        tag: None,
    })?;
    if !v["results"].is_array() || !v["error"].is_null() {
        return Err(Fault {
            status: 0,
            tag: None,
        });
    }
    let cost = micros(&v["costDollars"]["total"], &V::Null);
    Ok((v, cost))
}
