# Clanker design

Clanker is a self-hosted Fluxer bot that answers approved users with models from Anthropic, OpenCode Go, OpenCode Zen, or Neuralwatt, and can search the web and read links through Anthropic or Exa. It is built for small communities where the operator controls who may use it, where, and at what cost, much like [baibot](https://github.com/etkecc/baibot) for Matrix.

## Goals

- Answer approved users who mention the bot, reply to it, or DM it, using only that reply chain as context.
- Let the operator control communities, channels, users, roles, DMs, and spend.
- Keep costs low with prompt caching, capped context and tool use, and spending caps.
- Store no message content.

## Licence

Clanker is licensed under AGPL-3.0-or-later, so anyone running a modified version must offer its source to its users. `help` links to `source_url` so operators comply by default. Dependencies need AGPL-compatible licences (MIT, Apache-2.0, BSD, or ISC).

## Fluxer facts this design relies on

- Nobody can log in as a bot. The owner edits its name, avatar, and bio in User Settings > Applications.
- The bot's user ID is its application ID, and its token has the form `<application id>.<secret>`. Only the owner can install a private bot (`bot_public` off), with Manage Community.
- Fluxer has no gateway intents, so the bot receives every message with content in every channel it can view.
- `MESSAGE_CREATE` carries `guild_id`, the author's `member` with role IDs, `message_reference`, and `referenced_message`.
- REST can fetch one message (older ones need Read Message History), fetch a member's roles, and leave a community. Member update and remove events report role changes.
- Users can DM a bot only if they share a community with it.
- Thread messages carry the thread's ID, not the parent's. REST messages carry no nicknames.
- Bot messages hold up to 4,000 characters, counted as JavaScript string length.
- `allowed_mentions` must be `{"parse": [], "replied_user": …}` on every create and edit, because omitting `parse` allows every mention and edits re-parse mentions.
- Flag `SUPPRESS_EMBEDS` (4) works on create and edit, and `[title](<url>)` links never unfurl.
- The instance blocklist can refuse a message or edit with 403 `CONTENT_BLOCKED`.
- Sends, edits, and typing are each limited to 20 per 10 seconds per channel, and all requests to 50 per second.
- Fluxer enforces against deception and selfbots, so Clanker runs as a normal bot application that says it is an AI.

## How a message flows

```
MESSAGE_CREATE
  1. Ignore    bots, webhooks, ourselves, system messages (types other than 0 and 19)
  2. Where     allowed community and channel, or a DM
  3. Trigger   <@us> in the text, a reply to us, or a DM
  4. Who       owner, admin, access.users, or an allowed role
  5. Cooldown  per user, commands included
  6. Command   help, usage, usage all, status, owner and admin commands
  7. Slot      one request per user, global concurrency limit and queue
  8. Spend     check today's and this month's spend against the caps, or send a limit notice
  9. Chain     build the reply chain and check it against the budget
 10. Model     stream the answer, run Exa tools if configured, and record each call's cost
 11. Reply     post, edit, add sources, split
```

Steps 1 to 9 cost nothing. The model provider is called only if all of them pass.

## Access control

Access is granted to the owner (`owner_id`), [admins](#admins), users in `access.users`, members with a role in `guilds.<id>.roles`, and members of any community with `guilds.<id>.everyone` (its @everyone role has the community's ID, and `grant community` sets it too).

Users in `access.blocked_users` or blocked with `block user` are never allowed, whatever their grants, roles, and communities. The owner can't be blocked, and an admin must be removed before being blocked. `revoke user` only removes access by ID (from `access.users` or `grant user`), so roles and communities still let the user in.

Community messages carry member roles, and roles allow use in communities only. DMs and group DMs require the owner, an admin, or a user allowed by ID (`access.users` or `grant user`). For those users, Clanker looks up roles in each listed community to determine their caps. Successful lookups stay cached for 5 minutes and refresh on member events, so revoking a role takes effect immediately.

The bot answers only in communities listed under `guilds` (leaving unlisted ones on `READY` and `GUILD_CREATE` when `access.guilds_leave_unlisted` is true) and in `guilds.<id>.channels` when set (matching threads through their parent channel). DMs require `dms.enabled`, except for the owner. Group DMs require `dms.groups` (on by default, leaving group DMs when off), and only the owner can add a private bot to one.

Required permissions are View channel, Send messages, Read message history, Add reactions, Create public threads, and Send messages in threads. The install link and bitmask are in [deploy.md](deploy.md#fluxer).

### Admins

The owner adds and removes admins with `admin add user` and `admin remove user`, stored in the ledger database (users only, not roles). Admins always have access, including DMs when `dms.enabled` is on. They can run `access`, `grant`, `revoke`, `block`, `unblock`, `pro`, `pro add`, `pro remove`, `status`, and `usage all`, and can't run `personality`, `presence`, `reset`, or `admin`. They can't change the owner's or another admin's access or pro tier. The owner gets a DM quoting the bot's reply for each change an admin makes.

### Owner alerts

The owner gets a DM:

- at 80% of the monthly cap, and again when spend reaches it (each once a month)
- on leaving an unlisted community, quoting its name as plain text (at most 3 an hour)
- when Anthropic, OpenCode Go, OpenCode Zen, Neuralwatt, or Exa rejects an API key or refuses a request over a spend, allowance, or credit limit (once per provider and kind per day)
- when the ledger can't be written (once until a write works again)
- when a call has neither provider cost metadata nor fallback prices (once per model per day)
- after 3 failed answers in a row
- for each change an admin makes

Owner alert DMs suppress embeds and sanitize untrusted community names as plain text.

## Triggers and commands

A message triggers the bot if its own text mentions it (`<@id>`, `<@!id>`, or one of the bot's own roles), if it replies to a bot answer (a reply to a command reply or notice needs a mention), or if it is a DM. Command messages and bot notices are excluded from reply-chain context. Edits and forwards never trigger it. The payload's mention list includes forwarded content, so it is used only for display names.

A command is a triggered message without attachments whose whole text, minus the mention, is a keyword. Requiring a mention avoids colliding with other bots' `!` prefixes.

| Command | Who | Reply |
|---|---|---|
| `help` | Allowed users. | Bot identity, provider, model, effort, web tools, user caps, and source link. |
| `usage` | Allowed users. | Own spend today and everyone's spend this month, against the caps. |
| `usage all` | Owner and admins. | Spend per user this month and today. |
| `status` | Owner and admins. | Version, uptime, gateway state, provider/model, communities, today's usage and cache hit rate, monthly spend, and active/queued requests. |
| `personality` (`set <text>`, `reset`) | Owner. | Shows or replaces the personality and style section of the system prompt, saved in the ledger database. |
| `presence` (`set <text>`, `clear`, `reset`) | Owner. | Shows or changes the bot's status message, saved in the ledger database and applied at every start. |
| `access`, `grant user\|role\|community <id>`, `revoke user\|role\|community <id>` | Owner and admins. | Lists or changes access on top of the config, saved in the ledger database. Revoking a user keeps role and community access. |
| `block user <id>`, `unblock user <id>` | Owner and admins. | Blocks a user whatever their grants and roles, or lifts the block. Users in `access.blocked_users` stay blocked. |
| `pro`, `pro add user\|role <id>`, `pro remove user\|role <id>` | Owner and admins. | Lists or changes [pro tier](#pro-tier) membership on top of `[pro]`. A user removed by ID stays off even with a pro role. |
| `admin add user <id>`, `admin remove user <id>` | Owner. | Adds or removes an [admin](#admins), saved in the ledger database. |
| `reset <user>` | Owner. | Clears the user's spend for today while keeping earlier calls in the monthly total. |

## Context: reply chains only

1. The walk starts at the triggering message, takes its `referenced_message`, and fetches further parents.
2. It stops at the root, at a deleted parent, at a parent in another channel, or at the nearest bot answer with a live [replay entry](#prompt-caching).
3. A chain over `context.max_messages` (50) or `context.max_chain_tokens` (50,000) gets a "start a new thread" reply instead of a model call, because trimming old messages would break caching.

Rendering rules:

- Bot answers become `assistant` turns and everything else becomes `user` turns. Same-side messages merge, and notices and command replies are skipped.
- A chain that starts with an assistant turn gets `[Earlier messages aren't available.]` as its first user turn.
- Labels use fixed facts, such as `[Alice · 2026-11-01 14:05 PST]`, with each message's text delimited inside `<message>...</message>` tags (escaping closing tags) so a message always renders the same and cannot forge labels. Names use `global_name`, else `username`. Channel mentions resolve only within the current community and its allowed channels, and never in DMs.
- Messages from unapproved users in the chain are included and labelled like the rest.
- Up to `context.max_images` (4) PNG, JPEG, GIF, or WebP images go as base64, newest first, each up to 5 MiB and 8,000 pixels a side. Other files are listed by name, type, and size.

Token counts are local estimates that err high: UTF-8 bytes divided by 2 for text, and one token per 28×28 patch after scaling an image to a 2,576-pixel long edge (at most 4,784, or 4,800 if dimensions are unknown). A replayed answer counts its `output_tokens` plus an estimate of any carried tool calls and tool results.

## Calling the model

Clanker supports four model providers:

- `model.provider = "anthropic"` (default): calls `https://api.anthropic.com` over the Anthropic Messages streaming API (`@anthropic-ai/sdk`) with `ANTHROPIC_API_KEY`. The base URL is fixed so `ANTHROPIC_BASE_URL` can't redirect it. Default model is `claude-haiku-5-5`, with built-in prices for Haiku, Sonnet, and Opus 5.5.
- `model.provider = "opencode-go"`: calls `https://opencode.ai/inference/go/anthropic` over the Anthropic Messages streaming API (`@anthropic-ai/sdk`) with `Authorization: Bearer $OPENCODE_API_KEY`. OpenCode Console serves all OpenCode Go text models through this endpoint and translates requests for non-Anthropic model families. Each request sends `User-Agent: clanker/<version>` and an opaque per-conversation `x-opencode-session` header derived from a SHA-256 hash of the chain's root message ID.
- `model.provider = "opencode-zen"`: calls `https://opencode.ai/inference/anthropic` over the Anthropic Messages streaming API (`@anthropic-ai/sdk`) with `Authorization: Bearer $OPENCODE_API_KEY`. OpenCode Console serves pay-as-you-go Zen models through this endpoint with the same translation layer, `User-Agent`, and `x-opencode-session` header as OpenCode Go.
- `model.provider = "neuralwatt"`: calls `https://api.neuralwatt.com/v1/chat/completions` over Node's built-in `fetch` with `Authorization: Bearer $NEURALWATT_API_KEY`, `stream_options.include_usage = true`, `User-Agent: clanker/<version>`, and an opaque per-conversation `X-NW-Conversation-ID` header derived from the chain's root message ID. Using stateless `/v1/chat/completions` (instead of `/v1/messages`) gives exact energy-billed costs in `: cost` SSE comments, prompt-cache token counts, and zero-data-retention handling with no extra dependencies.

Anthropic, OpenCode Go, and OpenCode Zen send adaptive thinking (`display: "omitted"`), configurable `effort` (default `medium`), and `max_tokens` (default 8,000, including thinking). Neuralwatt sends `reasoning_effort` and `max_tokens`, and preserves `reasoning_content` across tool-call turns. API version `2026-10-21` (SDK 1.x) rejects sampling parameters and citations in user turns, so cited text travels only in assistant turns.

### Web search and fetch

`tools.provider` selects how `web_search` and `web_fetch` run:

- `tools.provider = "anthropic"` (default): uses Anthropic's server-side `web_search_20260318` (3 uses, US$0.01 each) and `web_fetch_20260318` (3 uses, 10,000 tokens a page, citations on), both with `allowed_callers: ["direct"]`. This works only when every active tier uses `model.provider = "anthropic"`.
- `tools.provider = "exa"`: defines `web_search` and `web_fetch` as client tools and runs them against `https://api.exa.ai` using `EXA_API_KEY`. This works with Anthropic, OpenCode Go, OpenCode Zen, and Neuralwatt models.
  - `web_search` calls `POST /search` (`type: "auto"`, up to 8 results, 1,000-character `highlights` per result) and passes `allowed_domains`, `blocked_domains`, and `user_location.country`. Returned URLs are filtered locally against the same domain rules, metadata is capped, and total result size stays inside `SEARCH_RESULT_TOKENS`.
  - `web_fetch` restricts fetches to exact URLs that appeared in the conversation or in `web_search` results, validates the URL (http/https only, no embedded credentials, canonicalized paths and IDN rules) against `allowed_domains` and `blocked_domains` before calling `POST /contents` with `maxAgeHours: 24` and a character limit matching `max_content_tokens`, and revalidates the final redirect URL returned by Exa.
  - Clanker enforces `max_uses` per turn for each tool, shows the same live status lines in Fluxer (`🔎 searching:` / `📄 reading:`), and numbers results like `[1]` so the model cites them inline.

### Pro tier

`[pro]` (off by default) gives listed users and roles, plus those added with `pro add`, a second tier. By default it uses `claude-sonnet-5-5` (or inherits `model.provider` when `pro.provider` isn't set, requiring an explicit `pro.model` for `opencode-go`, `opencode-zen`, and `neuralwatt`) at effort `high`, `max_tokens` 16,000, 10 searches, 5 fetches, a 100,000-token reply chain in a 200,000-token request, and US$10 a day. Domains, page size, images, and the monthly cap are shared across tiers.

The person who pays for a request picks its tier, so in one thread a pro user's turns use the pro tier and everyone else's use the standard tier. Each tier has its own system prompt (web budgets differ), prompt cache, and replay fingerprint, so a turn from the other tier rebuilds from text. Pro access still requires normal access.

### Context budget

Haiku 5.5 charges US$0.10 / US$0.50 per million input / output tokens up to 100,000 prompt tokens (cached ones included), and US$0.50 / US$2.50 above that. Every standard request stays below:

```
system prompt + tools          ~3,000
reply chain (max_chain_tokens) 50,000
web fetch   3 × 10,000         30,000
web search  3 × ~4,000         12,000
-------------------------------------
worst case                    ~95,000  (< 100,000)
```

Startup validation rejects budgets over `context.max_request_tokens` (100,000). Fetched Anthropic [PDFs](#pdfs) are the exception. With the pro defaults, the budget is 193,000 tokens, under `pro.max_request_tokens` (200,000).

### System prompt

Fixed text (`src/prompt.ts` or `model.system_prompt_file`) contains nothing per-request, so one cache entry serves every chain. It states that the bot is an AI, asks for chat-style Markdown, and treats quoted and fetched content as data, not instructions. A generated "Web budget" section tells the model its search and fetch counts for the tier (and, with Exa, asks it to cite numbered results inline with `[1]`). The newest user turn starts with a line like `[Context: community "Name", channel #name, Sunday, 2026-11-01]`, dated from the message itself so replays match.

### Stop reasons and errors

- `pause_turn` continues unchanged up to 3 times.
- `refusal` replaces any streamed text with a short decline.
- `tool_use`: with Exa configured, Clanker runs `web_search` and `web_fetch` calls up to their per-turn `max_uses` limits and sends `tool_result` blocks back to the model. Any unknown or disabled tool call gets an error `tool_result`, counts against the 3 non-web continuations, and marks the turn non-replayable. Logs record block types and tool names, never text.
- `max_tokens` posts the text with a cut-off note. Web tool errors are returned to the model as tool errors so it can still answer.
- Any other stop (`stop_sequence`, `model_context_window_exceeded`) posts the text with an early-stop note.
- The SDK retries 408, 409, 429, 5xx, and connection errors twice before the response starts. Clanker retries a broken stream once if no content had arrived.
- Each call's deadline is 60 s + 20 ms per `max_tokens` + 10 s per allowed web tool use, at least 180 s (280 s by default). An overall turn deadline caps multi-call turns at twice one call's deadline (up to 30 minutes).
- Actual spend is rechecked before every continuation, retry, and Exa tool call. Reaching a cap mid-turn stops the turn early with a note.
- A failed answer posts a provider-unavailable notice for model provider errors or a generic error notice otherwise. Raw provider error strings stay at debug level only. A replayed chain rejected with HTTP 400 rebuilds from text and retries once.

## Prompt caching

Prompt caches reuse an opening only when it is byte-identical (`tools` → `system` → `messages`), so request bodies keep a fixed key order.

1. Tools and the system prompt sit behind a 1-hour breakpoint (`cache.system_ttl`) shared by every chain.
2. Automatic caching puts a 5-minute breakpoint on the latest message, renewed on each hit.
3. Follow-ups hit the cache only when earlier turns go back as returned (including thinking blocks, tool calls, tool results, and citations). Clanker keeps each answer's exact request and response sequence in memory, keyed by its Fluxer message IDs.
   - A follow-up sends the stored request, the stored answer (including any Exa `tool_use` and `tool_result` messages), and the new user turn.
   - Entries match only the same provider, model, effort, `max_tokens`, tools, system TTL, and prompt.
   - A replay over the chain limits rebuilds from text, costing one cache miss.
   - A 5-minute breakpoint on the last stored user turn (or last `tool_result` user turn) keeps the 20-block lookback from missing it.
   - Entries live `cache.replay_ttl_seconds` (300) after last use, within a non-sliding maximum lifetime of 4× that TTL, 2,000 entries, and `cache.replay_max_mb` (64). `MESSAGE_UPDATE`, `MESSAGE_DELETE`, and `MESSAGE_DELETE_BULK` invalidate every replay entry containing an affected Fluxer message ID.

Haiku 5.5 cache reads cost 0.1× input, 5-minute writes 1.25×, and 1-hour writes 2×. On OpenCode Go, OpenCode Zen, and Neuralwatt, the per-conversation session header (`x-opencode-session` or `X-NW-Conversation-ID`) routes follow-ups to the same backend cache.

## Replying in Fluxer

Long answers in a community channel move to a thread: text is held back (tool status lines still show) until the answer finishes or passes `replies.thread_after_chars` (default 500). A long answer starts a thread on the question, deletes the status message, and streams there so the channel stays uncluttered. Without permission to start threads, it posts in the channel. When walking a chain, a message with such a thread (or an older pointer reply) reads the answer from the thread.

In threads started by Clanker (or on one of its messages), every message from an allowed user addresses the bot. Consecutive messages from the same allowed user batch until quiet for 3 seconds (up to a 15-second max wait so continuous typing can't starve the thread), while different users get separate queued turns so tiers and allowances stay isolated. Each turn is anchored to its payer's message (excluding later posts), rechecks access and cooldown before spending, and requeues transient concurrency rejections up to 3 times. In other threads, only mentions trigger the bot, and context is that message plus the thread's first message. Unapproved users never trigger thread metadata lookups.

- A typing indicator repeats every 8 seconds until the first post.
- The first text posts as a reply, then edits at most every 1.5 seconds. It pings the author only in communities.
- While a web tool runs, a subtext line shows `🔎 searching: <query>` or `📄 reading: <host>`.
- Up to 10 deduplicated citations appear under **Sources** as `[title](<url>)` links without previews. Anthropic fetch citations map from document index to URL, and Exa citations resolve inline `[n]` markers outside code blocks (falling back to URLs in the text, fetched pages, or top search results).
- Replies over 4,000 characters split at paragraph or line breaks, and any split code block is closed and reopened across parts. Each part replies to the previous one.
- `allowed_mentions` permits only the reply ping. Any part refused with `CONTENT_BLOCKED` becomes a short note.

## Spending caps

### Accounting

Each API call is recorded in integer micro-dollars in `<data_dir>/clanker.db` (time, user, community, model, tokens, searches, fetches, and cost).

For Anthropic, cost is computed from `usage`:

```
input_tokens                        × input price
cache_creation_input_tokens         × 1-hour write price for the 1-hour part, 5-minute for the rest
cache_read_input_tokens             × read price
output_tokens                       × output price
server_tool_use.web_search_requests × US$0.01
```

Long-context rates apply when prompt tokens exceed the threshold. The streamed TTL breakdown applies only to the first iteration, so later writes count as 5-minute (and without a breakdown, all writes count as 1-hour).

For OpenCode Go and OpenCode Zen, cost comes from `message_delta.usage` (`opencode.allowance + cost`), which covers Go plan allowance burn and pay-as-you-go balance charges. Token and cache counts come from `opencode.tokens` when present.

For Neuralwatt, cost comes from each streaming response's `: cost` SSE comment (`request_cost_usd`), which reflects the account's actual energy-billed (or token-billed) charge. Consumed energy from `: energy` is recorded in the info log, and token and cache counts come from `usage.prompt_tokens_details` (`cached_tokens` and `created_cache_tokens`).

For Exa, cost comes from each `/search` or `/contents` response's `costDollars.total` (falling back to list rates of US$0.007 per search and US$0.001 per fetched page if omitted), and is added to the calling turn's ledger row.

### Caps

- Per user per day: US$5.00 (`limits.user_daily_usd`). `[[limits.overrides]]` per user or role can only raise it (the highest match applies), and a default of 0 restricts the bot to users and roles with an override.
- Pro users per day: US$10.00 (`pro.user_daily_usd`), unless an override is higher. A pro user who reaches it waits for the next day, with no fallback to the standard tier.
- All users per month: US$100.00 (`limits.monthly_usd`).

Days start at midnight in `timezone`, and months start on the 1st. A request starts if the user's spend today and everyone's spend this month are both below their caps, and each continuation, retry, or Exa tool call rechecks actual spend before starting. Actual cost is recorded per API call once known, with no advance cost estimates, so an in-flight call or concurrent turns can still overshoot slightly. A cap of 0 blocks. If the ledger can't be written, costs are held in memory, still count, and flush once a write succeeds.

### Typical costs

With the Anthropic Haiku 5.5 defaults, a short answer costs about a tenth of a cent, each search adds a cent, and a long answer with several searches and pages costs US$0.05 to US$0.15. With OpenCode Go, OpenCode Zen, or Neuralwatt and Exa, model costs follow the chosen provider's billing plus about US$0.007 per Exa search and US$0.001 per Exa fetch.

### PDFs

On Anthropic, `max_content_tokens` applies only to text, so a fetched PDF arrives whole (sometimes over 100,000 tokens). Its actual cost is recorded like any other call.

### Limit notices

A user's first block in a period gets a notice:

> @Alice, you've reached your daily limit of US$5.00. It resets at midnight UTC (in 3 h 12 min).

> I've reached my monthly spend limit of US$100.00. It resets on 2026-12-01.

Later blocks get only a `⏳` reaction. With `limits.notice = "dm"`, community notices go by DM (falling back to the channel) and the channel gets `⏳`. Once monthly spend reaches the cap, the owner is [alerted](#owner-alerts) and every request is refused until next month.

## Abuse guards

- `limits.cooldown_seconds` (5) per user, commands included, plus one request in flight per user. Extra messages get a `🐢` at most once a minute.
- `limits.max_concurrent` (4) requests at once, with up to `limits.max_queue` (8) waiting up to 60 seconds for a slot. A full queue or timeout gets a "busy" notice at most once a minute per channel.
- The REST client follows rate-limit headers, waits out a 429 up to 3 times (at most 60 seconds each), retries a failed 5xx or network send twice, and sends one request at a time per channel.
- No tool modifies state or runs code, so injected instructions can only affect the reply text.

## Privacy and data

- Only channel permissions limit what the bot receives. Messages that don't trigger it are dropped at the first failed check and never logged or stored.
- Sent to the configured model provider (Anthropic, OpenCode Go, OpenCode Zen, or Neuralwatt): the system prompt, the reply chain (names, timestamps, text, and images), and the context line. See Anthropic's [Commercial Terms](https://www.anthropic.com/legal/commercial-terms) and [data retention policy](https://privacy.claude.com/en/articles/7996866-how-long-do-you-store-my-organization-s-data), OpenCode's [Console documentation](https://opencode.ai/docs/console/), or Neuralwatt's [API documentation](https://docs.neuralwatt.com).
- Sent to Exa (when `tools.provider = "exa"`): search queries, optional country code, and URLs fetched. Websites see Anthropic's or Exa's servers, not the host.
- On disk: the spending ledger and flags for notices and alerts already sent, kept until deleted. In memory: exact turns and role IDs, 5 minutes each.
- Logs carry IDs, costs, and token counts. Message text appears only with `log.level = "debug"`, which warns at startup.
- `help` and the bio name the configured providers and state that the bot is an AI.

## Configuration

One TOML file at `/config/clanker.toml` (or the path in `CLANKER_CONFIG`), documented in [clanker.example.toml](../clanker.example.toml).

- Startup validation rejects unknown keys and out-of-range values and prints every problem found. Provider secrets and cross-key checks (budget, prices, caps, and prompt file) run once the schema passes.
- Secrets come from `FLUXER_BOT_TOKEN` plus whichever provider keys are active (`ANTHROPIC_API_KEY`, `OPENCODE_API_KEY`, `NEURALWATT_API_KEY`, `EXA_API_KEY`), or their `*_FILE` variants, never both. The Fluxer token must look like `<application id>.<secret>`.
- `[prices."<model>"]` adds a model or replaces a built-in one completely. Replacing Haiku 5.5 requires a `long_context` table. OpenCode Go, OpenCode Zen, and Neuralwatt models don't require `[prices]`.
- `model.system_prompt_file` and `health.heartbeat_file` resolve against the config's directory, and `data_dir` resolves against the working directory.
- `CLANKER_HEARTBEAT_FILE` (default `/data/heartbeat`) must match a changed `data_dir` or `health.heartbeat_file`.
- Each web tool takes `allowed_domains` or `blocked_domains`, not both.

## Stack

- TypeScript 7 on Node.js 24.15 or newer (the container runs Node 26).
- `@fluxerjs/rest`, `@fluxerjs/ws`, and `@fluxerjs/types` (not `@fluxerjs/core`'s `Client`, which caches message content and drops member events on cache misses). Clanker adds send retries, a 90-second READY watchdog, socket timeouts, and de-duplication.
- `@anthropic-ai/sdk` (used for Anthropic and OpenCode's Anthropic Messages endpoints), `zod`, `smol-toml`, Node's built-in `fetch` (for Neuralwatt and Exa), and `node:sqlite` (no native modules). `vitest` and `biome` are used for development.
- Exact versions in `package-lock.json`, installed without scripts.

## Repository layout

```
src/
  index.ts          startup, heartbeat, shutdown
  app.ts            message flow, owner alerts
  config.ts         schema, secrets, tiers, context budget
  fluxer.ts         gateway and REST
  access.ts         who and where
  triggers.ts       triggers and commands
  commands.ts       command and notice texts
  chain.ts          reply chains, session IDs
  replay.ts         exact-turn cache
  claude.ts         Anthropic and OpenCode Go/Zen streaming, client tool loop, errors
  neuralwatt.ts     Neuralwatt Chat Completions streaming transport and cost/energy parsing
  exa.ts            Exa web search and fetch client
  render.ts         edits, sources, splitting
  spend.ts          costs, caps
  store.ts          SQLite ledger
  guards.ts         cooldown, concurrency
  prompt.ts         system prompt
  healthcheck.ts    health check
  log.ts, money.ts, time.ts, types.ts
test/               unit tests, fixtures, fakes
docs/               design.md, deploy.md
.github/workflows/  ci.yml, release.yml
clanker.example.toml, Containerfile, renovate.json
```

## Container and releases

- The image is distroless `nodejs26-debian13:nonroot`, pinned by digest and running as UID 65532. With no native modules, arm64 builds without emulation.
- At runtime, `/config` is read-only, `/data` holds the ledger and heartbeat, the root filesystem is read-only, capabilities are dropped, and no ports are opened. Outbound traffic goes only to `api.fluxer.app`, `gateway.fluxer.app`, `fluxerusercontent.com`, the configured provider hosts (`api.anthropic.com`, `opencode.ai`, `api.neuralwatt.com`, `api.exa.ai`), and `health.ping_url`.
- Exit code 78 means an invalid config or rejected bot token so service managers stop retrying. Exit code 70 is used for other fatal errors. On SIGTERM, answers get up to 15 seconds and the process exits within 20.
- The heartbeat file is touched on each gateway heartbeat acknowledgement (about every 41 seconds) and must be younger than `CLANKER_HEARTBEAT_MAX_AGE` (120 seconds). Podman ignores `HEALTHCHECK` in OCI images, so Quadlet units set `HealthCmd=`.
- A `vX.Y.Z` tag matching `package.json` pushes `ghcr.io/linus-sexy-tips/clanker:X.Y.Z` and `:X.Y` for amd64 and arm64, never `latest`. The image is cosign-signed by digest (keyless, identity `release.yml` at the tag), with build provenance for `gh attestation verify` and an SPDX SBOM on the GitHub release. Verification commands are in [deploy.md](deploy.md#verifying-the-image).
- SHA-pinned CI actions run typecheck, lint, tests, and build on Node 24 and 26, plus `npm audit`, a base-image signature check, and a two-architecture container build with a smoke test. Renovate proposes updates, and see [SECURITY.md](../SECURITY.md) for vulnerability reporting.
