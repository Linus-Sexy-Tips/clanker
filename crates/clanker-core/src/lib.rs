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
/// The question was deleted before its turn started.
#[derive(Debug)]
pub struct QuestionGone;
impl std::fmt::Display for QuestionGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("question deleted")
    }
}
/// Only explicitly labelled context may be logged. SDK, HTTP and I/O errors
/// can contain server responses, credentials or paths.
#[derive(Debug)]
pub struct Startup(pub String);
impl std::fmt::Display for Startup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
fn startup_report(error: &anyhow::Error) -> V {
    let reason = error
        .downcast_ref::<Permanent>()
        .map(|e| e.0.as_str())
        .or_else(|| error.downcast_ref::<Startup>().map(|e| e.0.as_str()))
        .unwrap_or("unexpected runtime failure");
    let mut report = json!({"level":"ERROR","message":"startup failed","reason":reason});
    if let Some(io) = error
        .chain()
        .find_map(|e| e.downcast_ref::<std::io::Error>())
    {
        report["io_kind"] = json!(format!("{:?}", io.kind()));
    }
    report
}
pub fn startup_error(error: &anyhow::Error) -> std::process::ExitCode {
    eprintln!("{}", startup_report(error));
    std::process::ExitCode::from(if error.is::<Permanent>() { 78 } else { 70 })
}

#[test]
fn startup_reports_only_safe_context_and_io_kind() {
    let err = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "secret value",
    ))
    .context(Startup("cannot read TOKEN_FILE".into()));
    let report = startup_report(&configuration(err));
    assert_eq!(report["reason"], "cannot read TOKEN_FILE");
    assert_eq!(report["io_kind"], "PermissionDenied");
    assert!(!report.to_string().contains("secret value"));
    let sdk = anyhow::anyhow!("secret value").context(Startup("Matrix verification failed".into()));
    assert_eq!(startup_report(&sdk)["reason"], "Matrix verification failed");
    assert!(!startup_report(&sdk).to_string().contains("secret value"));
}

pub async fn bounded_body(mut r: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        r.content_length().is_none_or(|n| n <= limit as u64),
        "response too large"
    );
    let mut data = Vec::new();
    while let Some(chunk) = r.chunk().await? {
        ensure!(
            data.len()
                .checked_add(chunk.len())
                .is_some_and(|n| n <= limit),
            "response too large"
        );
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

pub fn escape_message(s: &str) -> String {
    static TAG: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)</(\s*message\b)").unwrap());
    TAG.replace_all(s, r"<\/$1").into_owned()
}

pub fn private_umask() {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
}
pub fn private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}
pub fn private_file(path: &std::path::Path, create: bool) -> std::io::Result<fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let f = fs::File::options()
        .mode(0o600)
        .read(true)
        .write(true)
        .create(create)
        .open(path)?;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(f)
}
