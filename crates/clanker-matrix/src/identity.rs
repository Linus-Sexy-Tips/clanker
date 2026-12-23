// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{config::Matrix, state::State};
use anyhow::{Context, Result, ensure};
use clanker_core::{Permanent, Startup, V, config::secret};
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
use std::{io::Write, path::Path, time::Duration};
use zeroize::Zeroizing;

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
            && let Ok(bytes) = clanker_core::bounded_body(r, 16 * 1024).await
            && let Ok(who) = serde_json::from_slice::<V>(&bytes)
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
pub fn context(error: anyhow::Error, description: &str) -> anyhow::Error {
    if error.is::<Startup>() {
        error
    } else {
        error.context(Startup(description.into()))
    }
}

pub async fn open_store(path: &Path, pass: &str) -> Result<SqliteCryptoStore> {
    SqliteCryptoStore::open(path, Some(pass))
        .await
        .map_err(|e| match e {
            matrix_sdk_sqlite::OpenStoreError::InitCipher(_) => {
                Permanent("cannot unlock Matrix crypto store, check MATRIX_STORE_PASSPHRASE".into())
                    .into()
            }
            _ => anyhow::Error::new(e).context(Startup("cannot open Matrix crypto store".into())),
        })
}

// The SDK can return a cached identity even after querying the homeserver.
// Check the actual response before committing the binding.
async fn confirm_identity(client: &Client, store: &SqliteCryptoStore, key: &str) -> Result<()> {
    use matrix_sdk::ruma::api::client::keys::get_keys;
    use matrix_sdk_crypto::types::{
        DeviceKeys, MasterPubkey, SelfSigningPubkey, UserSigningPubkey,
    };
    let user = client.user_id().context("missing user")?;
    let device = client.device_id().context("missing device")?;
    let local = store.load_identity().await?.context("missing identity")?;
    let mut query = get_keys::v3::Request::new();
    query
        .device_keys
        .insert(user.to_owned(), vec![device.to_owned()]);
    let response = client.send(query).await?;
    let master: MasterPubkey = response
        .master_keys
        .get(user)
        .context("missing master key")?
        .deserialize_as_unchecked()?;
    let signing: SelfSigningPubkey = response
        .self_signing_keys
        .get(user)
        .context("missing self-signing key")?
        .deserialize_as_unchecked()?;
    let users: UserSigningPubkey = response
        .user_signing_keys
        .get(user)
        .context("missing user-signing key")?
        .deserialize_as_unchecked()?;
    let published: DeviceKeys = response
        .device_keys
        .get(user)
        .and_then(|d| d.get(device))
        .context("missing device")?
        .deserialize_as_unchecked()?;
    ensure!(
        local.master_public_key().await.as_ref() == Some(&master)
            && local.self_signing_public_key().await.as_ref() == Some(&signing)
            && local.user_signing_public_key().await.as_ref() == Some(&users)
            && published.user_id == user
            && published.device_id == device
            && published
                .ed25519_key()
                .is_some_and(|k| k.to_base64() == key),
        "published identity mismatch"
    );
    signing.verify_device_keys(&published)?;
    Ok(())
}

fn print_key(mut out: impl Write, key: Zeroizing<String>) -> Result<()> {
    writeln!(out, "{}", key.as_str())?;
    out.flush()?;
    Ok(())
}

async fn check_signing(client: &Client, store: &SqliteCryptoStore) -> Result<()> {
    use matrix_sdk::ruma::api::client::keys::get_keys;
    use matrix_sdk_crypto::types::{MasterPubkey, SelfSigningPubkey, UserSigningPubkey};
    let user = client.user_id().context("missing user")?;
    let mut query = get_keys::v3::Request::new();
    query.device_keys.insert(user.to_owned(), vec![]);
    let keys = client.send(query).await?;
    ensure!(keys.failures.is_empty(), "incomplete identity lookup");
    if keys.master_keys.contains_key(user)
        || keys.self_signing_keys.contains_key(user)
        || keys.user_signing_keys.contains_key(user)
    {
        let local = store
            .load_identity()
            .await?
            .context(Permanent("existing signing identity".into()))?;
        let master: MasterPubkey = keys
            .master_keys
            .get(user)
            .context("missing master key")?
            .deserialize_as_unchecked()?;
        let signing: SelfSigningPubkey = keys
            .self_signing_keys
            .get(user)
            .context("missing self-signing key")?
            .deserialize_as_unchecked()?;
        let users: UserSigningPubkey = keys
            .user_signing_keys
            .get(user)
            .context("missing user-signing key")?
            .deserialize_as_unchecked()?;
        ensure!(
            local.master_public_key().await.as_ref() == Some(&master)
                && local.self_signing_public_key().await.as_ref() == Some(&signing)
                && local.user_signing_public_key().await.as_ref() == Some(&users),
            Permanent("different signing identity".into())
        );
    }
    Ok(())
}

pub async fn open(m: &Matrix, dir: &Path, init: bool) -> Result<(Client, State)> {
    let token = secret("MATRIX_ACCESS_TOKEN").map_err(clanker_core::configuration)?;
    let pass =
        Zeroizing::new(secret("MATRIX_STORE_PASSPHRASE").map_err(clanker_core::configuration)?);
    open_with_credentials(m, dir, init, token, &pass)
        .await
        .map_err(|e| {
            context(
                e,
                if init {
                    "Matrix initialization failed"
                } else {
                    "Matrix startup failed"
                },
            )
        })
}
pub(super) async fn open_with_credentials(
    m: &Matrix,
    dir: &Path,
    init: bool,
    token: String,
    pass: &str,
) -> Result<(Client, State)> {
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
    }
    clanker_core::private_dir(dir)
        .context(Startup("cannot create Matrix data directory".into()))?;
    let db =
        State::open(&path, init).context(Startup("cannot open Matrix state database".into()))?;
    // Validate a new identity before pinning it. For existing or interrupted
    // bindings, check the pinned origin locally before sending the token.
    let first = init && db.unbound()?;
    let http = clanker_core::http()?;
    if first {
        ensure!(
            !crypto.exists(),
            Permanent("unbound Matrix crypto store".into())
        );
        whoami(&http, m, &token)
            .await
            .context(Startup("Matrix whoami failed".into()))?;
    }
    let pending = init && db.initializing(m)?;
    let pinned = if pending { db.pending_key()? } else { None };
    ensure!(
        has_crypto || pending && pinned.is_none(),
        Permanent("missing Matrix crypto store".into())
    );
    clanker_core::private_dir(&crypto)?;
    if has_crypto {
        clanker_core::private_file(&crypto.join("matrix-sdk-crypto.sqlite3"), false)?;
    }
    let store = open_store(&crypto, pass).await?;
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
    if !first {
        whoami(&http, m, &token)
            .await
            .context(Startup("Matrix whoami failed".into()))?;
    }
    let mut builder = Client::builder()
        .with_event_cache(false)
        .homeserver_url(&m.homeserver_url)
        .http_client(http)
        .request_config(RequestConfig::new().retry_limit(4))
        .sqlite_store(&crypto, Some(pass));
    if m.e2ee.strict_verification {
        builder = builder
            .with_decryption_settings(DecryptionSettings {
                sender_device_trust_requirement: TrustRequirement::CrossSigned,
            })
            .with_room_key_recipient_strategy(CollectStrategy::IdentityBasedStrategy);
    }
    let client = builder
        .build()
        .await
        .context(Startup("cannot initialize Matrix client and stores".into()))?;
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
    const RECOVERY: &str = "clanker.pending_recovery";
    let storage = enc.secret_storage();
    let mut resumed = None;
    if pending {
        db.pin(&key)?;
        let default = storage
            .fetch_default_key_id()
            .await
            .context(Startup("cannot check Matrix secret storage".into()))?;
        if let Some(raw) = default {
            let metadata = raw
                .deserialize()
                .context(Permanent("malformed secret storage metadata".into()))?;
            ensure!(
                !metadata.key_id.is_empty(),
                Permanent("empty secret storage key ID".into())
            );
            let previous = Zeroizing::new(store.get_custom_value(RECOVERY).await?.context(
                Permanent("refusing to replace existing secret storage".into()),
            )?);
            resumed = Some(
                storage
                    .open_secret_store(std::str::from_utf8(&previous)?)
                    .await?,
            );
        }
        check_signing(&client, &store).await?;
        enc.bootstrap_cross_signing(None).await.context(Startup(
            "cross-signing failed, check account and interactive auth requirements".into(),
        ))?;
        confirm_identity(&client, &store, &key)
            .await
            .context(Startup(
                "could not confirm published Matrix signing keys and device".into(),
            ))?;
    }
    ensure!(
        enc.cross_signing_status()
            .await
            .is_some_and(|s| s.is_complete()),
        Permanent("missing cross-signing keys".into())
    );
    if pending {
        if m.e2ee.key_backup && !enc.backups().are_enabled().await {
            enc.recovery()
                .enable_backup()
                .await
                .context(Startup("cannot enable Matrix key backup".into()))?;
        }
        ensure!(
            m.e2ee.key_backup == enc.backups().are_enabled().await,
            Permanent("backup mode mismatch".into())
        );
        // Persist the key in the SDK's encrypted store before publishing it.
        // A lost response after the remote commit must not cause a rotation.
        let recovery = if let Some(previous) = resumed {
            previous
        } else {
            ensure!(
                storage.fetch_default_key_id().await?.is_none(),
                Permanent("secret storage changed during initialization".into())
            );
            let new = matrix_sdk_crypto::secret_storage::SecretStorageKey::new();
            let encoded = Zeroizing::new(new.to_base58().into_bytes());
            store.set_custom_value(RECOVERY, encoded.to_vec()).await?;
            storage
                .create_secret_store()
                .with_key(&new)
                .await
                .context(Startup("cannot publish Matrix secret storage".into()))?
        };
        db.bind(m, &key)?;
        print_key(
            std::io::stdout().lock(),
            Zeroizing::new(recovery.secret_storage_key()),
        )?;
        store.remove_custom_value(RECOVERY).await?;
    } else {
        db.check(m, &key)?;
        ensure!(
            m.e2ee.key_backup == enc.backups().are_enabled().await,
            Permanent("backup mode differs from initialized store".into())
        );
        if init && let Some(value) = store.get_custom_value(RECOVERY).await? {
            let value = Zeroizing::new(value);
            let recovered = enc
                .secret_storage()
                .open_secret_store(std::str::from_utf8(&value)?)
                .await?;
            print_key(
                std::io::stdout().lock(),
                Zeroizing::new(recovered.secret_storage_key()),
            )?;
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
            let r = client
                .sync_once(settings.clone())
                .await
                .context(Startup("Matrix sync failed during verification".into()))?;
            settings = settings.token(r.next_batch);
        }
    };
    let interactive = async {
        let identity = client
            .encryption()
            .request_user_identity(&user)
            .await
            .context(Startup("cannot query verification target identity".into()))?
            .context(Startup("no published identity".into()))?;
        let request = identity
            .request_verification()
            .await
            .context(Startup("cannot send verification request".into()))?;
        eprintln!("Accept the verification request as {target}.");
        let sas = loop {
            match request.state() {
                VerificationRequestState::Ready { .. } => {
                    if let Some(sas) = request.start_sas().await? {
                        break sas;
                    }
                }
                VerificationRequestState::Transitioned { verification } => {
                    break verification.sas().context(Startup("SAS required".into()))?;
                }
                VerificationRequestState::Cancelled(_) => {
                    anyhow::bail!(Startup("verification cancelled".into()))
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        if !sas.we_started() {
            sas.accept().await?;
        }
        while !sas.can_be_presented() {
            ensure!(
                !sas.is_cancelled(),
                Startup("verification cancelled".into())
            );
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
            anyhow::bail!(Startup("verification rejected".into()))
        }
        sas.confirm().await?;
        while !sas.is_done() {
            ensure!(
                !sas.is_cancelled(),
                Startup("verification cancelled".into())
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        ensure!(
            client
                .encryption()
                .get_user_identity(&user)
                .await?
                .is_some_and(|i| i.is_verified()),
            Startup("identity not verified".into())
        );
        eprintln!("Verified {target}.");
        Ok(())
    };
    tokio::select! {res=sync=>res,res=interactive=>res}
}

#[test]
fn recovery_output_propagates_flush_failure() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    assert!(print_key(Broken, Zeroizing::new("test".to_owned())).is_err());
}
