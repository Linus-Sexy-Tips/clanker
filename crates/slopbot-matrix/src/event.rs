// SPDX-License-Identifier: AGPL-3.0-or-later
use matrix_sdk::deserialized_responses::{TimelineEvent, VerificationLevel, VerificationState};
use percent_encoding::percent_decode_str;
use regex::Regex;
use slopbot_core::{V, array, string};
use std::sync::LazyLock;
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trust {
    Rejected,
    Plain,
    Unknown,
    Signed,
    Verified,
}
impl Trust {
    pub fn from_device(matches: bool, device: bool, state: &VerificationState) -> Self {
        if !matches {
            return Self::Rejected;
        }
        match state {
            VerificationState::Verified if device => Self::Verified,
            VerificationState::Unverified(VerificationLevel::UnverifiedIdentity) if device => {
                Self::Signed
            }
            VerificationState::Unverified(
                VerificationLevel::None(_) | VerificationLevel::UnsignedDevice,
            ) => Self::Unknown,
            _ => Self::Rejected,
        }
    }
    pub fn allows(self, privileged: bool, strict: bool) -> bool {
        self != Self::Rejected
            && (self == Self::Verified || !privileged && (!strict || self == Self::Signed))
    }
    pub fn permits(self, privileged: bool, strict: bool, encrypted: bool) -> bool {
        self.allows(privileged, strict)
            && if encrypted {
                self != Self::Plain
            } else {
                !privileged && self == Self::Plain
            }
    }
}
#[derive(Clone)]
pub struct Message {
    pub raw: V,
    pub trust: Trust,
    pub read_at: std::time::Instant,
}
impl Message {
    pub fn read(event: &TimelineEvent) -> anyhow::Result<Self> {
        let raw: V = serde_json::from_str(event.raw().json().get())?;
        let trust = match event.encryption_info() {
            None => Trust::Plain,
            Some(i) => Trust::from_device(
                i.sender.as_str() == string(&raw["sender"]),
                i.sender_device.is_some(),
                &i.verification_state,
            ),
        };
        Ok(Self {
            raw,
            trust,
            read_at: std::time::Instant::now(),
        })
    }
    pub fn sender(&self) -> &str {
        string(&self.raw["sender"])
    }
    pub fn id(&self) -> &str {
        string(&self.raw["event_id"])
    }
    pub fn time(&self) -> i64 {
        self.raw["origin_server_ts"].as_i64().unwrap_or(0)
    }
    pub fn content(&self) -> &V {
        &self.raw["content"]
    }
    fn rel(&self) -> &V {
        &self.content()["m.relates_to"]
    }
    pub fn invalidates(&self) -> Option<&str> {
        if self.raw["type"] == "m.room.redaction" {
            self.raw["redacts"]
                .as_str()
                .or(self.content()["redacts"].as_str())
        } else if self.rel()["rel_type"] == "m.replace" {
            self.rel()["event_id"].as_str()
        } else {
            None
        }
    }
    pub fn automated(&self) -> bool {
        let c = self.content();
        c["msgtype"] == "m.notice"
            || c["m.automated"] == true
            || c["org.matrix.msc1767.automated"] == true
    }
    pub fn historical(&self) -> bool {
        self.regular() || self.content()["msgtype"] == "m.notice" && self.valid_message()
    }
    pub fn regular(&self) -> bool {
        self.valid_message()
            && matches!(
                string(&self.content()["msgtype"]),
                "m.text" | "m.emote" | "m.image" | "m.video" | "m.audio" | "m.file"
            )
    }
    fn valid_message(&self) -> bool {
        self.trust != Trust::Rejected
            && self.raw["type"] == "m.room.message"
            && self.raw["unsigned"]["redacted_because"].is_null()
            && self.rel()["rel_type"] != "m.replace"
            && self.content()["m.new_content"].is_null()
    }
    pub fn thread(&self) -> Option<&str> {
        self.rel()["event_id"]
            .as_str()
            .filter(|_| self.rel()["rel_type"] == "m.thread")
    }
    pub fn parent(&self) -> Option<&str> {
        self.rel()["m.in_reply_to"]["event_id"]
            .as_str()
            .filter(|_| self.thread().is_none() || self.rel()["is_falling_back"] != true)
    }
    pub fn body(&self) -> &str {
        let body = string(&self.content()["body"]);
        if body.starts_with("> ")
            && self.rel()["m.in_reply_to"].is_object()
            && let Some((_, text)) = body.split_once("\n\n")
        {
            return text;
        }
        body
    }
    pub fn invalidation(&self, bot: &str) -> Option<&str> {
        self.invalidates()
            .filter(|_| self.sender() != bot || self.raw["type"] == "m.room.redaction")
    }
    pub fn addressed(
        &self,
        bot: &str,
        prefix: &str,
        dm: bool,
        reply: bool,
        known: bool,
        display: Option<&str>,
    ) -> Option<String> {
        if self.sender() == bot || !self.regular() {
            return None;
        }
        let text = self.body().trim();
        let command = text
            .strip_prefix(prefix)
            .filter(|s| s.is_empty() || s.starts_with(char::is_whitespace));
        let explicit = array(&self.content()["m.mentions"]["user_ids"])
            .iter()
            .any(|u| u == bot);
        let exact = text.split_whitespace().any(|s| {
            s.trim_matches(['(', ',', ')', '<', '>'])
                .trim_end_matches(':')
                == bot
        });
        static PILL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?i)<a\s+[^>]*?\bhref=["']https://matrix\.to/#/([^"'?]+)(?:\?[^"']*)?["'][^>]*>([^<]*)</a>"#).unwrap()
        });
        let html = string(&self.content()["formatted_body"])
            .rsplit("</mx-reply>")
            .next()
            .unwrap_or_default();
        let pill = PILL.captures_iter(html).find(|c| {
            percent_decode_str(&c[1])
                .decode_utf8()
                .is_ok_and(|s| s == bot)
        });
        static MARKDOWN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^\[[^\]\n]*\]\(https://matrix\.to/#/([^) ?]+)(?:\?[^)\n]*)?\)").unwrap()
        });
        let markdown = MARKDOWN
            .captures(text)
            .filter(|c| {
                percent_decode_str(&c[1])
                    .decode_utf8()
                    .is_ok_and(|s| s == bot)
            })
            .map(|c| text[c.get(0).unwrap().end()..].trim_start_matches([':', ',', '.', '!', '?']));
        if !(dm
            || reply
            || known
            || command.is_some()
            || explicit
            || exact
            || pill.is_some()
            || markdown.is_some())
        {
            return None;
        }
        let label = pill.as_ref().map(|c| {
            c[2].replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&")
        });
        let mention = [
            label.as_deref(),
            display.filter(|_| explicit || pill.is_some()),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .find_map(|label| {
            text.strip_prefix(label)
                .or_else(|| text.strip_prefix('@')?.strip_prefix(label))
                .filter(|tail| {
                    tail.is_empty()
                        || tail.starts_with([':', ','])
                        || tail.starts_with(char::is_whitespace)
                })
        });
        let stripped = command
            .or(markdown)
            .or_else(|| text.strip_prefix(bot).filter(|_| exact))
            .or(mention)
            .unwrap_or(text)
            .trim_start()
            .trim_start_matches([':', ','])
            .trim();
        Some(stripped.to_owned())
    }
}
