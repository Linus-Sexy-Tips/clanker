# Deploying Clanker

Use a separate container, data volume, and config directory for each platform. Both images run as UID and GID 65532 with a read-only root filesystem. They need outbound HTTPS and no inbound ports.

## Image verification

Choose the amd64 or arm64 image by its multi-architecture digest from the [release](https://github.com/Linus-Sexy-Tips/clanker/releases). The release includes four SPDX software bills of materials, one for each image (Fluxer and Matrix) on each architecture (amd64 and arm64). Run its exact verification commands before pulling either image. For example, set `IMAGE` to the full image reference ending in `@sha256:…` and `TAG` to the release tag.

```sh
cosign verify "$IMAGE" --certificate-identity "https://github.com/Linus-Sexy-Tips/clanker/.github/workflows/release.yml@refs/tags/$TAG" --certificate-oidc-issuer https://token.actions.githubusercontent.com
gh attestation verify "oci://$IMAGE" --repo Linus-Sexy-Tips/clanker
podman pull "$IMAGE"
```

## Providers

Copy the example config for your platform. The examples use Anthropic. Select a model supported by the configured provider and supply its API key. Each active tier needs a provider key. Disable web search and fetch or select Exa for non-Anthropic models. Set `context.max_images = 0` for text-only models.

| Provider | Secret name | File variable |
| --- | --- | --- |
| Anthropic | anthropic_api_key | ANTHROPIC_API_KEY_FILE |
| OpenCode Go or Zen | opencode_api_key | OPENCODE_API_KEY_FILE |
| Neuralwatt | neuralwatt_api_key | NEURALWATT_API_KEY_FILE |
| Exa | exa_api_key | EXA_API_KEY_FILE |

Create secrets as the rootless Podman user. Repeat for each key, token, and passphrase. Keep copies in a password manager.

```sh
read -rsp 'Anthropic API key: ' value && echo && printf '%s' "$value" | podman secret create anthropic_api_key - && unset value
```

Use either the file variable or its direct value without the `_FILE` suffix. Keep secrets out of TOML. Set `timezone` for daily limits and `source_url` for your fork. With `limits.enabled = true`, zero blocks spending. Set it to false for uncapped usage with accounting. In-flight calls can exceed a cap.

## Fluxer

Create a private bot application. Give it View channel, Send messages, Read message history, Add reactions, Create public threads, and Send messages in threads. Restrict which channels it can see. Store its token as `fluxer_bot_token`.

Copy [clanker.example.toml](../clanker.example.toml) to the Fluxer config directory as `clanker.toml`. Set `owner_id` and list each community under `[guilds]`. Choose allowed roles and channels. Use developer mode to copy IDs. For DM access, the user and bot must share a community.

### Fluxer Quadlet

Save as `clanker.container` in the user's Quadlet directory. Replace the digest and mount the provider secrets selected above. Config directories must be readable by the container user.

```ini
[Unit]
Description=Clanker for Fluxer

[Container]
ContainerName=clanker
Image=ghcr.io/linus-sexy-tips/clanker@sha256:<digest>
Volume=clanker-data:/data
Volume=%h/clanker/config:/config:ro,Z
Secret=fluxer_bot_token,target=/run/clanker/fluxer_bot_token,uid=65532,gid=65532,mode=0400
Secret=anthropic_api_key,target=/run/clanker/anthropic_api_key,uid=65532,gid=65532,mode=0400
Environment=FLUXER_BOT_TOKEN_FILE=/run/clanker/fluxer_bot_token
Environment=ANTHROPIC_API_KEY_FILE=/run/clanker/anthropic_api_key
ReadOnly=true
NoNewPrivileges=true
DropCapability=ALL
HealthCmd=["/app/clanker","--healthcheck"]
HealthInterval=60s
HealthTimeout=10s
HealthStartPeriod=120s
HealthRetries=3
HealthOnFailure=kill
StopTimeout=30

[Service]
Restart=always
RestartSec=10
RestartPreventExitStatus=78

[Install]
WantedBy=default.target
```

When upgrading Fluxer from v0.9.1 to v1.0.0, keep the existing config and ledger. Replace the old health command with `/app/clanker --healthcheck`. Use the JSON array above so Podman runs it without a shell.

## Matrix

Use Continuwuity v26.11.1 or newer with internal or hybrid authentication. Create a dedicated regular account with a fixed device ID and a non-expiring token. Use a fresh device without an existing encryption identity. Clanker does not perform OIDC, MAS, or application service login. Manage the display name and avatar in the account settings.

Copy [clanker-matrix.example.toml](../clanker-matrix.example.toml) to the Matrix config directory as `clanker-matrix.toml`. Set the homeserver HTTPS origin, bot MXID, device ID, and owner MXID. List each allowed room by ID. Add permitted inviters and users separately. Tell members that Clanker decrypts their requests and sends the selected conversation to external providers.

Create secrets named `matrix_access_token` and `matrix_store_passphrase`. Generate a strong, unique passphrase. Leave room-key backup off unless you intend to enable it at initialization.

### Device setup

Stop the daemon before running either command. Set `IMAGE` to the verified Matrix image by digest. Run this Bash function from the directory containing the Matrix config directory named `config`.

```sh
clanker_matrix_setup() {
  podman run --rm -it --log-driver=none --read-only --cap-drop=ALL \
    -v clanker-matrix-data:/data -v "$PWD/config:/config:ro,Z" \
    --secret matrix_access_token,target=/run/clanker/matrix_access_token,uid=65532,gid=65532,mode=0400 \
    --secret matrix_store_passphrase,target=/run/clanker/matrix_store_passphrase,uid=65532,gid=65532,mode=0400 \
    -e MATRIX_ACCESS_TOKEN_FILE=/run/clanker/matrix_access_token \
    -e MATRIX_STORE_PASSPHRASE_FILE=/run/clanker/matrix_store_passphrase \
    "$IMAGE" "$@"
}
```

Initialize once in a private terminal without session recording.

```sh
clanker_matrix_setup init
```

Save the recovery key offline when it appears. It protects the cross-signing secrets in Matrix secret storage. Restoring room history also needs the local crypto store or a room-key backup. If setup stops midway, rerun the same init command with the same account, device, and store. Clanker checks the binding before resuming. It refuses to replace existing secret storage.

```sh
clanker_matrix_setup verify
```

Accept the request on the owner's device. Compare the emoji or decimal codes on both devices. Type `yes` only if they match and confirm in the owner client. To verify an admin, append their exact MXID to `verify`. Use an encrypted two-person DM for operator commands.

### Matrix Quadlet

Save as `clanker-matrix.container`. Use the same digest, config, secrets, and data volume as device setup.

```ini
[Unit]
Description=Clanker for Matrix

[Container]
ContainerName=clanker-matrix
Image=ghcr.io/linus-sexy-tips/clanker-matrix@sha256:<digest>
Volume=clanker-matrix-data:/data
Volume=%h/clanker-matrix/config:/config:ro,Z
Secret=matrix_access_token,target=/run/clanker/matrix_access_token,uid=65532,gid=65532,mode=0400
Secret=matrix_store_passphrase,target=/run/clanker/matrix_store_passphrase,uid=65532,gid=65532,mode=0400
Secret=anthropic_api_key,target=/run/clanker/anthropic_api_key,uid=65532,gid=65532,mode=0400
Environment=MATRIX_ACCESS_TOKEN_FILE=/run/clanker/matrix_access_token
Environment=MATRIX_STORE_PASSPHRASE_FILE=/run/clanker/matrix_store_passphrase
Environment=ANTHROPIC_API_KEY_FILE=/run/clanker/anthropic_api_key
ReadOnly=true
NoNewPrivileges=true
DropCapability=ALL
HealthCmd=["/app/clanker-matrix","--healthcheck"]
HealthInterval=60s
HealthTimeout=10s
HealthStartPeriod=120s
HealthRetries=3
HealthOnFailure=kill
StopTimeout=30

[Service]
Restart=always
RestartSec=10
RestartPreventExitStatus=78

[Install]
WantedBy=default.target
```

## Operation

Install Quadlets under `$XDG_CONFIG_HOME/containers/systemd` or the default `~/.config/containers/systemd`. Enable lingering for the service user to start at boot. Substitute `clanker` for Fluxer.

```sh
systemctl --user daemon-reload
systemctl --user start clanker-matrix
journalctl --user -u clanker-matrix -n 50
podman healthcheck run clanker-matrix
```

Check `help` in an allowed room. The health check reads `/data/heartbeat` and defaults to a maximum age of 120 seconds. Configure `CLANKER_HEARTBEAT_MAX_AGE` in seconds. If you change `health.heartbeat_file`, set `CLANKER_HEARTBEAT_FILE` to match.

Runtime and I/O errors exit with 70 so systemd can restart the bot. Configuration and identity errors exit with 78 to prevent automatic restarts. Check config and mounted secrets. Matrix also checks the account and device returned by `/whoami`, the crypto store, and the binding in `/data/matrix/state.db`. Restore missing state before restarting.

### Backups

Stop the service and back up the config and complete named volume together. Protect the backup with encryption. Keep the token, passphrase, and recovery key separately. The Matrix volume includes `/data/matrix/crypto`. Never run two copies of the same device. Restoring an old snapshot also rolls back spending records and event claims.

Before upgrading, back up, verify the new digest, update the unit, reload systemd, and restart. To roll back, restore the matching volume and config before starting the older image.

### Docker

Use the same mounts and file variables as the Quadlets with `docker run --read-only --cap-drop ALL --security-opt no-new-privileges`. Mount secret files read-only for UID 65532. Use a separate named volume on `/data` for each bot. Docker reports health failures without restarting the container.

### From source

Run `cargo build --release --locked --workspace`. Point `CLANKER_CONFIG` at the chosen config, set the secret file variables, and choose a writable `data_dir`. Run `target/release/clanker` or `target/release/clanker-matrix`. Matrix needs the same `init` and `verify` steps as the container.
