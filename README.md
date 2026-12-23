# SlopBot

SlopBot answers questions on [Fluxer](https://fluxer.app) and [Matrix](https://matrix.org). Each Rust binary runs independently and has its own config, secrets, access rules, and SQLite ledger.

| Platform | Image | Example config |
| --- | --- | --- |
| Fluxer | ghcr.io/linus-sexy-tips/slopbot-fluxer | [slopbot-fluxer.example.toml](slopbot-fluxer.example.toml) |
| Matrix | ghcr.io/linus-sexy-tips/slopbot-matrix | [slopbot-matrix.example.toml](slopbot-matrix.example.toml) |

See [deployment](docs/deploy.md) for signed images, Podman Quadlets, and Matrix device setup. Both images run on Linux amd64 and arm64.

## Usage

Mention the bot, reply to its answer, or send a direct message. Matrix also accepts `!slopbot` and follow-ups in threads SlopBot starts. Use `help` for available commands and the source link. Use `usage` for spending totals.

Fluxer checks community, channel, role, and user IDs. Matrix checks exact room and user IDs. Matrix operator commands need an encrypted message from a verified device. A third participant or invitation ends direct-message access.

## Configuration

Choose Anthropic, OpenCode Go, OpenCode Zen, or Neuralwatt for each tier. Use Anthropic web tools with Anthropic models or Exa with any provider. A pro tier can have its own model, context budget, and daily cap.

With `[limits]` enabled, each user has a daily cap and the instance has a monthly cap. Setting `enabled = false` disables spending caps and percentage alerts. Usage recording and request limits stay on.

## Privacy

Matrix end-to-end encryption ends at SlopBot. The configured model provider receives the selected reply chain or thread, including author labels, timestamps, and supported images. Web tools send queries and URLs to the search provider. Tell room members before inviting the bot.

The ledger contains IDs, costs, and administrative settings. Recent model turns stay in memory for a limited time. Matrix also stores device keys, room state, sync progress, and event IDs on disk. See [storage and access](docs/design.md).

## Development

Use Rust 1.100.1 with rustfmt and Clippy, a C compiler, and CMake.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --locked --release --workspace
```

See [contributing](CONTRIBUTING.md) and [security reporting](SECURITY.md).

## License

[AGPL-3.0-or-later](LICENSE). If you run a modified version, publish its source and set `source_url` to that source.
