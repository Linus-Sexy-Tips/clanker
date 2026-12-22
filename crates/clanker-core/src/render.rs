// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{V, array, string};
use regex::Regex;
use std::sync::LazyLock;
use url::Url;
pub fn units(s: &str) -> usize {
    s.encode_utf16().count()
}
pub fn cut(s: &str, max: usize) -> &str {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        n += c.len_utf16();
        if n > max {
            return &s[..i];
        }
    }
    s
}
pub fn plain(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control()
                || matches!(c,'\u{202A}'..='\u{202E}'|'\u{2066}'..='\u{2069}')
                || "[]<>*_\x60|~@\\#".contains(c)
            {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
pub fn split(s: &str, max: usize) -> Vec<String> {
    let mut out = vec![];
    let mut rest = s.trim();
    let mut fence = String::new();
    while !rest.is_empty() {
        let prefix = if fence.is_empty() {
            String::new()
        } else {
            format!("{fence}\n")
        };
        let room = max.saturating_sub(units(&prefix));
        let chunk = cut(rest, room);
        if chunk.len() == rest.len() {
            out.push(prefix + rest);
            break;
        }
        let chunk = cut(chunk, room.saturating_sub(4));
        if chunk.is_empty() {
            break;
        }
        let end = ["\n\n", "\n", " "]
            .iter()
            .find_map(|p| chunk.rfind(p).filter(|&i| i >= chunk.len() / 2))
            .unwrap_or(chunk.len());
        let (piece, next) = rest.split_at(end);
        for line in piece.lines() {
            let line = line.trim_start();
            if line.starts_with("\x60\x60\x60") {
                if fence.is_empty() {
                    fence = cut(line, 100.min(max / 4)).to_string()
                } else {
                    fence.clear()
                }
            }
        }
        let mut part = prefix + piece.trim_end();
        if !fence.is_empty() {
            part += "\n\x60\x60\x60"
        }
        if !part.trim().is_empty() {
            out.push(part)
        }
        rest = next.trim_start_matches('\n');
    }
    out
}
#[derive(Default)]
pub struct Sources {
    pub results: Vec<(String, String)>,
    pub fetched: Vec<String>,
    pub cited: Vec<(String, String)>,
    docs: Vec<(String, String, String)>,
}
impl Sources {
    pub fn add(&mut self, url: &str, title: &str) -> usize {
        if let Some(i) = self.results.iter().position(|r| r.0 == url) {
            return i + 1;
        }
        self.results.push((url.into(), title.into()));
        self.results.len()
    }

    pub fn documents(&mut self, blocks: &[V]) {
        for b in blocks
            .iter()
            .filter(|b| b["type"] == "web_fetch_tool_result" && b["content"]["url"].is_string())
        {
            let doc = &b["content"]["content"];
            self.docs.push((
                string(&b["content"]["url"]).into(),
                string(&doc["title"]).into(),
                string(&doc["source"]["data"]).into(),
            ))
        }
    }
    fn citation(&self, c: &V) -> Option<(String, String)> {
        let title = c["title"].as_str().unwrap_or(string(&c["document_title"]));
        if let Some(url) = c["url"].as_str().or(c["source"].as_str()) {
            return Some((url.into(), title.into()));
        }
        let cited = string(&c["cited_text"]);
        let doc = c["document_index"]
            .as_u64()
            .and_then(|i| self.docs.get(i as usize))
            .filter(|d| d.1 == title)
            .or_else(|| self.docs.iter().find(|d| !title.is_empty() && d.1 == title))
            .or_else(|| {
                self.docs
                    .iter()
                    .find(|d| !cited.is_empty() && d.2.contains(cited))
            })?;
        Some((doc.0.clone(), doc.1.clone()))
    }
    fn number(&mut self, pair: (String, String)) -> Option<usize> {
        let url = Url::parse(&pair.0).ok()?;
        if !matches!(url.scheme(), "https" | "http")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.as_str().len() > 2048
        {
            return None;
        }
        if let Some(i) = self.cited.iter().position(|x| x.0 == url.as_str()) {
            if self.cited[i].1.is_empty() {
                self.cited[i].1 = pair.1
            }
            return Some(i + 1);
        }
        if self.cited.len() >= 10 {
            return None;
        }
        self.cited.push((url.into(), pair.1));
        Some(self.cited.len())
    }
    pub fn collect(&mut self, blocks: &[V], text: &mut String) {
        self.documents(blocks);
        let mut gap = !text.is_empty();
        for b in blocks {
            if matches!(string(&b["type"]), "tool_use" | "server_tool_use") {
                gap = true
            }
            if b["type"] != "text" {
                continue;
            }
            let piece = string(&b["text"]);
            if gap
                && !piece.is_empty()
                && !text.is_empty()
                && !piece.starts_with(char::is_whitespace)
                && !text.ends_with(char::is_whitespace)
            {
                text.push_str("\n\n")
            }
            if !piece.is_empty() {
                gap = false
            }
            text.push_str(piece);
            let mut markers = String::new();
            for c in array(&b["citations"]) {
                if let Some(pair) = self.citation(c)
                    && let Some(n) = self.number(pair)
                {
                    let marker = format!("[{n}]");
                    if !markers.contains(&marker) {
                        markers += &marker
                    }
                }
            }
            if !markers.is_empty() && text.matches("\x60\x60\x60").count().is_multiple_of(2) {
                let end = text.trim_end().len();
                if end > 0 {
                    markers.insert(0, ' ')
                }
                text.insert_str(end, &markers)
            }
        }
    }
    pub fn finish(&mut self, text: &str) -> String {
        static MARK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?s)\x60{3}.*?(?:\x60{3}|$)|\x60[^\x60\n]*\x60|\[(\d+)\]").unwrap()
        });
        let mut body = String::new();
        let mut last = 0;
        for m in MARK.captures_iter(text) {
            let whole = m.get(0).unwrap();
            let start = whole.start();
            if m.get(1).is_none()
                || text[whole.end()..].starts_with('(')
                || text[..start].ends_with(|c: char| c.is_alphanumeric() || c == '_')
            {
                continue;
            }
            if let Some(pair) = m[1]
                .parse::<usize>()
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| self.results.get(i))
                .cloned()
                && let Some(n) = self.number(pair)
            {
                body += &text[last..start];
                let marker = format!("[{n}]");
                if !body.ends_with(&marker) {
                    body += &marker
                }
                last = whole.end()
            }
        }
        body += &text[last..];
        if self.cited.is_empty() {
            let mut chosen: Vec<_> = self
                .results
                .iter()
                .filter(|r| text.contains(&r.0))
                .cloned()
                .collect();
            if chosen.is_empty() {
                chosen.extend(
                    self.results
                        .iter()
                        .filter(|r| self.fetched.contains(&r.0))
                        .cloned(),
                )
            }
            if chosen.is_empty() {
                chosen.extend(self.results.iter().take(5).cloned())
            }
            for p in chosen {
                self.number(p);
            }
        }
        let mut out = body.trim().to_owned();
        if !out.matches("\x60\x60\x60").count().is_multiple_of(2) {
            out += "\n\x60\x60\x60"
        }
        if !self.cited.is_empty() {
            out += "\n\n**Sources**"
        }
        for (i, (url, title)) in self.cited.iter().enumerate() {
            let name = plain(title);
            let parsed = Url::parse(url).unwrap();
            let label = if name.is_empty() || title.contains('@') || title.contains("://") {
                parsed.host_str().unwrap_or("link")
            } else {
                cut(&name, 150)
            };
            out += &format!("\n{}. [{}](<{url}>)", i + 1, label.replace(':', "\\:"))
        }
        out
    }
}
