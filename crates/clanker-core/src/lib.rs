// SPDX-License-Identifier: AGPL-3.0-or-later

pub mod commands;
pub mod config;
pub mod engine;
pub mod exa;
pub mod image;
pub mod provider;
pub mod render;
pub mod replay;
pub mod spend;
pub mod store;

use anyhow::{Result, ensure};
pub use serde_json::{Value as V, json};
use std::{env, fs, time::SystemTime};

pub fn string(v: &V) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn array(v: &V) -> &[V] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}
pub fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("clanker/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()?)
}
pub fn logging(level: &str) {
    use tracing_subscriber::{filter::Targets, prelude::*};
    let level = level
        .parse::<tracing::Level>()
        .unwrap_or(tracing::Level::INFO);
    // Transport debug output can contain URLs and headers, including credentials.
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().json().with_target(false))
        .with(Targets::new().with_target("clanker", level))
        .init();
}
pub fn healthcheck() -> Result<()> {
    let path = env::var("CLANKER_HEARTBEAT_FILE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/data/heartbeat".into());
    let max = env::var("CLANKER_HEARTBEAT_MAX_AGE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map_or(Ok(120.), |s| s.trim().parse::<f64>())?;
    let f = fs::metadata(path)?;
    let age = SystemTime::now()
        .duration_since(f.modified()?)
        .unwrap_or_else(|e| e.duration())
        .as_secs_f64();
    ensure!(
        f.is_file() && max.is_finite() && age < max,
        "stale or invalid heartbeat"
    );
    println!("healthy: heartbeat {age:.0} s old");
    Ok(())
}

mod wire;

pub fn batch_deadline(
    first: tokio::time::Instant,
    last: tokio::time::Instant,
) -> tokio::time::Instant {
    (first + std::time::Duration::from_secs(15)).min(last + std::time::Duration::from_secs(3))
}
#[derive(Debug)]
pub struct Permanent(pub String);
impl std::fmt::Display for Permanent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Permanent {}
pub fn configuration(error: anyhow::Error) -> anyhow::Error {
    if error.is::<std::io::Error>() {
        error
    } else {
        Permanent(error.to_string()).into()
    }
}
pub fn startup_error(error: &anyhow::Error) -> std::process::ExitCode {
    let permanent = error.downcast_ref::<Permanent>();
    let reason = permanent.map_or("runtime or I/O error", |e| e.0.as_str());
    eprintln!(
        "{}",
        json!({"level":"ERROR","message":"startup failed","reason":reason})
    );
    std::process::ExitCode::from(if permanent.is_some() { 78 } else { 70 })
}
