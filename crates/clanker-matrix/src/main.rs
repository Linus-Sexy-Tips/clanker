// SPDX-License-Identifier: AGPL-3.0-or-later
mod app;
mod config;
mod event;
mod history;
mod identity;
mod media;
mod render;
mod reply;
mod state;
#[cfg(test)]
mod tests;
use anyhow::{Context, Result, ensure};
use clanker_core::Startup;
use clanker_core::{engine::Engine, provider::Providers, store::Store};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    task::JoinSet,
};

async fn run(args: &[String]) -> Result<()> {
    let mode = args.first().map_or("", String::as_str);
    ensure!(
        matches!(mode, "" | "init" | "verify") && args.len() <= 1 + usize::from(mode == "verify"),
        clanker_core::Permanent("usage: clanker-matrix [init|verify [mxid]|--healthcheck]".into())
    );
    let path = PathBuf::from(
        std::env::var("CLANKER_CONFIG").unwrap_or_else(|_| "/config/clanker-matrix.toml".into()),
    );
    let (s, m) = config::parse(
        &std::fs::read_to_string(&path)
            .context(Startup("cannot read configuration file".into()))?,
        path.parent().unwrap_or(Path::new(".")),
    )
    .map_err(clanker_core::configuration)?;
    let data = Path::new(&s.config.data_dir);
    if data.is_dir() {
        clanker_core::private_dir(data)?;
    }
    let ledger = data.join("clanker.db");
    let open_ledger = || -> Result<Store> {
        let store =
            Store::open(&ledger).context(Startup("cannot open ledger in data directory".into()))?;
        store.check_owner(&s.config)?;
        Ok(store)
    };
    let existing = ledger.is_file().then(open_ledger).transpose()?;
    let (client, db) = identity::open(&m, &data.join("matrix"), mode == "init").await?;
    if mode == "init" {
        return Ok(());
    }
    let store = match existing {
        Some(store) => store,
        None => open_ledger()?,
    };
    if mode == "verify" {
        let target = args.get(1).unwrap_or(&m.owner);
        let p = store.policy(&s.config)?;
        ensure!(
            !p.blocked.contains(target) && (target == &m.owner || p.admins.contains(target)),
            clanker_core::Permanent("verification requires an operator".into())
        );
        return identity::verify(&client, target)
            .await
            .map_err(|e| identity::context(e, "Matrix verification failed"));
    }
    clanker_core::logging(&s.config.log.level);
    let providers = Providers::load(&s.config).map_err(clanker_core::configuration)?;
    let status = store
        .setting("presence")?
        .unwrap_or_else(|| s.config.presence.custom_status.clone());
    let app = Arc::new(app::App {
        engine: Engine::new(s, store, providers),
        client,
        config: m,
        db: Mutex::new(db),
        sends: Default::default(),
    });
    let mut tasks = JoinSet::new();
    let mut term = signal(SignalKind::terminate())?;
    app.presence(status).await;
    tokio::select! {r=app.clone().run(&mut tasks)=>r?,_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
    app.engine.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(15), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}
fn main() -> ExitCode {
    clanker_core::private_umask();
    runtime()
}
#[tokio::main]
async fn runtime() -> ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args == ["--healthcheck"] {
        return if clanker_core::healthcheck().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => clanker_core::startup_error(&e),
    }
}
