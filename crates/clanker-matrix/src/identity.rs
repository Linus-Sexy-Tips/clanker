// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{config::Matrix, state::State};
use anyhow::{Context, Result, ensure};
use clanker_core::{V, config::secret};
use matrix_sdk::{
    Client, SessionMeta, SessionTokens, SqliteCryptoStore,
    authentication::matrix::MatrixSession,
    config::{RequestConfig, SyncSettings},
    encryption::verification::VerificationRequestState,
    ruma::UserId,
};
use matrix_sdk_crypto::{
    CollectStrategy, DecryptionSettings, TrustRequirement, store::CryptoStore,
};
use std::{path::Path, time::Duration};

pub fn matches_identity(m: &Matrix, who: &V) -> bool {
    who["user_id"] == m.user_id && who["device_id"] == m.device_id && who["is_guest"] != true
}
pub async fn open(m: &Matrix, dir: &Path, init: bool) -> Result<(Client, State)> {
    let token = secret("MATRIX_ACCESS_TOKEN")?;
    let pass = secret("MATRIX_STORE_PASSPHRASE")?;
    let crypto = dir.join("crypto");
    let path = dir.join("state.db");
    if init {
        ensure!(
            !crypto.exists() && !path.exists(),
            "refusing to overwrite Matrix state"
        );
    } else {
        ensure!(
            crypto.join("matrix-sdk-crypto.sqlite3").is_file() && path.is_file(),
            "missing Matrix store or binding"
        );
    }
    let http = clanker_core::http()?;
    let who: V = http
        .get(format!(
            "{}/_matrix/client/v3/account/whoami",
            m.homeserver_url.trim_end_matches('/')
        ))
        .bearer_auth(&token)
        .timeout(Duration::from_secs(30))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(
        matches_identity(m, &who),
        "whoami account or device mismatch"
    );
    if init {
        std::fs::create_dir_all(dir)?;
    }
    let db = State::open(&path, init)?;
    if !init {
        // The SDK creates a fresh Olm account on restore if none exists. Check first.
        let store = SqliteCryptoStore::open(&crypto, Some(&pass)).await?;
        let identity = store
            .load_identity()
            .await?
            .context("missing signing identity")?;
        ensure!(
            identity.status().await.is_complete(),
            "incomplete signing identity"
        );
        let account = store.load_account().await?.context("missing device keys")?;
        ensure!(
            account.user_id().as_str() == m.user_id && account.device_id().as_str() == m.device_id,
            "crypto account mismatch"
        );
        db.check(m, &account.identity_keys().ed25519.to_base64())?;
    }
    let mut builder = Client::builder()
        .homeserver_url(&m.homeserver_url)
        .http_client(http)
        .request_config(RequestConfig::new().retry_limit(4))
        .sqlite_store(&crypto, Some(&pass));
    if m.e2ee.strict_verification {
        builder = builder
            .with_decryption_settings(DecryptionSettings {
                sender_device_trust_requirement: TrustRequirement::CrossSigned,
            })
            .with_room_key_recipient_strategy(CollectStrategy::IdentityBasedStrategy);
    }
    let client = builder.build().await?;
    client
        .restore_session(MatrixSession {
            meta: SessionMeta {
                user_id: UserId::parse(&m.user_id)?,
                device_id: m.device_id.as_str().into(),
            },
            tokens: SessionTokens {
                access_token: token,
                refresh_token: None,
            },
        })
        .await?;
    let enc = client.encryption();
    enc.wait_for_e2ee_initialization_tasks().await;
    let key = enc.ed25519_key().await.context("missing device key")?;
    if init {
        enc.bootstrap_cross_signing_if_needed(None)
            .await
            .context("cross-signing failed, check account and interactive auth requirements")?;
    }
    ensure!(
        enc.cross_signing_status()
            .await
            .is_some_and(|s| s.is_complete()),
        "missing cross-signing keys"
    );
    if init {
        ensure!(
            !enc.secret_storage().is_enabled().await?,
            "refusing to replace existing secret storage"
        );
        if m.e2ee.key_backup {
            enc.recovery().enable_backup().await?;
        }
        let store = enc.secret_storage().create_secret_store().await?;
        db.bind(m, &key)?;
        println!("{}", store.secret_storage_key());
    } else {
        db.check(m, &key)?;
        ensure!(
            m.e2ee.key_backup == enc.backups().are_enabled().await,
            "backup mode differs from initialized store"
        );
    }
    Ok((client, db))
}

pub async fn verify(client: &Client, target: &str) -> Result<()> {
    let user = UserId::parse(target)?;
    let sync = async {
        let mut settings = SyncSettings::default().timeout(Duration::from_secs(10));
        loop {
            let r = client.sync_once(settings.clone()).await?;
            settings = settings.token(r.next_batch);
        }
    };
    let interactive = async {
        let identity = client
            .encryption()
            .request_user_identity(&user)
            .await?
            .context("no published identity")?;
        let request = identity.request_verification().await?;
        eprintln!("Accept the verification request as {target}.");
        let sas = loop {
            match request.state() {
                VerificationRequestState::Ready { .. } => {
                    if let Some(sas) = request.start_sas().await? {
                        break sas;
                    }
                }
                VerificationRequestState::Transitioned { verification } => {
                    break verification.sas().context("SAS required")?;
                }
                VerificationRequestState::Cancelled(_) => anyhow::bail!("verification cancelled"),
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        if !sas.we_started() {
            sas.accept().await?;
        }
        while !sas.can_be_presented() {
            ensure!(!sas.is_cancelled(), "verification cancelled");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        eprintln!(
            "Compare with {target} on device {}.",
            sas.other_device().device_id()
        );
        if let Some(emoji) = sas.emoji() {
            for e in emoji {
                eprintln!("{} {}", e.symbol, e.description);
            }
        }
        if let Some((a, b, c)) = sas.decimals() {
            eprintln!("{a} {b} {c}");
        }
        eprintln!("Type yes only if the codes match.");
        let ok = tokio::task::spawn_blocking(|| {
            let mut s = String::new();
            std::io::stdin().read_line(&mut s).is_ok() && s.trim() == "yes"
        })
        .await?;
        if !ok {
            sas.mismatch().await?;
            anyhow::bail!("verification rejected")
        }
        sas.confirm().await?;
        while !sas.is_done() {
            ensure!(!sas.is_cancelled(), "verification cancelled");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        ensure!(
            client
                .encryption()
                .get_user_identity(&user)
                .await?
                .is_some_and(|i| i.is_verified()),
            "identity not verified"
        );
        eprintln!("Verified {target}.");
        Ok(())
    };
    tokio::select! {res=sync=>res,res=interactive=>res}
}
