// SPDX-License-Identifier: AGPL-3.0-or-later

mod app;
mod gateway;
mod history;
mod media;
mod reply;
mod rest;

use anyhow::{Context, Result, ensure};
use app::App;
use clanker_core::Startup;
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
        &std::fs::read_to_string(&path)
            .context(Startup("cannot read configuration file".into()))?,
        path.parent().unwrap_or(Path::new(".")),
    )
    .map_err(clanker_core::configuration)?;
    let token = secret("FLUXER_BOT_TOKEN").map_err(clanker_core::configuration)?;
    let token = token
        .split_once(char::is_whitespace)
        .filter(|(k, _)| k.eq_ignore_ascii_case("bot"))
        .map_or(token.as_str(), |(_, v)| v.trim());
    ensure!(
        token.split_once('.').is_some_and(|(bot, key)| id(bot)
            && !key.is_empty()
            && !key.contains(char::is_whitespace)),
        clanker_core::Permanent("invalid bot token".into())
    );
    let rest = rest::Rest::new(&s.config.api_url, token.into())?;
    let providers = Providers::load(&s.config).map_err(clanker_core::configuration)?;
    let dir = Path::new(&s.config.data_dir);
    clanker_core::private_dir(dir).context(Startup("cannot create data directory".into()))?;
    let store = Store::open(dir.join("clanker.db"))
        .context(Startup("cannot open ledger in data directory".into()))?;
    store.check_owner(&s.config)?;
    let presence = gateway::presence(
        &s.config.presence.status,
        &store
            .setting("presence")?
            .unwrap_or_else(|| s.config.presence.custom_status.clone()),
    );
    clanker_core::logging(&s.config.log.level);
    Ok(App::new(Engine::new(s, store, providers), rest, presence))
}
fn main() -> ExitCode {
    clanker_core::private_umask();
    runtime()
}
#[tokio::main]
async fn runtime() -> ExitCode {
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
        Err(e) => return clanker_core::startup_error(&e),
    };
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return ExitCode::from(70);
    };
    let mut tasks = JoinSet::new();
    let code = tokio::select! {code=gateway::run(app.clone(),rx,&mut tasks)=>code,_=term.recv()=>0,_=tokio::signal::ctrl_c()=>0};
    app.engine.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    ExitCode::from(code)
}
#[cfg(test)]
mod tests;
