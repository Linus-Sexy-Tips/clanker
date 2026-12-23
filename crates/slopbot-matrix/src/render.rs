// SPDX-License-Identifier: AGPL-3.0-or-later
use pulldown_cmark::{Event, Parser, Tag};
use slopbot_core::{
    V, json,
    render::{split, units},
};
use url::Url;

// Generate only these elements. Model HTML, image URLs, titles, and code
// language strings never become markup or attributes.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
pub fn html(text: &str) -> String {
    let mut out = String::new();
    let mut ends = vec![];
    for event in Parser::new_ext(text, pulldown_cmark::Options::ENABLE_TABLES) {
        match event {
            Event::Start(tag) => {
                let (start, end) = match tag {
                    Tag::Paragraph => ("<p>", "</p>"),
                    Tag::Heading { .. } | Tag::Strong => ("<strong>", "</strong>"),
                    Tag::BlockQuote(_) => ("<blockquote>", "</blockquote>"),
                    Tag::CodeBlock(_) => ("<pre><code>", "</code></pre>"),
                    Tag::List(None) => ("<ul>", "</ul>"),
                    Tag::List(Some(1)) => ("<ol>", "</ol>"),
                    Tag::List(Some(start)) => {
                        out.push_str(&format!("<ol start=\"{start}\">"));
                        ("", "</ol>")
                    }
                    Tag::Table(_) => ("<table>", "</table>"),
                    Tag::TableHead => ("<thead><tr>", "</tr></thead>"),
                    Tag::TableRow => ("<tr>", "</tr>"),
                    Tag::TableCell if ends.last() == Some(&"</tr></thead>") => ("<th>", "</th>"),
                    Tag::TableCell => ("<td>", "</td>"),
                    Tag::Item => ("<li>", "</li>"),
                    Tag::Emphasis => ("<em>", "</em>"),
                    Tag::Link { dest_url, .. } => {
                        if let Ok(url) = Url::parse(&dest_url)
                            && matches!(url.scheme(), "http" | "https")
                            && url.host().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                        {
                            out.push_str(&format!("<a href=\"{}\">", escape(url.as_str())));
                            ("", "</a>")
                        } else {
                            ("", "")
                        }
                    }
                    _ => ("", ""),
                };
                out.push_str(start);
                ends.push(end);
            }
            Event::End(_) => out.push_str(ends.pop().unwrap_or_default()),
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => out.push_str(&escape(&t)),
            Event::Code(t) => out.push_str(&format!("<code>{}</code>", escape(&t))),
            Event::SoftBreak | Event::HardBreak => out.push_str("<br>"),
            Event::Rule => out.push_str("<hr>"),
            _ => {}
        }
    }
    out
}
pub fn relation(parent: &str, thread: Option<&str>) -> V {
    let mut rel = json!({"m.in_reply_to":{"event_id":parent}});
    if let Some(id) = thread {
        rel["rel_type"] = json!("m.thread");
        rel["event_id"] = json!(id);
        rel["is_falling_back"] = json!(false);
    }
    rel
}
pub fn content(body: &str, notice: bool, relation: &V, edit: Option<&str>) -> V {
    let mut msg = json!({"msgtype":if notice{"m.notice"}else{"m.text"},"body":body,"format":"org.matrix.custom.html","formatted_body":html(body),"m.mentions":{}});
    if let Some(id) = edit {
        let new = msg.clone();
        msg["body"] = json!(format!("* {body}"));
        msg["formatted_body"] = json!(format!("* {}", msg["formatted_body"].as_str().unwrap()));
        msg["m.new_content"] = new;
        msg["m.relates_to"] = json!({"rel_type":"m.replace","event_id":id});
    } else if !relation.is_null() {
        msg["m.relates_to"] = relation.clone();
    }
    msg
}
// Megolm base64 expands the payload by 4/3. Leave another 16 KiB for
// relation metadata, encryption headers, signatures, and the event envelope.
const MAX_CONTENT: usize = 36 * 1024;
pub fn parts(body: &str, notice: bool, rel: &V, edit: Option<&str>) -> anyhow::Result<Vec<V>> {
    let mut max = units(body).clamp(256, 16000);
    loop {
        let mut out = vec![];
        anyhow::ensure!(max >= 2 && !body.trim().is_empty(), "event cannot fit");
        let chunks = split(body, max);
        for (i, part) in chunks.iter().enumerate() {
            let msg = content(part, notice, rel, edit.filter(|_| i == 0));
            if serde_json::to_vec(&msg).unwrap().len() > MAX_CONTENT {
                break;
            }
            out.push(msg);
        }
        if !out.is_empty() && out.len() == chunks.len() {
            return Ok(out);
        }
        max /= 2;
    }
}
