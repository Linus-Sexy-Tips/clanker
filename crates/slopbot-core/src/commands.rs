// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    config::{Settings, id},
    spend::{daily, day, fmt, usd},
    store::Store,
};
use anyhow::Result;
#[derive(Debug, PartialEq)]
pub enum Command {
    Basic(String),
    Setting(String, Option<String>),
    Reset(String),
    Change(String, String, String),
    Invalid,
}
pub fn label(provider: &str) -> &str {
    match provider {
        "anthropic" => "Anthropic",
        "opencode-go" => "OpenCode Go",
        "opencode-zen" => "OpenCode Zen",
        "neuralwatt" => "Neuralwatt",
        "exa" => "Exa",
        other => other,
    }
}
pub fn target(kind: &str, s: &str) -> Option<String> {
    let raw = match kind {
        "role" => s.strip_prefix("<@&"),
        "user" => s.strip_prefix("<@!").or_else(|| s.strip_prefix("<@")),
        _ => None,
    };
    let raw = if let Some(x) = raw {
        x.strip_suffix('>')?
    } else {
        s
    };
    id(raw).then(|| raw.to_owned())
}
pub fn parse(
    raw: &str,
    operator: bool,
    resolve: impl Fn(&str, &str) -> Option<String>,
) -> Option<Command> {
    let words: Vec<_> = raw.split_whitespace().collect();
    let lower = words
        .iter()
        .map(|x| x.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let args = lower.iter().map(String::as_str).collect::<Vec<_>>();
    let key = args.join(" ");
    if matches!(key.as_str(), "help" | "status" | "usage" | "usage all") {
        return Some(Command::Basic(key));
    }
    if !operator {
        return None;
    }
    let edit = |op: &str, kind: &str, index: usize| {
        if words.len() != index + 1 {
            return Command::Invalid;
        }
        resolve(kind, words[index]).map_or(Command::Invalid, |id| {
            Command::Change(op.into(), kind.into(), id)
        })
    };
    Some(match args.as_slice() {
        ["access" | "pro" | "personality" | "presence"] => Command::Basic(key),
        ["reset", _] => Command::Reset(resolve("user", words[1])?),
        [s @ ("personality" | "presence"), "reset"] => Command::Setting(s.to_string(), None),
        ["presence", "clear"] => Command::Setting("presence".into(), Some(String::new())),
        [s @ ("personality" | "presence"), "set", ..] => {
            let value = raw.trim_start()[words[0].len()..].trim_start()[words[1].len()..].trim();
            let value = if *s == "presence" {
                words[2..].join(" ")
            } else {
                value.into()
            };
            if value.is_empty()
                || value.encode_utf16().count() > if *s == "presence" { 128 } else { 2000 }
            {
                Command::Invalid
            } else {
                Command::Setting(s.to_string(), Some(value))
            }
        }
        [
            op @ ("grant" | "revoke"),
            k @ ("user" | "role" | "community"),
            ..,
        ] => edit(op, k, 2),
        [op @ ("block" | "unblock"), "user", ..] => edit(op, "user", 2),
        ["admin", op @ ("add" | "remove"), "user", ..] => edit(&format!("admin-{op}"), "user", 3),
        ["pro", op @ ("add" | "remove"), k @ ("user" | "role"), ..] => edit(op, k, 3),
        ["pro" | "admin", "add" | "remove", ..] => Command::Invalid,
        _ => return None,
    })
}
fn mention(kind: &str, id: &str) -> String {
    match kind {
        "user" if !id.starts_with('@') => format!("<@{id}>"),
        "role" => format!("<@&{id}>"),
        _ => id.to_owned(),
    }
}
fn list<'a>(kind: &str, ids: impl Iterator<Item = &'a String>) -> String {
    let s = ids
        .map(|id| mention(kind, id))
        .collect::<Vec<_>>()
        .join(", ");
    if s.is_empty() { "none".into() } else { s }
}
fn members(kind: &str, map: &std::collections::BTreeMap<String, bool>, on: bool) -> String {
    list(kind, map.iter().filter(|(_, v)| **v == on).map(|(k, _)| k))
}
pub struct Answer {
    pub text: String,
    pub audit: bool,
    pub presence: Option<String>,
    pub blocked: Option<String>,
}
pub fn execute(
    s: &Settings,
    db: &Store,
    user: &str,
    roles: &[String],
    cmd: Command,
    status: &str,
) -> Result<Answer> {
    let c = &s.config;
    let p = db.policy(c)?;
    anyhow::ensure!(!p.blocked.contains(user), "blocked user");
    let groups = if c.matrix { "rooms" } else { "communities" };
    let owner = user == c.owner_id;
    let operator = owner || p.admins.contains(user);
    let pro = p.pro(c, user, roles);
    let d = day(&s.zone);
    let mut answer = Answer {
        text: String::new(),
        audit: false,
        presence: None,
        blocked: None,
    };
    let reply = |text: &str| {
        Ok(Answer {
            text: text.into(),
            audit: false,
            presence: None,
            blocked: None,
        })
    };
    let cap = |n| {
        if c.limits.enabled {
            format!(" of {}", fmt(n))
        } else {
            " (uncapped)".into()
        }
    };
    let monthly = cap(usd(c.limits.monthly_usd));
    let limit = daily(c, user, roles, pro);
    let personal = cap(limit);
    let budget = if c.limits.enabled {
        format!(
            "Your daily cap is {}. The shared monthly cap is {}.",
            fmt(limit),
            fmt(usd(c.limits.monthly_usd))
        )
    } else {
        "Spend caps are off.".into()
    };
    if !operator && !matches!(&cmd,Command::Basic(k) if k=="usage"||k=="help") {
        return reply("That command is only for the bot's operator.");
    }
    let usage =
        matches!(&cmd,Command::Basic(k) if matches!(k.as_str(),"usage"|"usage all"|"status"));
    answer.text = match cmd {
        Command::Invalid => "Invalid command or argument. See help for the accepted forms.".into(),
        Command::Reset(id) if owner => {
            let before = db.totals(&id, &d)?.0;
            db.reset(&id, &d)?;
            let id = mention("user", &id);
            format!(
                "Reset {id}'s usage for today (was {}). The monthly total still counts it.",
                fmt(before)
            )
        }
        Command::Setting(k, v) if owner => {
            db.set(&k, v.as_deref())?;
            let value = v.unwrap_or_else(|| {
                if k == "presence" {
                    c.presence.custom_status.clone()
                } else {
                    s.personality.clone()
                }
            });
            if k == "presence" {
                answer.presence = Some(value.clone())
            }
            format!("Updated {k}.\n{value}")
        }
        Command::Change(op, k, id) => {
            let is_admin = p.admins.contains(&id);
            if !owner
                && (op.starts_with("admin-") || (k == "user" && (is_admin || id == c.owner_id)))
            {
                return reply("Only the owner can do that.");
            }
            if op == "admin-remove" && c.admins.contains(&id) {
                return reply("Remove that admin from the config first.");
            }
            if k == "user" {
                if id == c.owner_id && !matches!(op.as_str(), "add" | "remove") {
                    return reply("The owner always has access.");
                }
                if op == "block" && is_admin {
                    return reply("Remove the admin first.");
                }
                if matches!(op.as_str(), "admin-add" | "grant") && p.blocked.contains(&id) {
                    return reply("Unblock that user first.");
                }
                if op == "unblock" && c.access.blocked_users.contains(&id) {
                    return reply("That user is blocked in the config.");
                }
            }
            if k == "community" && !c.guilds.contains_key(&id) {
                return reply(if c.matrix {
                    "List that room in the config first."
                } else {
                    "List that community in the config first."
                });
            }
            let tier = matches!(op.as_str(), "add" | "remove");
            if tier && !c.pro.enabled {
                return reply("The pro tier is disabled.");
            }
            db.change(&op, &k, &id)?;
            if op == "block" {
                answer.blocked = Some(id.clone());
            }
            answer.audit = !owner;
            let result = match op.as_str() {
                "grant" => "granted access",
                "revoke" => "revoked direct access",
                "block" => "blocked",
                "unblock" => "unblocked",
                "add" => "added to pro",
                "remove" => "removed from pro",
                "admin-add" => "added as admin",
                _ => "removed as admin",
            };
            let k = if c.matrix && k == "community" {
                "room"
            } else {
                &k
            };
            format!("{k} {} was {result}.", mention(k, &id))
        }
        Command::Basic(key) => match key.as_str() {
            "help" => {
                let t = s.tier(pro, None);
                let dm = if owner || c.dms.enabled && p.allowed(c, user, None, &[]) {
                    " You can also DM me."
                } else {
                    ""
                };
                let web = if t.searches + t.fetches == 0 {
                    "Web tools are disabled.".into()
                } else {
                    format!(
                        "I can run up to {} web searches and read {} pages via {}.",
                        t.searches,
                        t.fetches,
                        label(&c.tools.provider)
                    )
                };
                let mut h = format!(
                    "**SlopBot** is an AI assistant. I use {} with {} at {} effort{}.\nMention me or reply to my answer to continue.{dm} I send only this reply chain to {}.\n{web}\nCommands: help, usage. {budget}\nSource: <{}>",
                    t.model,
                    label(&t.provider),
                    t.effort,
                    if pro { " (pro)" } else { "" },
                    label(&t.provider),
                    c.source_url
                );
                if c.matrix {
                    h += "\nEnd-to-end encryption (E2EE) ends at SlopBot. I send decrypted prompts and attachments to the configured model provider and queries and URLs to the search provider.";
                }
                if operator && c.matrix {
                    h += "\nstatus, usage all, access, grant/revoke user|room <id>, block/unblock user <id>, pro, pro add/remove user <id>."
                } else if operator {
                    h += "\nstatus, usage all, access, grant/revoke user|role|community <id>, block/unblock user <id>, pro, pro add/remove user|role <id>."
                }
                if owner {
                    h += "\npersonality [set <text>|reset], presence [set <text>|clear|reset], reset <user>, admin add/remove user <id>."
                }
                h
            }
            "usage" => {
                let (a, b) = db.totals(user, &d)?;
                format!(
                    "Today: {}{personal}.\nEveryone this month: {}{monthly}.",
                    fmt(a),
                    fmt(b)
                )
            }
            "usage all" => {
                let mut text = format!(
                    "**Usage this month:** {}{monthly}",
                    fmt(db.totals(user, &d)?.1)
                );
                for (id, a, b) in db.per_user(&d)?.iter().take(50) {
                    let id = mention("user", id);
                    text += &format!("\n{id} — {} this month, {} today", fmt(*b), fmt(*a))
                }
                text
            }
            "status" => {
                let [calls, cost, prompt, read, search, fetch] = db.stats(&d)?;
                let t = s.tier(false, None);
                let pro = if c.pro.enabled {
                    let t = s.tier(true, None);
                    format!(" • Pro {} / {} ({})", label(&t.provider), t.model, t.effort)
                } else {
                    String::new()
                };
                let web = label(&c.tools.provider);
                let cache = if prompt > 0 {
                    format!("{:.0}%", 100. * read as f64 / prompt as f64)
                } else {
                    "n/a".into()
                };
                format!(
                    "SlopBot {} • {status}\n{} / {} ({}){pro} • Web {web} • {} {groups}\nToday: {calls} calls, {}, {cache} cache hits, {search} searches, {fetch} fetches\nMonth: {}{monthly}",
                    env!("CARGO_PKG_VERSION"),
                    label(&t.provider),
                    t.model,
                    t.effort,
                    c.guilds.len(),
                    fmt(cost),
                    fmt(db.totals(user, &d)?.1)
                )
            }
            "personality" if owner => db.setting(&key)?.unwrap_or_else(|| s.personality.clone()),
            "presence" if owner => format!(
                "Current status: {}",
                db.setting(&key)?
                    .unwrap_or_else(|| c.presence.custom_status.clone())
            ),
            "access" | "pro" => {
                let mut text = String::new();
                if key == "access" {
                    let mut roles = p.roles.clone();
                    for (g, group) in &c.guilds {
                        for r in &group.roles {
                            roles.entry(r.clone()).or_insert(true);
                        }
                        if group.everyone {
                            roles.entry(g.clone()).or_insert(true);
                        }
                    }
                    let (groups, other): (std::collections::BTreeMap<_, _>, _) = roles
                        .into_iter()
                        .partition(|(r, _)| c.guilds.contains_key(r));
                    text = format!(
                        "**Access**\nAdmins: {}\nBlocked: {}\nUsers: {}",
                        list("user", p.admins.iter()),
                        list("user", p.blocked.iter()),
                        members("user", &p.users, true)
                    );
                    if c.matrix {
                        text.push_str(&format!(
                            "\nRooms: {}\nRevoked users: {}\nRevoked rooms: {}",
                            members("community", &groups, true),
                            members("user", &p.users, false),
                            members("community", &groups, false)
                        ));
                    } else {
                        text.push_str(&format!("\nRoles: {}\nCommunities: {}\nRevoked users: {}\nRevoked roles: {}\nRevoked communities: {}",members("role",&other,true),members("community",&groups,true),members("user",&p.users,false),members("role",&other,false),members("community",&groups,false)));
                    }
                }
                if c.pro.enabled || key == "pro" {
                    if !c.pro.enabled {
                        return reply("The pro tier is off.");
                    }
                    let tier = s.tier(true, None);
                    if c.matrix {
                        text.push_str(&format!(
                            "\n**Pro** — {} / {} at {} effort\nUsers: {}\nRemoved users: {}",
                            tier.provider,
                            tier.model,
                            tier.effort,
                            members("user", &p.pro_users, true),
                            members("user", &p.pro_users, false)
                        ));
                    } else {
                        text += &format!(
                            "\n**Pro** — {} / {} at {} effort\nUsers: {}\nRoles: {}\nRemoved users: {}\nRemoved roles: {}",
                            tier.provider,
                            tier.model,
                            tier.effort,
                            members("user", &p.pro_users, true),
                            members("role", &p.pro_roles, true),
                            members("user", &p.pro_users, false),
                            members("role", &p.pro_roles, false)
                        )
                    }
                }
                text
            }
            _ => "Only the owner can do that.".into(),
        },
        _ => "Only the owner can do that.".into(),
    };
    if usage && c.limits.enabled {
        let z = jiff::Timestamp::now().to_zoned_datetime(s.zone.clone());
        answer.text += &format!(
            "\nDaily reset at {}. Monthly reset on {} at midnight ({}).",
            z.tomorrow()?.start_of_day()?.strftime("%F %R %Z"),
            z.date().last_of_month().tomorrow()?,
            c.timezone
        );
    }
    if usage && db.unknown_month.as_deref() == Some(&d[..7]) {
        answer.text += "\nTotals exclude charges the provider did not report."
    }
    Ok(answer)
}
