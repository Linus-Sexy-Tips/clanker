// SPDX-License-Identifier: AGPL-3.0-or-later

mod app;
mod gateway;
mod history;
mod media;
mod reply;
mod rest;

use anyhow::{Result, ensure};
use app::App;
use clanker_core::{
    V,
    config::{Settings, id, secret},
    engine::Engine,
    provider::Providers,
    store::Store,
};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
    task::JoinSet,
};
fn start() -> Result<(Arc<App>, watch::Receiver<V>)> {
    let path = PathBuf::from(
        std::env::var("CLANKER_CONFIG").unwrap_or_else(|_| "/config/clanker.toml".into()),
    );
    let s = Settings::parse(
        &std::fs::read_to_string(&path)?,
        path.parent().unwrap_or(Path::new(".")),
    )?;
    let token = secret("FLUXER_BOT_TOKEN")?;
    let token = token
        .split_once(char::is_whitespace)
        .filter(|(k, _)| k.eq_ignore_ascii_case("bot"))
        .map_or(token.as_str(), |(_, v)| v.trim());
    ensure!(
        token.split_once('.').is_some_and(|(bot, key)| id(bot)
            && !key.is_empty()
            && !key.contains(char::is_whitespace)),
        "invalid bot token"
    );
    let rest = rest::Rest::new(&s.config.api_url, token.into())?;
    let providers = Providers::load(&s.config)?;
    let dir = Path::new(&s.config.data_dir);
    std::fs::create_dir_all(dir)?;
    let store = Store::open(dir.join("clanker.db"))?;
    let presence = gateway::presence(
        &s.config.presence.status,
        &store
            .setting("presence")?
            .unwrap_or_else(|| s.config.presence.custom_status.clone()),
    );
    clanker_core::logging(&s.config.log.level);
    Ok(App::new(Engine::new(s, store, providers), rest, presence))
}
#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--healthcheck") {
        return match clanker_core::healthcheck() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                eprintln!("unhealthy");
                ExitCode::FAILURE
            }
        };
    }
    let (app, rx) = match start() {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "{}",
                serde_json::json!({"level":"ERROR","message":"startup failed","reason":e.to_string()})
            );
            return ExitCode::from(78);
        }
    };
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return ExitCode::from(70);
    };
    let mut tasks = JoinSet::new();
    let code = tokio::select! {code=gateway::run(app,rx,&mut tasks)=>code,_=term.recv()=>0,_=tokio::signal::ctrl_c()=>0};
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    ExitCode::from(code)
}
#[cfg(test)]
mod tests;
