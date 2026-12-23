// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    V,
    config::{Config, Long, Prices},
    store::Store,
};
use anyhow::Result;
use jiff::{Timestamp, tz::TimeZone};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use std::collections::BTreeMap;
pub fn day(zone: &TimeZone) -> String {
    Timestamp::now()
        .to_zoned_datetime(zone.clone())
        .date()
        .to_string()
}
pub fn prices(map: &BTreeMap<String, Prices>, model: &str) -> Option<Prices> {
    if let Some(p) = map.get(model) {
        return Some(p.clone());
    }
    let (input, output, cache_write_5m, cache_write_1h, cache_read, long_context) = match model {
        "claude-haiku-5-5" => (
            0.1,
            0.5,
            0.125,
            0.2,
            0.01,
            Some(Long {
                threshold: 100000,
                input: 0.5,
                output: 2.5,
                cache_write_5m: 0.625,
                cache_write_1h: 1.,
                cache_read: 0.05,
            }),
        ),
        "claude-sonnet-5-5" => (2., 10., 2.5, 4., 0.1, None),
        "claude-opus-5-5" => (4., 20., 5., 8., 0.2, None),
        _ => return None,
    };
    Some(Prices {
        input,
        output,
        cache_write_5m,
        cache_write_1h,
        cache_read,
        long_context,
    })
}
pub fn usd(n: f64) -> i64 {
    (n * 1e6).round() as i64
}
pub fn fmt(n: i64) -> String {
    match n {
        1..1000 => "<US$0.001".into(),
        1000..10000 => format!("US${:.3}", n as f64 / 1e6),
        _ => format!("US${:.2}", n as f64 / 1e6),
    }
}
pub fn daily(c: &Config, user: &str, roles: &[String], pro: bool) -> i64 {
    let mut cap = c.limits.user_daily_usd;
    if pro {
        cap = cap.max(c.pro.user_daily_usd)
    }
    for o in &c.limits.overrides {
        if o.user.as_deref() == Some(user) || o.role.as_ref().is_some_and(|r| roles.contains(r)) {
            cap = cap.max(o.user_daily_usd)
        }
    }
    usd(cap)
}
pub fn blocked(
    db: &Store,
    c: &Config,
    user: &str,
    day: &str,
    daily: i64,
) -> Result<Option<&'static str>> {
    if !c.limits.enabled {
        return Ok(None);
    }
    let (d, m) = db.totals(user, day)?;
    Ok(if m >= usd(c.limits.monthly_usd) {
        Some("monthly")
    } else if d >= daily {
        Some("daily")
    } else {
        None
    })
}
pub fn percent(db: &Store, c: &Config, day: &str, total: i64) -> Result<Option<u8>> {
    let cap = usd(c.limits.monthly_usd);
    if !c.limits.enabled || cap == 0 || i128::from(total) * 5 < i128::from(cap) * 4 {
        return Ok(None);
    }
    let first = db.mark("alert", "monthly-80", &day[..7])?;
    Ok(if total >= cap {
        db.mark("alert", "monthly-100", &day[..7])?.then_some(100)
    } else {
        first.then_some(80)
    })
}
#[derive(Default, Clone, Debug)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub short: i64,
    pub long: i64,
    pub read: i64,
    pub search: i64,
    pub fetch: i64,
    pub cost: i64,
}
fn decimal(v: &V) -> Option<Decimal> {
    let n = v.as_number()?.to_string().parse::<Decimal>().ok()?;
    (n >= Decimal::ZERO).then_some(n)
}
pub fn micros(v: &V, extra: &V) -> Option<i64> {
    let n = decimal(v)?.checked_add(if extra.is_null() {
        Decimal::ZERO
    } else {
        decimal(extra)?
    })?;
    n.checked_mul(Decimal::from(1000000))?.ceil().to_i64()
}
fn n(v: &V) -> i64 {
    v.as_i64().unwrap_or(0).clamp(0, 1_000_000_000)
}
impl Usage {
    pub fn parse(provider: &str, u: &V, prices: Option<Prices>) -> (Self, Option<i64>) {
        let mut a = Self::default();
        if matches!(provider, "neuralwatt" | "lyber") {
            let p = n(&u["prompt_tokens"]);
            a.read = n(&u["prompt_tokens_details"]["cached_tokens"]).min(p);
            a.short = n(&u["prompt_tokens_details"]["created_cache_tokens"]).min(p - a.read);
            a.input = p - a.read - a.short;
            a.output = n(&u["completion_tokens"]);
            let cost = micros(&u["request_cost_usd"], &V::Null).or_else(|| {
                if u["prompt_tokens"].is_u64() && u["completion_tokens"].is_u64() {
                    a.price(prices?)
                } else {
                    None
                }
            });
            return (a, cost);
        }
        let t = &u["opencode"]["tokens"];
        if t["input"].is_number() && t["output"].is_number() {
            a.input = n(&t["input"]);
            a.output = n(&t["output"]);
            a.read = n(&t["cache_read"]);
            a.short = n(&t["cache_write_5m"]);
            a.long = n(&t["cache_write_1h"])
        } else {
            a.input = n(&u["input_tokens"]);
            a.output = n(&u["output_tokens"]);
            a.read = n(&u["cache_read_input_tokens"]);
            let w = n(&u["cache_creation_input_tokens"]);
            let split = &u["cache_creation"];
            a.long = if split.is_object() {
                n(&split["ephemeral_1h_input_tokens"])
            } else {
                w
            };
            a.short = (w - a.long).max(n(&split["ephemeral_5m_input_tokens"]));
        }
        a.search = n(&u["server_tool_use"]["web_search_requests"]);
        a.fetch = n(&u["server_tool_use"]["web_fetch_requests"]);
        let cost = match provider {
            "opencode-go" if u["cost"].is_null() => micros(&u["opencode"]["allowance"], &V::Null),
            "opencode-go" | "opencode-zen" => micros(&u["cost"], &u["opencode"]["allowance"]),
            _ => None,
        }
        .or_else(|| {
            if (u["input_tokens"].is_u64() && u["output_tokens"].is_u64())
                || (t["input"].is_u64() && t["output"].is_u64())
            {
                a.price(prices?)
            } else {
                None
            }
        });
        if cost.is_none() {
            a.cost = if provider == "anthropic" {
                a.search * 10000
            } else {
                micros(&u["cost"], &V::Null)
                    .or_else(|| micros(&u["opencode"]["allowance"], &V::Null))
                    .unwrap_or_default()
            };
        }
        (a, cost)
    }
    fn price(&self, p: Prices) -> Option<i64> {
        let rates = match p.long_context {
            Some(l) if self.input + self.read + self.short + self.long > l.threshold as i64 => [
                l.input,
                l.output,
                l.cache_write_5m,
                l.cache_write_1h,
                l.cache_read,
            ],
            _ => [
                p.input,
                p.output,
                p.cache_write_5m,
                p.cache_write_1h,
                p.cache_read,
            ],
        };
        let mut total = Decimal::from(self.search * 10000);
        for (rate, count) in
            rates
                .into_iter()
                .zip([self.input, self.output, self.short, self.long, self.read])
        {
            total = total
                .checked_add(Decimal::from(count).checked_mul(rate.to_string().parse().ok()?)?)?;
        }
        total.ceil().to_i64()
    }
}
