# SlopBot design

## Workspace

`slopbot-core` owns configuration, commands, provider clients, citations, media checks, spend accounting, and the in-memory reply cache. The platform adapters supply authorization, history, streaming, and delivery. Each instance uses its own data directory.

`slopbot-fluxer` connects to the Fluxer gateway with Tokio Tungstenite and calls REST endpoints with reqwest. `slopbot-matrix` uses the Matrix Rust SDK with rustls, SQLite, and end-to-end encryption.

## Fluxer

The bot leaves unlisted communities by default. Each listed community can restrict channels and grant access to everyone or selected roles. Direct user grants apply across listed communities. One-to-one DMs require direct access. Group DMs have a separate switch.

User and bot-role mentions, replies to the bot, and messages in its threads can start turns. Other bots, webhooks, and system events cannot start a turn. Replies can notify the asker. Text in an answer cannot trigger user, role, or everyone mentions. Long answers can move into a public thread. The adapter splits replies at 4,000 UTF-16 units and reopens code fences across parts.

## Matrix

Classic client-server v3 sync drives the bot. A successful sync updates the heartbeat even if there are no events. The first sync establishes room boundaries and skips old messages. Subsequent syncs resume from the saved token. Each sync requests 100 timeline events per room. For rooms joined at the previous checkpoint, limited timelines backfill up to ten pages of 100 events within 15 seconds. If backfill fails or reaches a limit, the bot logs a warning and continues with the events it received. The bot ignores its own events, notices, reactions, edits, and redactions as requests. Edits and redactions invalidate cached turns.

A request starts with an explicit mention, an exact bot MXID or Matrix pill, a direct reply to the bot, or the configured prefix. DMs, threads SlopBot started, and threads rooted on SlopBot's messages also accept unaddressed follow-ups. The bot records its thread roots per room. A thread fallback reply points to a previous event for older clients and does not count as a direct reply.

### Access

An inviter must be the owner, an admin, or an exact MXID on the inviter list. The destination must be listed unless the inviter also has direct access and requests a DM. The bot checks joined and invited members before using DM access. Only the bot and the intended peer may be present.

Room IDs can include a server name or use the domainless form introduced in room version 12. Aliases, Spaces, and homeserver patterns confer no access. A room grant opens an already listed room to everyone. A configured minimum power level still applies. Ruma gives the creator and additional creators infinite power in room version 12.

Blocked users cannot use grants or admin privileges. Commands that change access or expose operator information require a verified sender device. Ordinary chat accepts unverified devices by default. Strict mode requires cross-signed inbound devices and limits outbound key sharing to cross-signed devices. Operator commands still require a trusted identity.

### Delivery

Addressed messages in a room run in order once decrypted. Commands bypass the turn queue. A bounded pool retries missing keys separately. A third active member suspends DM access until the original pair is alone again. A listed room still accepts requests under its room policy. Consecutive messages by one payer in a bot thread wait for three seconds of quiet, up to fifteen seconds. History includes other users' messages and edits only up to the payer's event. SlopBot uses the final version of its own streamed replies. The bot checks access again before generation and delivery.

A long answer starts a native thread on the question. Replies in existing threads stay there. The first streamed event waits until the thread destination is known. Subsequent updates replace that event. The SDK retries rate-limited sends using the server's delay. Typing lasts thirty seconds and refreshes every fifteen seconds. Public read receipts default to off.

The plain body accompanies Markdown rendered with a fixed set of HTML elements. Only HTTP and HTTPS links get an href. Raw HTML stays text. The adapter measures serialized message content, including replacement copies, and reserves space for encryption and event metadata.

## Context

The model sees the selected reply chain or thread. SlopBot labels each person's text with the author and time. Messages from unapproved users, other bots, and webhooks appear as labelled text only. SlopBot skips their attachments and never uses their links to authorize Exa `web_fetch`. On Matrix, notices and messages marked as automated count as bot messages. Matrix device verification still applies.

SlopBot excludes blocked authors' text, attachments, and links. A block invalidates cached replies that include the author, even if they only contributed text.

Images must be PNG, JPEG, GIF, or WebP, at most 5 MiB each and 8,000 pixels on either axis, with at most 32 million pixels in total. The configured count and context budgets apply to the chain. Other attachments contribute metadata only. Exa can fetch URLs from authorized human text and search results. Generated labels and attachment names do not grant fetch permission.

Matrix downloads media from the configured homeserver through the authenticated client v1 endpoint. The adapter enforces the byte limit while reading. The SDK decrypts encrypted attachments and checks their ciphertext hashes before the image parser runs.

Recent model turns stay in a bounded memory cache keyed by answer IDs and model settings. The Matrix key also includes the room and join boundary. A rejected replay can rebuild history from the platform. The system prompt and personality are independent of cached chat history.

## Commands

All authorized users can run `help` and `usage`. Admins can inspect `status`, `usage all`, `access`, and `pro`. They can grant or revoke access, block or unblock users, and change pro membership. The owner controls admins, personality, presence, and daily usage resets. A reset leaves the monthly total intact. Admin changes generate a best-effort owner DM.

## Caps

The ledger records provider charges in millionths of a US dollar. Anthropic costs use model prices and reported token counts. OpenCode and Neuralwatt return costs with their responses. Exa charges count toward the same request. The selected timezone sets daily and monthly boundaries.

With limits enabled, zero blocks spending. Calls already in progress can exceed a cap. A completed call without cost metadata uses reported token counts and an explicit model price when available. Only Anthropic has built-in prices. Otherwise the ledger records known charges, counts the missing component as zero, flags incomplete totals, and alerts the owner once per provider per day. A failed ledger write suspends new paid requests until the pending charges are written. Interrupted streams retain reported usage and known charges. Failed or truncated calls do not trigger missing-cost warnings. Disabling caps leaves accounting, cooldowns, per-user serialization, queue limits, and tool budgets in place.

## Storage

The Fluxer ledger accepts the existing SQLite schema at user version 4. Both instances keep access overrides and owner settings in their own ledger. Matrix stores account and device binding, a public key fingerprint, room boundaries, DM peers, thread roots, sync progress, and event claims in a separate state database.

The bot commits a unique event claim before paid work. The bot allows five minutes of clock skew and keeps claims for 30 days plus that margin. It prunes thread roots after 30 days of inactivity and ignores requests older than that window or the room’s join boundary. A crash can lose queued work or an unfinished answer. The bot does not automatically retry those turns after restart.

SlopBot disables the SDK event cache. The SDK protects private data in its SQLite stores with a passphrase. The ledger and Matrix state database do not use whole-file encryption. Protect the host volume and its backups. Matrix secret storage holds encrypted cross-signing secrets. Server-side room-key backup is a separate opt-in at initialization.
