# Clanker

A [Fluxer](https://fluxer.app) bot that answers approved users through Anthropic, OpenCode Go, OpenCode Zen, or Neuralwatt. It responds when mentioned, when someone replies to it, or in a DM, and can search the web and read links through Anthropic or Exa.

- Context is limited to the reply chain the bot was called from, not the whole channel.
- Access is controlled by user ID, by role per community, or per channel. The bot leaves unlisted communities.
- Spending is capped per user each day and across all users each month, with owner alerts by DM.
- An optional pro tier assigns a different model, web budget, and daily cap to chosen users or roles.
- Web search and fetch list cited sources under each answer.
- Prompt caching is enabled for the system prompt and recent reply chains.

## Usage

Mention the bot, reply to one of its messages, or DM it (users allowed by ID only). Reply to its answer to continue a conversation.

Mention the bot with `help` or `usage` to run user commands. The owner can also run `status`, `usage all`, and management commands (personality, status message, access grants, blocks, pro users, admins, and daily usage resets). Run `help` for the full command list. Admins can run `status`, `usage all`, and access/block/pro commands.

## Running it

You need:

- a private Fluxer bot application with View channel, Send messages, Read message history, Add reactions, Create public threads, and Send messages in threads permissions
- an Anthropic, OpenCode (Go or Zen), or Neuralwatt API key
- an Exa API key if you use Exa for web search and fetch
- Podman or Docker (amd64 or arm64), or Node.js 24.15 or newer

The container image is `ghcr.io/linus-sexy-tips/clanker`, signed with cosign. See [docs/deploy.md](docs/deploy.md) for deployment steps.

## Configuration

Copy [clanker.example.toml](clanker.example.toml) to `/config/clanker.toml` and edit it. With the Anthropic defaults, only `owner_id` is required. List each community under `[guilds]` with the roles that may use the bot.

To use Neuralwatt (or OpenCode Go or OpenCode Zen) with Exa:

```toml
[model]
provider = "neuralwatt" # or "opencode-go", "opencode-zen"
name = "deepseek-v4.1-flash"

[tools]
provider = "exa"
```

Secrets come from environment variables (`FLUXER_BOT_TOKEN`, plus `ANTHROPIC_API_KEY`, `OPENCODE_API_KEY`, `NEURALWATT_API_KEY`, and `EXA_API_KEY` as needed) or from files named in their `*_FILE` variants.

## Privacy

Fluxer delivers every message in the channels the bot can see, and Clanker discards messages that don't trigger it. For each answer, Clanker sends the reply chain (display names, timestamps, text, and images) to the configured model provider (Anthropic, OpenCode Go, OpenCode Zen, or Neuralwatt). When Exa web tools are enabled, search queries and fetched URLs are sent to Exa.

On disk, Clanker keeps only a spending ledger (IDs, token counts, and costs). Recent API turns stay in memory for 5 minutes. Logs contain no message text unless debug logging is on.

## Development

Requires Node.js 24.15 or newer.

```sh
npm ci
npm run check
npm run build
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/design.md](docs/design.md).

## License

[AGPL-3.0-or-later](LICENSE). If you run a modified version, publish its source and set `source_url` in the config to it.
