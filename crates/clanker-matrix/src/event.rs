// SPDX-License-Identifier: AGPL-3.0-or-later
use clanker_core::{V, array, string};
use matrix_sdk::deserialized_responses::{TimelineEvent, VerificationLevel, VerificationState};
use percent_encoding::percent_decode_str;
use regex::Regex;
use std::sync::LazyLock;
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trust {
    Plain,
    Unknown,
    Signed,
    Verified,
}
impl Trust {
    pub fn allows(self, privileged: bool, strict: bool) -> bool {
        self == Self::Verified || !privileged && (!strict || self == Self::Signed)
    }
}
#[derive(Clone)]
pub struct Message {
    pub raw: V,
    pub trust: Trust,
}
impl Message {
    pub fn read(event: &TimelineEvent) -> anyhow::Result<Self> {
        let raw: V = serde_json::from_str(event.raw().json().get())?;
        let trust = match event.encryption_info() {
            None => Trust::Plain,
            Some(i) if i.sender.as_str() == string(&raw["sender"]) && i.sender_device.is_some() => {
                match i.verification_state {
                    VerificationState::Verified => Trust::Verified,
                    VerificationState::Unverified(VerificationLevel::UnverifiedIdentity) => {
                        Trust::Signed
                    }
                    _ => Trust::Unknown,
                }
            }
            _ => Trust::Unknown,
        };
        Ok(Self { raw, trust })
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
    pub fn regular(&self) -> bool {
        self.raw["type"] == "m.room.message"
            && self.raw["unsigned"]["redacted_because"].is_null()
            && self.rel()["rel_type"] != "m.replace"
            && self.content()["m.new_content"].is_null()
            && matches!(
                string(&self.content()["msgtype"]),
                "m.text" | "m.emote" | "m.image" | "m.video" | "m.audio" | "m.file"
            )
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
    pub fn addressed(
        &self,
        bot: &str,
        prefix: &str,
        dm: bool,
        reply: bool,
        known: bool,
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
            Regex::new(r#"(?i)<a\s+[^>]*?\bhref=["']https://matrix\.to/#/([^"'?]+)"#).unwrap()
        });
        let html = string(&self.content()["formatted_body"])
            .rsplit("</mx-reply>")
            .next()
            .unwrap_or_default();
        let pill = PILL.captures_iter(html).any(|c| {
            percent_decode_str(&c[1])
                .decode_utf8()
                .is_ok_and(|s| s == bot)
        });
        if !(dm || reply || known || command.is_some() || explicit || exact || pill) {
            return None;
        }
        let stripped = command
            .or_else(|| text.strip_prefix(bot).filter(|_| exact))
            .unwrap_or(text)
            .trim_start_matches([':', ','])
            .trim();
        Some(stripped.to_owned())
    }
}
