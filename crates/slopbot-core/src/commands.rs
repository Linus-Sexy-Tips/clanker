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
        "lyber" => "Lyber.ai",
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
#[derive(Default)]
pub struct StatusContext {
    pub connection: String,
    pub uptime_secs: u64,
    pub active: usize,
    pub queued: usize,
    pub replay_entries: usize,
    pub group_names: std::collections::HashMap<String, String>,
}
fn format_duration(secs: u64) -> String {
    if secs < 60 {
        return "less than 1 min".into();
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{mins} min");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        return if rem_mins == 0 {
            format!("{hours} h")
        } else {
            format!("{hours} h {rem_mins} min")
        };
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    if rem_hours == 0 {
        format!("{days} d")
    } else {
        format!("{days} d {rem_hours} h")
    }
}
fn named_group(names: &std::collections::HashMap<String, String>, id: &str) -> String {
    match names.get(id).filter(|n| !n.is_empty()) {
        Some(name) => format!("{name} ({id})"),
        None => id.to_owned(),
    }
}
pub fn execute(
    s: &Settings,
    db: &Store,
    user: &str,
    roles: &[String],
    cmd: Command,
    status: &StatusContext,
) -> Result<Answer> {
    let c = &s.config;
    let p = db.policy(c)?;
    anyhow::ensure!(!p.blocked.contains(user), "blocked user");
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
            "Limits: {} {} per day, {} per month for everyone.",
            fmt(limit),
            if pro { "for you" } else { "per person" },
            fmt(usd(c.limits.monthly_usd))
        )
    } else {
        "Limits: spend caps are off (usage is still tracked).".into()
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
                let via_web = if c.tools.provider == "exa" {
                    " via Exa"
                } else {
                    ""
                };
                let web = match (t.searches > 0, t.fetches > 0) {
                    (true, true) => format!("I can search the web and read links{via_web}."),
                    (true, false) => format!("I can search the web{via_web}."),
                    (false, true) => format!("I can read links{via_web}."),
                    (false, false) => "I can't use the web.".into(),
                };
                let model_line = if t.provider == "anthropic" {
                    format!(
                        "with Claude (`{}`, effort {}) from Anthropic.",
                        t.model, t.effort
                    )
                } else {
                    format!(
                        "with `{}` (effort {}) via {}.",
                        t.model,
                        t.effort,
                        label(&t.provider)
                    )
                };
                let mut lines = vec![
                    format!(
                        "**SlopBot** is an AI assistant: a bot, not a person. It answers {}{model_line}",
                        if pro { "you (pro) " } else { "" }
                    ),
                    String::new(),
                ];
                if c.matrix {
                    lines.push(format!(
                        "- Mention me, reply to one of my messages, or start with `!slopbot` to ask a question.{dm}"
                    ));
                    lines.push(format!(
                        "- I only see the reply chain or thread you're in, not the rest of the room. End-to-end encryption (E2EE) ends at SlopBot: decrypted prompts and attachments are sent to {} to write the answer.",
                        label(&t.provider)
                    ));
                    lines.push(format!("- {web}"));
                    lines.push(
                        "- Commands: mention me or use `!slopbot` with just `help` or `usage`."
                            .into(),
                    );
                } else {
                    lines.push(format!(
                        "- Mention me with a question, or reply to one of my messages to continue.{dm}"
                    ));
                    lines.push(format!(
                        "- I only see the reply chain you're in, not the rest of the channel. That chain is sent to {} to write the answer.",
                        label(&t.provider)
                    ));
                    lines.push(format!("- {web}"));
                    lines.push("- Commands: mention me with just `help` or `usage`.".into());
                }
                lines.push(String::new());
                lines.push(budget);
                lines.push(format!("Source code (AGPL-3.0): <{}>", c.source_url));
                if operator {
                    lines.push(String::new());
                    lines.push(if owner {
                        "Owner commands:".into()
                    } else {
                        "Admin commands (you can't change the owner's or other admins' access):"
                            .into()
                    });
                    if owner {
                        lines.push("- `personality`: show the personality and response style; `personality set <text>` replaces it, `personality reset` restores the default".into());
                        lines.push("- `presence`: show the bot's status message; `presence set <text>` changes it, `presence clear` removes it, `presence reset` restores the config's".into());
                    }
                    lines.push("- `access`: who may use the bot, and who gets the pro tier".into());
                    if c.matrix {
                        lines.push("- `grant user <@user:server>`, `revoke user <@user:server>`: direct access by Matrix user ID".into());
                        lines.push("- `grant room <!room>`, `revoke room <!room>`: every member of a listed room (not in DMs)".into());
                        lines.push("- `block user <@user:server>`, `unblock user <@user:server>`: a blocked user can't use the bot, whatever their grants".into());
                        lines.push("- `pro`: who gets the pro tier; `pro add user <@user:server>`, `pro remove user <@user:server>`".into());
                    } else {
                        lines.push("- `grant user @user`, `grant role @role`, `revoke user @user`, `revoke role @role` (IDs work too)".into());
                        lines.push("- `grant community <ID>`, `revoke community <ID>`: every member of a listed community (not in DMs)".into());
                        lines.push("- `block user @user`, `unblock user @user`: a blocked user can't use the bot, whatever their grants and roles".into());
                        lines.push("- `pro`: who gets the pro tier; `pro add user @user`, `pro add role @role`, `pro remove user @user`, `pro remove role @role` (IDs work too)".into());
                    }
                    lines.push("- `status`, `usage all`".into());
                    if owner {
                        let target = if c.matrix { "<@user:server>" } else { "@user" };
                        lines.push(format!("- `admin add user {target}`, `admin remove user {target}`: admins can use the commands above except personality, presence and reset, and can't change your or other admins' access"));
                        lines.push(format!("- `reset {target}`: clear the user's usage for today (the monthly total keeps counting it)"));
                    }
                }
                lines.join("\n")
            }
            "usage" => {
                let (a, b) = db.totals(user, &d)?;
                format!(
                    "Your usage today: {}{personal}.\nEveryone this month: {}{monthly}.",
                    fmt(a),
                    fmt(b)
                )
            }
            "usage all" => {
                let rows = db.per_user(&d)?;
                let mut lines = vec![format!(
                    "**Usage this month:** {}{monthly}",
                    fmt(db.totals(user, &d)?.1)
                )];
                if rows.is_empty() {
                    lines.push("No requests yet this month.".into());
                } else {
                    for (id, a, b) in rows.iter().take(50) {
                        lines.push(format!(
                            "- {}: {} this month, {} today",
                            mention("user", id),
                            fmt(*b),
                            fmt(*a)
                        ));
                    }
                    if rows.len() > 50 {
                        lines.push(format!("…and {} more.", rows.len() - 50));
                    }
                }
                lines.join("\n")
            }
            "status" => {
                let [calls, cost, input, written, read, search, fetch] = db.stats(&d)?;
                let prompt = input + written + read;
                let t = s.tier(false, None);
                let std = format!(
                    "`{}` ({}, effort {})",
                    t.model,
                    label(&t.provider),
                    t.effort
                );
                let pro = if c.pro.enabled {
                    let t = s.tier(true, None);
                    format!(
                        "; pro: `{}` ({}, effort {})",
                        t.model,
                        label(&t.provider),
                        t.effort
                    )
                } else {
                    String::new()
                };
                let web = if c.tools.provider == "exa" {
                    "; web: Exa"
                } else {
                    ""
                };
                let cache = if prompt > 0 {
                    format!("{:.0}%", 100. * read as f64 / prompt as f64)
                } else {
                    "n/a".into()
                };
                let mut group_ids: Vec<&String> = c.guilds.keys().collect();
                group_ids.sort();
                let groups_list = if group_ids.is_empty() {
                    "none".into()
                } else {
                    group_ids
                        .into_iter()
                        .map(|id| named_group(&status.group_names, id))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let plural = |n: i64, one: &str, many: &str| {
                    format!("{n} {}", if n == 1 { one } else { many })
                };
                let conn_prefix = if c.matrix { "sync" } else { "gateway" };
                let conn_state = if status.connection.is_empty() {
                    "unknown"
                } else {
                    status.connection.as_str()
                };
                format!(
                    "**SlopBot {}**: up {}, {conn_prefix} {conn_state}\nModel: {std}{pro}{web}\n{}: {groups_list}\nToday: {}, {}, {}, {}\nCache today: {cache} of prompt tokens read from cache ({read} read, {written} written, {input} uncached)\nThis month: {}{monthly}\nRequests: {} running, {} waiting. Replay cache: {}.",
                    env!("CARGO_PKG_VERSION"),
                    format_duration(status.uptime_secs),
                    if c.matrix { "Rooms" } else { "Communities" },
                    plural(calls, "API call", "API calls"),
                    fmt(cost),
                    plural(search, "search", "searches"),
                    plural(fetch, "fetch", "fetches"),
                    fmt(db.totals(user, &d)?.1),
                    status.active,
                    status.queued,
                    plural(status.replay_entries as i64, "turn", "turns"),
                )
            }
            "personality" if owner => {
                let custom = db.setting(&key)?;
                let (kind, body) = match custom.as_deref() {
                    Some(v) => ("custom", v),
                    None => ("default", s.personality.as_str()),
                };
                let quoted = body
                    .lines()
                    .map(|line| format!("> {line}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("**Personality and style** ({kind}):\n{quoted}")
            }
            "presence" if owner => format!(
                "Current status: {}",
                db.setting(&key)?
                    .unwrap_or_else(|| c.presence.custom_status.clone())
            ),
            "access" | "pro" => {
                let mut lines = Vec::new();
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
                    lines.push("**Access** (the owner and admins always have it)".into());
                    lines.push(format!("Admins: {}", list("user", p.admins.iter())));
                    let everyone: Vec<String> = groups
                        .iter()
                        .filter(|(_, v)| **v)
                        .map(|(k, _)| named_group(&status.group_names, k))
                        .collect();
                    if !everyone.is_empty() {
                        lines.push(format!("Everyone in: {} (not in DMs)", everyone.join(", ")));
                    }
                    lines.push(format!("Users: {}", members("user", &p.users, true)));
                    if !c.matrix {
                        lines.push(format!("Roles: {}", members("role", &other, true)));
                    }
                    if c.pro.enabled {
                        lines.push(format!(
                            "Pro users: {}",
                            members("user", &p.pro_users, true)
                        ));
                        let pro_roles = members("role", &p.pro_roles, true);
                        if !c.matrix && pro_roles != "none" {
                            lines.push(format!("Pro roles: {pro_roles}"));
                        }
                    } else {
                        lines.push("Pro tier: off".into());
                    }
                    lines.push(format!("Blocked users: {}", list("user", p.blocked.iter())));
                    let rev_users = members("user", &p.users, false);
                    if rev_users != "none" {
                        lines.push(format!("Revoked users: {rev_users}"));
                    }
                    let rev_roles = members("role", &other, false);
                    if !c.matrix && rev_roles != "none" {
                        lines.push(format!("Revoked roles: {rev_roles}"));
                    }
                    let rev_groups: Vec<String> = groups
                        .iter()
                        .filter(|(_, v)| !**v)
                        .map(|(k, _)| named_group(&status.group_names, k))
                        .collect();
                    if !rev_groups.is_empty() {
                        lines.push(format!(
                            "Revoked {}: {}",
                            if c.matrix { "rooms" } else { "communities" },
                            rev_groups.join(", ")
                        ));
                    }
                } else {
                    if !c.pro.enabled {
                        return reply(
                            "The pro tier is off. Turn it on with `enabled = true` under `[pro]` in the config.",
                        );
                    }
                    let tier = s.tier(true, None);
                    let cap_note = if c.limits.enabled {
                        format!(", {} per person per day", fmt(usd(c.pro.user_daily_usd)))
                    } else {
                        String::new()
                    };
                    lines.push(format!(
                        "**Pro tier**: `{}` ({}, effort {}{cap_note})",
                        tier.model,
                        label(&tier.provider),
                        tier.effort
                    ));
                    lines.push(format!("Users: {}", members("user", &p.pro_users, true)));
                    if !c.matrix {
                        lines.push(format!("Roles: {}", members("role", &p.pro_roles, true)));
                    }
                    let rem_users = members("user", &p.pro_users, false);
                    if rem_users != "none" {
                        lines.push(format!("Removed users: {rem_users}"));
                    }
                    let rem_roles = members("role", &p.pro_roles, false);
                    if !c.matrix && rem_roles != "none" {
                        lines.push(format!("Removed roles: {rem_roles}"));
                    }
                }
                lines.join("\n")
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
