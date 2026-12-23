// SPDX-License-Identifier: AGPL-3.0-or-later
use anyhow::{Context, Result, ensure};
use matrix_sdk::ruma::{RoomId, ServerName, UserId};
use serde::Deserialize;
use slopbot_core::{
    commands::{self, Command},
    config::{Config, Guild, Settings},
    store::Policy,
};
use std::{collections::BTreeMap, path::Path};
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Matrix {
    pub homeserver_url: String,
    pub device_id: String,
    pub user_id: String,
    pub owner: String,
    #[serde(default)]
    pub admins: Vec<String>,
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub rooms: BTreeMap<String, RoomConfig>,
    #[serde(default)]
    pub e2ee: E2ee,
    #[serde(default = "prefix")]
    pub command_prefix: String,
    #[serde(default = "yes")]
    pub stream: bool,
    #[serde(default = "interval")]
    pub edit_interval_ms: u64,
    #[serde(default)]
    pub read_receipts: bool,
}
fn prefix() -> String {
    "!slopbot".into()
}
fn interval() -> u64 {
    3000
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Access {
    pub users: Vec<String>,
    pub blocked_users: Vec<String>,
    pub inviters: Vec<String>,
    pub leave_unlisted: bool,
}
impl Default for Access {
    fn default() -> Self {
        Self {
            users: vec![],
            blocked_users: vec![],
            inviters: vec![],
            leave_unlisted: true,
        }
    }
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RoomConfig {
    pub everyone: bool,
    pub min_power_level: Option<i64>,
    pub prompt: Option<String>,
    pub model: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct E2ee {
    pub key_backup: bool,
    pub strict_verification: bool,
}

fn exact(id: &str) -> bool {
    !id.contains(['*', '?']) && !id.contains(char::is_whitespace) && !id.contains(char::is_control)
}
pub fn user(id: &str) -> bool {
    exact(id) && UserId::parse(id).is_ok() && !id.starts_with("@:")
}
pub fn room(id: &str) -> bool {
    exact(id)
        && RoomId::parse(id).is_ok()
        && id.len() > 1
        && id
            .split_once(':')
            .is_none_or(|(local, server)| local.len() > 1 && ServerName::parse(server).is_ok())
}

pub fn parse(text: &str, dir: &Path) -> Result<(Settings, Matrix)> {
    use slopbot_core::config::{decode, table};
    let mut table = table(text)?;
    let m: Matrix = decode(
        table.remove("matrix").context("matrix: missing settings")?,
        "matrix.",
    )?;
    for k in [
        "owner_id",
        "access",
        "guilds",
        "gateway_url",
        "api_url",
        "allow_private_media",
    ] {
        ensure!(!table.contains_key(k), "{k}: Fluxer-only key");
    }
    let mut c: Config = decode(table.into(), "")?;
    let url = Url::parse(&m.homeserver_url).context("matrix.homeserver_url: invalid URL")?;
    ensure!(
        (url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && !m.homeserver_url.contains('@')
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "matrix.homeserver_url: expected HTTPS homeserver origin (or loopback HTTP)"
    );
    ensure!(user(&m.user_id), "matrix.user_id: invalid MXID");
    ensure!(
        m.user_id != m.owner,
        "matrix.owner: must differ from matrix.user_id"
    );
    ensure!(
        !m.device_id.is_empty() && exact(&m.device_id),
        "matrix.device_id: missing or invalid device ID"
    );
    for (k, values) in [
        ("admins", &m.admins),
        ("access.inviters", &m.access.inviters),
    ] {
        for (i, v) in values.iter().enumerate() {
            ensure!(user(v), "matrix.{k}[{i}]: invalid MXID");
        }
    }
    ensure!(
        !m.command_prefix.is_empty() && !m.command_prefix.contains(char::is_whitespace),
        "matrix.command_prefix: expected a single nonempty word"
    );
    ensure!(
        (1000..=60000).contains(&m.edit_interval_ms),
        "matrix.edit_interval_ms: expected 1000 to 60000"
    );
    ensure!(c.pro.roles.is_empty(), "pro.roles: Matrix has no roles");
    for (i, o) in c.limits.overrides.iter().enumerate() {
        ensure!(
            o.role.is_none(),
            "limits.overrides[{i}].role: Matrix has no roles"
        );
    }
    c.matrix = true;
    c.owner_id = m.owner.clone();
    c.admins = m.admins.clone();
    c.access.users = m.access.users.clone();
    c.access.blocked_users = m.access.blocked_users.clone();
    for (id, r) in &m.rooms {
        ensure!(
            r.prompt.as_ref().is_none_or(|x| x.len() <= 2000),
            "matrix.rooms.prompt: at most 2000 bytes"
        );
        ensure!(
            r.model.as_ref().is_none_or(|x| !x.trim().is_empty()
                && ((c.model.provider != "anthropic"
                    && (!c.pro.enabled || c.pro.provider.as_deref() != Some("anthropic")))
                    || slopbot_core::spend::prices(&c.prices, x).is_some())),
            "matrix.rooms.model: empty or missing prices"
        );
        c.guilds.insert(
            id.clone(),
            Guild {
                everyone: r.everyone,
                ..Default::default()
            },
        );
    }
    let mut s = Settings::validate(c, dir, user, room)?;
    if s.config.model.system_prompt_file.is_empty() {
        s.base = s
            .base
            .replace("Fluxer, a chat platform similar to Discord", "Matrix");
    }
    Ok((s, m))
}
impl Matrix {
    pub fn invite(&self, c: &Config, p: &Policy, room: &str, by: &str, direct: bool) -> bool {
        !p.blocked.contains(by)
            && (by == self.owner
                || p.admins.contains(by)
                || self.access.inviters.iter().any(|u| u == by))
            && (self.rooms.contains_key(room)
                || direct && (c.dms.enabled || by == self.owner) && p.allowed(c, by, None, &[]))
    }
}
pub fn command(body: &str, operator: bool) -> Option<Command> {
    let args: Vec<_> = body.split_whitespace().collect();
    if operator
        && args.len() >= 2
        && ["grant", "revoke"].contains(&args[0].to_ascii_lowercase().as_str())
        && args[1].eq_ignore_ascii_case("room")
    {
        return Some(if args.len() == 3 && room(args[2]) {
            Command::Change(
                args[0].to_ascii_lowercase(),
                "community".into(),
                args[2].into(),
            )
        } else {
            Command::Invalid
        });
    }
    commands::parse(body, operator, |kind, id| {
        (kind == "user" && user(id)).then(|| id.into())
    })
}
