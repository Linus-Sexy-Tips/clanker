// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{config::Matrix, state::State};
use anyhow::{Context, Result, ensure};
use clanker_core::{Permanent, V, config::secret};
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
pub async fn whoami(http: &reqwest::Client, m: &Matrix, token: &str) -> Result<()> {
    for delay in [0, 1, 2, 4] {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        let r = http
            .get(format!(
                "{}/_matrix/client/v3/account/whoami",
                m.homeserver_url.trim_end_matches('/')
            ))
            .bearer_auth(token)
            .timeout(Duration::from_secs(30))
            .send()
            .await;
        let status = r.as_ref().map_or(0, |r| r.status().as_u16());
        ensure!(
            !matches!(status, 401 | 403),
            Permanent("Matrix token rejected".into())
        );
        if let Ok(r) = r
            && r.status().is_success()
            && let Ok(who) = r.json::<V>().await
        {
            ensure!(
                matches_identity(m, &who),
                Permanent("whoami account or device mismatch".into())
            );
            return Ok(());
        }
        eprintln!(
            "{}",
            clanker_core::json!({"level":"WARN","kind":"matrix_whoami","status":status})
        );
    }
    anyhow::bail!("Matrix unavailable")
}
pub async fn open(m: &Matrix, dir: &Path, init: bool) -> Result<(Client, State)> {
    let token = secret("MATRIX_ACCESS_TOKEN").map_err(clanker_core::configuration)?;
    let pass = secret("MATRIX_STORE_PASSPHRASE").map_err(clanker_core::configuration)?;
    let crypto = dir.join("crypto");
    let path = dir.join("state.db");
    let has_crypto = crypto.join("matrix-sdk-crypto.sqlite3").is_file();
    if !init {
        ensure!(
            has_crypto && path.is_file(),
            Permanent("missing Matrix store or binding".into())
        );
    } else {
        ensure!(
            path.is_file() || !crypto.exists(),
            Permanent("unbound Matrix crypto store".into())
        );
        std::fs::create_dir_all(dir)?;
    }
    let http = clanker_core::http()?;
    whoami(&http, m, &token).await?;
    let db = State::open(&path, init)?;
    let pending = init && db.initializing(m)?;
    let pinned = if pending { db.pending_key()? } else { None };
    ensure!(
        has_crypto || pending && pinned.is_none(),
        Permanent("missing Matrix crypto store".into())
    );
    let store = SqliteCryptoStore::open(&crypto, Some(&pass)).await?;
    let account = store.load_account().await?;
    if let Some(account) = account {
        ensure!(
            account.user_id().as_str() == m.user_id && account.device_id().as_str() == m.device_id,
            Permanent("crypto account mismatch".into())
        );
        let key = account.identity_keys().ed25519.to_base64();
        if pending {
            db.pin(&key)?;
        } else {
            db.check(m, &key)?;
        }
    } else {
        ensure!(
            pending && pinned.is_none(),
            Permanent("missing device keys".into())
        );
    }
    if !pending {
        let identity = store
            .load_identity()
            .await?
            .context(Permanent("missing signing identity".into()))?;
        ensure!(
            identity.status().await.is_complete(),
            Permanent("incomplete signing identity".into())
        );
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
    if pending {
        db.pin(&key)?;
        enc.bootstrap_cross_signing_if_needed(None)
            .await
            .context("cross-signing failed, check account and interactive auth requirements")?;
    }
    ensure!(
        enc.cross_signing_status()
            .await
            .is_some_and(|s| s.is_complete()),
        Permanent("missing cross-signing keys".into())
    );
    const RECOVERY: &str = "clanker.pending_recovery";
    if pending {
        let storage = enc.secret_storage();
        let enabled = storage.is_enabled().await?;
        let previous = store.get_custom_value(RECOVERY).await?;
        ensure!(
            !enabled || previous.is_some(),
            Permanent("refusing to replace existing secret storage".into())
        );
        if m.e2ee.key_backup && !enc.backups().are_enabled().await {
            enc.recovery().enable_backup().await?;
        }
        ensure!(
            m.e2ee.key_backup == enc.backups().are_enabled().await,
            Permanent("backup mode mismatch".into())
        );
        // Persist the key in the SDK's encrypted store before publishing it.
        // A lost response after the remote commit must not cause a rotation.
        let recovery = if enabled {
            storage
                .open_secret_store(&String::from_utf8(previous.unwrap())?)
                .await?
        } else {
            let new = matrix_sdk_crypto::secret_storage::SecretStorageKey::new();
            store
                .set_custom_value(RECOVERY, new.to_base58().into_bytes())
                .await?;
            storage.create_secret_store().with_key(&new).await?
        };
        db.bind(m, &key)?;
        println!("{}", recovery.secret_storage_key());
        store.remove_custom_value(RECOVERY).await?;
    } else {
        db.check(m, &key)?;
        ensure!(
            m.e2ee.key_backup == enc.backups().are_enabled().await,
            Permanent("backup mode differs from initialized store".into())
        );
        if init && let Some(value) = store.get_custom_value(RECOVERY).await? {
            let recovered = enc
                .secret_storage()
                .open_secret_store(&String::from_utf8(value)?)
                .await?;
            println!("{}", recovered.secret_storage_key());
            store.remove_custom_value(RECOVERY).await?;
        }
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
