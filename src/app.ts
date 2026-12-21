// SPDX-License-Identifier: AGPL-3.0-or-later
// The message flow: every check in plain code first, then (and only then) a Claude call.

import type { Access, AccessResult, Place } from "./access.js";
import { type BuildResult, buildChain, type ChainDeps, type ChainLimits, estimateTokens } from "./chain.js";
import { ClaudeError, type ClaudeRunner } from "./claude.js";
import {
	accessText,
	helpText,
	notices,
	OPERATOR_ONLY,
	personalityText,
	proText,
	statusText,
	usageAllText,
	usageText,
} from "./commands.js";
import { applyPersonality, type LoadedConfig, type Tier } from "./config.js";
import type { ExaError } from "./exa.js";
import type { Guards } from "./guards.js";
import { formatUsd, usd } from "./money.js";
import { MAX_PERSONALITY_CHARS } from "./prompt.js";
import { composeReply, formatAnswer, ReplyStreamer, ThreadedReply, untrustedInline } from "./render.js";
import type { NoticeIds, ReplayCache } from "./replay.js";
import type { Spend } from "./spend.js";
import type { Store } from "./store.js";
import {
	ADMIN_COMMANDS,
	type Command,
	detectTrigger,
	mentionsUser,
	type OwnerCommand,
	parseCommand,
	parseOwnerCommand,
	stripBotMentions,
} from "./triggers.js";
import {
	type CallCostMeta,
	type ChatMessage,
	type Clock,
	type ContentBlock,
	type FluxerClient,
	FluxerRequestError,
	type LimitCheck,
	type Logger,
	type MessageParam,
	type Micros,
	type ToolStatus,
	type TurnResult,
	type Usage,
} from "./types.js";

export interface AppDeps {
	loaded: LoadedConfig;
	fluxer: FluxerClient;
	runner: ClaudeRunner;
	store: Store;
	spend: Spend;
	replay: ReplayCache;
	notices: NoticeIds;
	access: Access;
	guards: Guards;
	log: Logger;
	clock: Clock;
	version: string;
	startedAt: number;
	/** Quiet time in a Clanker thread before it answers; each new message from the same user restarts it (default 3,000 ms). */
	threadDebounceMs?: number;
	/** Maximum time a Clanker-thread burst waits before firing even if the user keeps typing (default 5x debounce). */
	threadMaxWaitMs?: number;
}

/** What the bot knows about a thread: the message it started from (or its first message), and whose it is. */
interface ThreadInfo {
	starter: ChatMessage | null;
	/** Started by Clanker or on one of its messages: every message from an allowed user there is addressed to the bot. */
	botThread: boolean;
}

/** One user's pending burst in a Clanker thread, with its own immutable access snapshot. */
interface ThreadRequest {
	/** The latest message from this user in the burst: they trigger, pay, and get any limit notice. */
	payer: ChatMessage;
	who: AccessResult;
	place: Place;
	/** Clock time when this burst started waiting, used to cap debounce starvation. */
	firstAt: number;
	/** Transient concurrency retries (busy_user, queue_full, timeout). */
	retries: number;
}

/** A Clanker thread's pending turns: bursts are isolated per payer and run FIFO. */
interface ThreadBatch {
	timer: ReturnType<typeof setTimeout> | null;
	running: boolean;
	queue: ThreadRequest[];
	/** Bot answers posted for earlier turns in this active batch, to avoid re-answering them for later queued turns. */
	insertedAnswers: Array<{ afterMsgId: string; botMsgIds: string[] }>;
}

interface AnswerOutcome {
	botIds: string[];
	refusedBySpend: boolean;
}

interface AnswerOptions {
	/** Who pays and gets limit notices, if not the trigger's author (thread batches). */
	payer?: ChatMessage;
	/** Parents for the chain (thread conversations, which have no replies). */
	parents?: ReadonlyMap<string, ChatMessage | null>;
	/** Answer in the trigger's thread, without replies. */
	inThread?: boolean;
}

type Streamer = ReplyStreamer | ThreadedReply;

const MAX_THREAD_INFO = 1000;
const MAX_THREAD_QUEUE = 20;
const MAX_THREAD_RETRIES = 3;

/** Settings key of the personality set with the `personality set` command. */
export const PERSONALITY_KEY = "personality";

/** Settings key of the custom status set with `presence set` ("" = none). */
export const PRESENCE_KEY = "presence";

/** The custom status in use: one set with `presence`, or the config's. Null = none. */
export function customStatus(stored: string | null, configured: string): string | null {
	if (stored !== null) return stored || null;
	return configured || null;
}

const MAX_PRESENCE_CHARS = 128;

const FAILURE_ALERT_AFTER = 3;
/** Owner alerts about leaving unlisted communities, per hour. Anyone can add a public bot. */
const LEAVE_ALERTS_PER_HOUR = 3;
/** Longest community name quoted in an owner alert. */
const GUILD_NAME_MAX = 60;

export class App {
	private readonly inflight = new Set<Promise<void>>();
	/** Communities being left, with the name for the owner alert once known. */
	private readonly leaving = new Map<string, string | null>();
	private leaveAlerts = { windowStart: 0, count: 0 };
	private consecutiveFailures = 0;
	/** Owner alerts sent for failures that last until the owner acts ("auth:<day>"); cleared on success. */
	private readonly alerted = new Set<string>();
	/** Models already alerted today for missing cost metadata and fallback prices (not cleared on answer success). */
	private readonly unpricedAlerted = new Set<string>();
	/** The owner has been told the ledger can't be written; cleared once a write works again. */
	private ledgerAlerted = false;
	private closed = false;
	private readonly threadInfos = new Map<string, ThreadInfo>();
	private readonly threadBatches = new Map<string, ThreadBatch>();

	constructor(private readonly d: AppDeps) {}

	private get config() {
		return this.d.loaded.config;
	}

	/** The tier a user's requests run in: pro if they're on the pro list, else standard. */
	private tierFor(userId: string, roles: readonly string[]): Tier {
		const { loaded, access } = this.d;
		return loaded.pro && access.isPro(userId, roles) ? loaded.pro : loaded;
	}

	/** Subscribes to Fluxer events. */
	attach(): void {
		const { fluxer, access, log } = this.d;
		fluxer.on("ready", ({ guildIds }) => {
			for (const id of guildIds) this.track(this.enforceGuild(id, null));
		});
		fluxer.on("guildCreate", (g) => this.track(this.enforceGuild(g.id, g.name)));
		fluxer.on("groupDmCreate", (g) => this.track(this.enforceGroupDm(g.channelId)));
		fluxer.on("memberUpdate", (e) => access.onMemberUpdate(e.guildId, e.userId, e.roles));
		fluxer.on("memberRemove", (e) => access.onMemberRemove(e.guildId, e.userId));
		fluxer.on("messageCreate", (msg) => this.track(this.handleMessage(msg)));
		fluxer.on("messageUpdate", ({ id }) => {
			this.d.replay.invalidate([id]);
			this.invalidateThreadStarter(id);
		});
		fluxer.on("messageDelete", ({ ids }) => {
			this.d.replay.invalidate(ids);
			for (const id of ids) this.invalidateThreadStarter(id);
		});
		log.debug("app attached");
	}

	/** Waits for running work to finish, up to timeoutMs. New messages are ignored from now on. */
	async drain(timeoutMs: number): Promise<void> {
		this.closed = true;
		for (const batch of this.threadBatches.values()) if (batch.timer) clearTimeout(batch.timer);
		let timer: ReturnType<typeof setTimeout> | undefined;
		await Promise.race([
			Promise.allSettled([...this.inflight]),
			new Promise<void>((resolve) => {
				timer = setTimeout(resolve, timeoutMs);
			}),
		]);
		clearTimeout(timer);
	}

	private track(p: Promise<void>): void {
		this.inflight.add(p);
		void p.finally(() => this.inflight.delete(p));
	}

	// ------------------------------------------------------------ guilds

	/** Leaves communities that aren't in the config (if configured to), and tells the owner. */
	private async enforceGuild(guildId: string, name: string | null): Promise<void> {
		const { access, fluxer, log } = this.d;
		if (access.guildAllowed(guildId)) return;
		if (this.leaving.has(guildId)) {
			// READY lists only IDs; the GUILD_CREATE that follows brings the name for the alert.
			if (name) this.leaving.set(guildId, name);
			return;
		}
		if (!this.config.access.guilds_leave_unlisted) {
			log.warn("in a community that isn't listed; staying (guilds_leave_unlisted = false)", { guild: guildId });
			return;
		}
		this.leaving.set(guildId, name);
		try {
			await fluxer.leaveGuild(guildId);
			log.warn("left a community that isn't listed", { guild: guildId });
			if (!this.leaveAlertDue()) {
				log.warn("owner alert about leaving a community suppressed (rate limit)", { guild: guildId });
				return;
			}
			// The name is chosen by whoever added the bot: quote it as plain text, never as Markdown or a link.
			const known = this.leaving.get(guildId);
			const shown = known ? untrustedInline(known, GUILD_NAME_MAX) : "";
			await this.alertOwner(
				`I left a community that isn't in my config: ${shown ? `"${shown}" ` : ""}(${guildId}). Add it under [guilds] if you want me there, or if you didn't add me, turn off Public bot in the application settings.`,
			);
		} catch (err) {
			log.error("couldn't leave an unlisted community", { guild: guildId, err });
		} finally {
			this.leaving.delete(guildId);
		}
	}

	/** With group DMs turned off (dms.groups = false), leaves any group DM the bot is added to, and tells the owner. */
	private async enforceGroupDm(channelId: string): Promise<void> {
		const { fluxer, log } = this.d;
		if (this.config.dms.groups || this.leaving.has(channelId)) return;
		this.leaving.set(channelId, null);
		try {
			await fluxer.leaveGroupDm(channelId);
			log.warn("left a group DM (dms.groups = false)", { channel: channelId });
			if (this.leaveAlertDue()) {
				await this.alertOwner(
					`I left a group DM (${channelId}) because group DMs are turned off. Set dms.groups = true if you want me there.`,
				);
			}
		} catch (err) {
			log.error("couldn't leave a group DM", { channel: channelId, err });
		} finally {
			this.leaving.delete(channelId);
		}
	}

	/** At most LEAVE_ALERTS_PER_HOUR alerts an hour, so adding the bot over and over can't flood the owner. */
	private leaveAlertDue(): boolean {
		const now = this.d.clock.now();
		if (now - this.leaveAlerts.windowStart >= 3_600_000) this.leaveAlerts = { windowStart: now, count: 0 };
		if (this.leaveAlerts.count >= LEAVE_ALERTS_PER_HOUR) return false;
		this.leaveAlerts.count++;
		return true;
	}

	// ------------------------------------------------------------ messages

	async handleMessage(msg: ChatMessage): Promise<void> {
		if (this.closed) return;
		const { fluxer, access, guards } = this.d;
		try {
			const bot = fluxer.botUser;
			if (!bot) return;
			// 1. Ignore bots, webhooks, ourselves and system messages.
			if (msg.author.bot || msg.webhookId || msg.author.id === bot.id || !msg.isUserMessage) return;
			// 2. Where.
			const place = access.place(msg);
			if (!place) {
				if (msg.isGroupDm) await this.enforceGroupDm(msg.channelId);
				return;
			}
			// 3. Trigger (for threads, authorize first so unapproved users never trigger thread metadata REST calls).
			// The bot's own roles (like the one Fluxer creates on install) count as mentions of the bot.
			const botRoles = msg.guildId ? fluxer.botRoles(msg.guildId) : [];
			let who: AccessResult | null = null;
			let thread: ThreadInfo | null = null;
			if (msg.isThread) {
				who = await access.check(msg);
				if (!who.allowed) return;
				thread = await this.threadInfo(msg.channelId);
				if (thread.botThread) {
					await this.onBotThreadMessage(msg, who, place, botRoles);
					return;
				}
			}
			const trigger = detectTrigger(msg, bot.id, botRoles);
			if (!trigger) return;
			// A reply to a command reply or notice is talk between people, unless it mentions the bot.
			if (
				trigger === "reply" &&
				msg.referenced &&
				this.d.notices.has(msg.referenced.id) &&
				!mentionsUser(msg, bot.id, botRoles)
			)
				return;
			// 4. Who. Unapproved users are ignored silently.
			who ??= await access.check(msg);
			if (!who.allowed) return;

			const log = this.d.log.child({
				message: msg.id,
				user: msg.author.id,
				guild: msg.guildId,
				channel: msg.channelId,
			});
			log.info("triggered", { reason: who.reason });

			// 6a. Cooldown (applies to commands too).
			if (!guards.checkCooldown(msg.author.id)) {
				if (guards.slowReactionDue(msg.author.id)) await this.react(msg, "🐢", log);
				return;
			}

			// 5. Commands are answered from code. The owner's and admins' commands first.
			if (access.isOwner(msg.author.id) || access.isAdmin(msg.author.id)) {
				const owner = parseOwnerCommand(msg, bot.id, botRoles);
				if (owner) {
					this.d.notices.add(msg.id);
					await this.ownerCommand(owner, msg, log);
					return;
				}
			}
			const cmd = parseCommand(msg, bot.id, botRoles);
			if (cmd) {
				this.d.notices.add(msg.id);
				await this.command(cmd, msg, who, log);
				return;
			}

			// 6b. One request per user, and the global concurrency limit.
			const slot = await guards.enter(msg.author.id);
			if (!slot.ok) {
				if (slot.reason === "busy_user") {
					if (guards.slowReactionDue(msg.author.id)) await this.react(msg, "🐢", log);
				} else if (guards.busyNoticeDue(msg.channelId)) {
					await this.notice(msg, notices.busy(), log);
				}
				return;
			}
			try {
				// Shutting down while this waited in the queue: don't start a paid call that would be cut off.
				if (this.closed) return;
				// Re-check access after waiting in the queue in case the user was blocked or had a role revoked.
				const freshWho = await access.check({ ...msg, memberRoles: null });
				if (!freshWho.allowed) return;
				// In another thread there are no replies: the context is the message and the thread's first one.
				const parents = new Map<string, ChatMessage | null>();
				if (thread) {
					const starter = thread.starter && thread.starter.id !== msg.id ? thread.starter : null;
					parents.set(msg.id, starter);
					if (starter) parents.set(starter.id, null);
				}
				await this.answer(
					msg,
					{ ...freshWho, roles: [...freshWho.roles] },
					place,
					log,
					thread ? { parents, inThread: true } : {},
				);
			} finally {
				slot.release();
			}
		} catch (err) {
			this.d.log.error("message handling failed", { message: msg.id, err });
		}
	}

	private async answer(
		msg: ChatMessage,
		who: AccessResult,
		place: Place,
		log: Logger,
		opts: AnswerOptions = {},
	): Promise<AnswerOutcome> {
		const { spend, runner, replay } = this.d;
		const payer = opts.payer ?? msg;
		const userId = payer.author.id;
		const roles = [...who.roles];
		// Whoever pays picks the tier: model, budgets, daily cap.
		const tier = this.tierFor(userId, roles);
		const pro = tier.name === "pro";
		if (pro) log.info("pro tier", { model: tier.config.model.name });

		// 8. Spend: the user and the month must both be under their caps. Actual costs are recorded per call.
		const limit = spend.check(userId, roles, pro);
		if (!limit.ok) {
			await this.limitNotice(payer, limit, place, log);
			return { botIds: [], refusedBySpend: true };
		}
		let outputTokens = 0;
		/** Calls the API accepted (it sent usage), so their request prefix was valid. */
		let accepted = 0;

		const streamer = this.streamerFor(msg, place, log, opts);
		streamer.start();

		const hooks = {
			progress: {
				onText: (text: string) => streamer.update(text),
				onToolStatus: (status: ToolStatus | null) => streamer.status(status),
			},
			canSpend: (pendingCost?: Micros) => spend.check(userId, roles, pro, pendingCost).ok,
			onCallEnd: (usage: Usage | null, model: string, meta?: CallCostMeta) => {
				// Never throws into the runner: the answer is already paid for and should still be posted.
				try {
					if (usage) {
						accepted++;
						outputTokens += meta?.opencode?.tokens?.output ?? usage.output_tokens;
						const rec = spend.record(userId, msg.guildId, model, usage, pro, meta);
						log.info("call cost", { cost: rec.cost, month: rec.month });
						this.ledgerHealth(rec.recorded);
						if (rec.unpriced) void this.unpricedAlert(model);
						for (const pct of rec.alerts) void this.monthlyAlert(pct, rec.month);
					}
				} catch (err) {
					log.error("couldn't record a call's cost", { err });
				}
			},
			onWebToolError: (err: ExaError) => {
				void this.recordWebFailure(err);
			},
		};

		try {
			// 7. The reply chain.
			let builtAt = this.d.clock.now();
			let built = await buildChain(msg, this.chainDeps(tier), this.chainLimits(tier), { parents: opts.parents });
			if (!built.ok) {
				await this.finishNotice(
					streamer,
					notices.tooLong(tier.config.context.max_messages, tier.config.context.max_chain_tokens),
				);
				log.info("chain too long", { messages: built.count, tokens: built.tokens });
				return { botIds: [], refusedBySpend: false };
			}
			log.info("chain built", { mode: built.mode, messages: built.count, tokens: built.tokens });

			// 9. Model call.
			let result: TurnResult;
			try {
				result = await runner.run(built.messages, hooks, tier, { sessionId: built.sessionId });
			} catch (err) {
				// Only a rejection of the first call can be about the replayed prefix: once a call was
				// accepted, the same prefix was fine.
				const prefixRejected =
					err instanceof ClaudeError &&
					built.mode === "replay" &&
					accepted === 0 &&
					(err.kind === "thinking_mismatch" || (err.kind === "invalid_request" && err.status === 400));
				if (!prefixRejected) throw err;
				// Replay is append-only by design, so this is a bug; recover by rebuilding from Fluxer text,
				// and drop the stored turn so later replies don't send it again.
				log.warn("replayed chain rejected; rebuilding the chain from text", {
					provider: err.provider,
					kind: err.kind,
					status: err.status,
					requestId: err.requestId,
				});
				log.debug("replayed chain rejection detail", { err });
				if (built.anchorId) replay.delete(built.anchorId);
				builtAt = this.d.clock.now();
				built = await buildChain(msg, this.chainDeps(tier), this.chainLimits(tier), {
					forceRebuild: true,
					parents: opts.parents,
				});
				if (!built.ok) {
					await this.finishNotice(
						streamer,
						notices.tooLong(tier.config.context.max_messages, tier.config.context.max_chain_tokens),
					);
					return { botIds: [], refusedBySpend: false };
				}
				result = await runner.run(built.messages, hooks, tier, { sessionId: built.sessionId });
			}

			// 10. Post the reply.
			const answer = this.finalText(result, built.messages);
			const ids = await streamer.finish(answer.text);

			// Keep the exact turn for follow-ups (only complete answers that can be replayed as sent).
			if (result.stop === "end_turn" && answer.hasText && result.replayable !== false) {
				replay.set(ids, {
					fingerprint: tier.fingerprint,
					messages: withoutCacheMarkers(built.messages),
					assistant: result.pieces,
					...(result.history ? { history: withoutCacheMarkers(result.history) } : {}),
					sessionId: built.sessionId,
					tokens: built.tokens + replayedTurnTokens(result.pieces, outputTokens, result.history),
					count: built.count + ids.length,
					sourceIds: built.sourceIds,
					createdAt: built.replayCreatedAt ?? this.d.clock.now(),
					builtAt,
				});
			}
			this.consecutiveFailures = 0;
			this.alerted.clear();
			log.info("answered", { stop: result.stop, parts: ids.length });
			return { botIds: ids, refusedBySpend: false };
		} catch (err) {
			if (err instanceof ClaudeError) {
				log.error("answer failed", {
					provider: err.provider,
					kind: err.kind,
					status: err.status,
					requestId: err.requestId,
				});
				log.debug("answer failure detail", { err });
			} else {
				log.error("answer failed", { err });
			}
			// Only blame the model provider when the model call failed (not, say, fetching the chain from Fluxer).
			await this.finishNotice(
				streamer,
				err instanceof ClaudeError ? notices.unavailable(err.provider) : notices.failed(),
			);
			await this.recordFailure(err);
			return { botIds: [], refusedBySpend: false };
		} finally {
			streamer.stop();
		}
	}

	/** The text to post for a finished turn. */
	private finalText(result: TurnResult, history: MessageParam[]): { text: string; hasText: boolean } {
		if (result.stop === "refusal") return { text: notices.refusal(), hasText: false };
		const { text, sources } = formatAnswer(result.content as ContentBlock[], history, result.webSources);
		const notes: string[] = [];
		if (result.stop === "max_tokens") notes.push(notices.cutOff());
		if (result.stop === "pause_limit") notes.push(notices.pauseLimit());
		if (result.stop === "spend_limit") notes.push(notices.spendLimit());
		if (result.stop === "unexpected") notes.push(notices.unfinished());
		const hasText = text.trim().length > 0;
		if (!hasText) return { text: notes.length > 0 ? notes.join("\n\n") : notices.empty(), hasText };
		return { text: composeReply(text, sources, notes), hasText };
	}

	/**
	 * Where the answer goes: into the thread without replies; in a community channel through
	 * ThreadedReply, which moves long answers to a thread; otherwise a reply to the trigger.
	 */
	private streamerFor(msg: ChatMessage, place: Place, log: Logger, opts: AnswerOptions): Streamer {
		const base = { fluxer: this.d.fluxer, channelId: msg.channelId, log, clock: this.d.clock };
		if (opts.inThread || msg.isThread) return new ReplyStreamer({ ...base, replyTo: null, pingReplied: false });
		const limit = this.config.replies.thread_after_chars;
		if (place.kind === "guild" && limit > 0) {
			return new ThreadedReply({
				...base,
				replyTo: msg.id,
				pingReplied: true,
				threadAfterChars: limit,
				threadName: threadName(msg, this.d.fluxer.botUser?.id ?? ""),
			});
		}
		return new ReplyStreamer({ ...base, replyTo: msg.id, pingReplied: place.kind !== "dm" });
	}

	// ------------------------------------------------------------ threads

	/** The thread's starting message and whether it's a Clanker thread; cached (neither changes). */
	private async threadInfo(threadId: string): Promise<ThreadInfo> {
		const known = this.threadInfos.get(threadId);
		if (known) return known;
		const { fluxer } = this.d;
		const parent = fluxer.parentChannel(threadId);
		// A thread started from a message has that message's ID; otherwise use its first message.
		let starter = parent ? await fluxer.fetchMessage(parent, threadId) : null;
		if (!starter) starter = (await fluxer.firstMessages(threadId, 1)).find((m) => m.isUserMessage) ?? null;
		const botId = fluxer.botUser?.id;
		const botThread = fluxer.threadOwner(threadId) === botId || (starter !== null && starter.author.id === botId);
		const info: ThreadInfo = { starter, botThread };
		if (this.threadInfos.size >= MAX_THREAD_INFO) {
			const oldest = this.threadInfos.keys().next().value;
			if (oldest !== undefined) this.threadInfos.delete(oldest);
		}
		this.threadInfos.set(threadId, info);
		return info;
	}

	private invalidateThreadStarter(messageId: string): void {
		for (const [threadId, info] of this.threadInfos) {
			if (info.starter?.id === messageId) this.threadInfos.delete(threadId);
		}
	}

	/**
	 * A message in a Clanker thread. Commands obey cooldown and are answered at once. Otherwise
	 * bursts from the same allowed user are batched until quiet (up to threadMaxWaitMs), while
	 * different users get separate queued turns so allowances and tiers stay isolated.
	 */
	private async onBotThreadMessage(
		msg: ChatMessage,
		who: AccessResult,
		place: Place,
		botRoles: readonly string[],
	): Promise<void> {
		const { access, fluxer, guards } = this.d;
		const bot = fluxer.botUser;
		if (!bot) return;
		const log = this.d.log.child({ message: msg.id, user: msg.author.id, guild: msg.guildId, channel: msg.channelId });
		const ownerCmd =
			access.isOwner(msg.author.id) || access.isAdmin(msg.author.id) ? parseOwnerCommand(msg, bot.id, botRoles) : null;
		const userCmd = ownerCmd ? null : parseCommand(msg, bot.id, botRoles);
		if (ownerCmd || userCmd) {
			if (!guards.checkCooldown(msg.author.id)) {
				if (guards.slowReactionDue(msg.author.id)) await this.react(msg, "🐢", log);
				return;
			}
			this.d.notices.add(msg.id);
			if (ownerCmd) await this.ownerCommand(ownerCmd, msg, log);
			else if (userCmd) await this.command(userCmd, msg, who, log);
			return;
		}

		const threadId = msg.channelId;
		const whoSnap: AccessResult = { ...who, roles: [...who.roles] };
		let batch = this.threadBatches.get(threadId);
		if (!batch) {
			batch = { timer: null, running: false, queue: [], insertedAnswers: [] };
			this.threadBatches.set(threadId, batch);
		}
		const tail = batch.queue.at(-1);
		if (tail && tail.payer.author.id === msg.author.id && tail.retries === 0) {
			tail.payer = msg;
			tail.who = whoSnap;
			tail.place = place;
			log.info("thread message queued", { reason: who.reason });
			// Only extend the timer if this burst is at the head; another user's pending burst must not be starved.
			if (!batch.running && batch.queue.length === 1) this.scheduleThreadTimer(threadId, batch);
			return;
		}
		if (batch.queue.length >= MAX_THREAD_QUEUE) {
			log.warn("thread queue full; dropping message", { queue: batch.queue.length });
			if (guards.busyNoticeDue(threadId)) await this.notice(msg, notices.busy(), log);
			return;
		}
		batch.queue.push({ payer: msg, who: whoSnap, place, firstAt: this.d.clock.now(), retries: 0 });
		log.info("thread message queued", { reason: who.reason });
		if (!batch.running && !batch.timer) this.scheduleThreadTimer(threadId, batch);
	}

	private scheduleThreadTimer(threadId: string, batch: ThreadBatch, retryDelayMs?: number): void {
		if (batch.timer) clearTimeout(batch.timer);
		const head = batch.queue[0];
		if (!head) return;
		const debounceMs = this.d.threadDebounceMs ?? 3000;
		const maxWaitMs = this.d.threadMaxWaitMs ?? debounceMs * 5;
		let delay: number;
		if (retryDelayMs !== undefined) {
			delay = retryDelayMs;
		} else {
			const remainingMax = Math.max(0, maxWaitMs - (this.d.clock.now() - head.firstAt));
			delay = Math.min(debounceMs, remainingMax);
		}
		batch.timer = setTimeout(() => {
			batch.timer = null;
			this.fireThread(threadId, batch);
		}, delay);
	}

	private fireThread(threadId: string, batch: ThreadBatch): void {
		if (this.closed || batch.running) return;
		const req = batch.queue.shift();
		if (!req) {
			if (!batch.timer) this.threadBatches.delete(threadId);
			return;
		}
		batch.running = true;
		this.track(
			this.threadTurn(threadId, batch, req).finally(() => {
				batch.running = false;
				if (batch.queue.length > 0) {
					if (!batch.timer) this.scheduleThreadTimer(threadId, batch);
				} else if (!batch.timer) {
					this.threadBatches.delete(threadId);
				}
			}),
		);
	}

	/** Answers one user's burst in a Clanker thread, anchored strictly to their message as trigger and payer. */
	private async threadTurn(threadId: string, batch: ThreadBatch, req: ThreadRequest): Promise<void> {
		const { access, fluxer, guards } = this.d;
		const payer = req.payer;
		const log = this.d.log.child({ message: payer.id, user: payer.author.id, guild: payer.guildId, channel: threadId });
		try {
			// Re-check access and roles right before doing work (catches blocks, revokes, and member updates).
			const freshWho = await access.check({ ...payer, memberRoles: null });
			if (!freshWho.allowed) return;
			const who: AccessResult = { ...freshWho, roles: [...freshWho.roles] };

			if (req.retries === 0 && !guards.checkCooldown(payer.author.id)) {
				if (guards.slowReactionDue(payer.author.id)) await this.react(payer, "🐢", log);
				return;
			}

			const info = await this.threadInfo(threadId);
			const max = this.config.context.max_messages;
			const rawFetched = await fluxer.recentMessages(threadId, max + 1);
			const fetched = rawFetched.filter((m) => m.isUserMessage);
			const payerIdx = fetched.findIndex((m) => m.id === payer.id);
			if (payerIdx === -1) {
				if (rawFetched.length > max) {
					const chainTokens = this.tierFor(payer.author.id, who.roles).config.context.max_chain_tokens;
					await this.notice(payer, notices.tooLong(max, chainTokens), log);
				}
				return;
			}
			// Anchor strictly at the payer's message so later posts by other (or unapproved) users cannot hijack this turn.
			const scoped = insertBatchAnswers(fetched, fetched.slice(0, payerIdx + 1), batch.insertedAnswers);
			if (scoped.length > max || (rawFetched.length > max && payerIdx >= max)) {
				const chainTokens = this.tierFor(payer.author.id, who.roles).config.context.max_chain_tokens;
				await this.notice(payer, notices.tooLong(max, chainTokens), log);
				return;
			}
			// No replies in threads: each message follows the one before, the first follows the starter.
			const parents = new Map<string, ChatMessage | null>();
			scoped.forEach((m, i) => {
				parents.set(m.id, i === 0 ? (info.starter?.id === m.id ? null : info.starter) : (scoped[i - 1] ?? null));
			});
			const slot = await guards.enter(payer.author.id);
			if (!slot.ok) {
				if (req.retries < MAX_THREAD_RETRIES && !this.closed) {
					const retryMs = this.d.threadDebounceMs ?? 3000;
					batch.queue.push({ ...req, who, retries: req.retries + 1 });
					this.scheduleThreadTimer(threadId, batch, retryMs);
					return;
				}
				if (slot.reason === "busy_user") {
					if (guards.slowReactionDue(payer.author.id)) await this.react(payer, "🐢", log);
				} else if (guards.busyNoticeDue(threadId)) {
					await this.notice(payer, notices.busy(), log);
				}
				return;
			}
			try {
				if (this.closed) return;
				const stillAllowed = await access.check({ ...payer, memberRoles: null });
				if (!stillAllowed.allowed) return;
				const finalWho: AccessResult = { ...stillAllowed, roles: [...stillAllowed.roles] };
				log.info("thread turn", { messages: scoped.length });
				const outcome = await this.answer(payer, finalWho, req.place, log, { payer, parents, inThread: true });
				if (outcome.refusedBySpend) this.d.notices.add(payer.id);
				if (outcome.botIds.length > 0 && batch.queue.length > 0) {
					batch.insertedAnswers.push({ afterMsgId: payer.id, botMsgIds: outcome.botIds });
				}
			} finally {
				slot.release();
			}
		} catch (err) {
			log.error("thread turn failed", { err });
		}
	}

	private async finishNotice(streamer: Streamer, text: string): Promise<void> {
		try {
			const ids = await streamer.finish(text);
			for (const id of ids) this.d.notices.add(id);
		} catch (err) {
			this.d.log.warn("couldn't post a notice", { err });
		}
	}

	private chainDeps(tier: Tier): ChainDeps {
		const { fluxer, replay, notices: noticeIds, loaded, log } = this.d;
		const botId = fluxer.botUser?.id ?? "";
		return {
			fluxer,
			botId,
			replay,
			notices: noticeIds,
			fingerprint: tier.fingerprint,
			timezone: loaded.config.timezone,
			log,
			canSeeChannel: (guildId, channelId) => {
				const channels = this.config.guilds[guildId]?.channels;
				if (!channels || channels.length === 0) return true;
				const parent = fluxer.parentChannel(channelId);
				return channels.includes(channelId) || (parent !== undefined && channels.includes(parent));
			},
		};
	}

	private chainLimits(tier: Tier): ChainLimits {
		const c = tier.config.context;
		return { maxMessages: c.max_messages, maxChainTokens: c.max_chain_tokens, maxImages: c.max_images };
	}

	// ------------------------------------------------------------ notices and commands

	/** Limit reached: the full notice once per period, then only a ⏳ reaction. */
	private async limitNotice(
		msg: ChatMessage,
		res: Extract<LimitCheck, { ok: false }>,
		place: Place,
		log: Logger,
	): Promise<void> {
		const { spend, fluxer } = this.d;
		log.info("limit reached", { limit: res.limit });
		if (!spend.noticeDue(res.limit, msg.author.id)) {
			await this.react(msg, "⏳", log);
			return;
		}
		const viaDm = this.config.limits.notice === "dm" && place.kind !== "dm";
		if (viaDm) {
			await this.react(msg, "⏳", log);
			try {
				const channel = await fluxer.openDm(msg.author.id);
				const sent = await fluxer.sendMessage(channel, {
					content: spend.limitNotice(res.limit, res.cap, res.resetAt, ""),
					suppressEmbeds: true,
				});
				this.d.notices.add(sent.id);
				return;
			} catch (err) {
				// The user may block DMs from bots; the notice goes out once per period either way.
				log.warn("couldn't DM a limit notice; replying in the channel", { err });
			}
		}
		const mention = place.kind !== "dm" ? `<@${msg.author.id}>` : "";
		await this.notice(msg, spend.limitNotice(res.limit, res.cap, res.resetAt, mention), log);
	}

	private async command(cmd: Command, msg: ChatMessage, who: AccessResult, log: Logger): Promise<void> {
		const { spend, store, fluxer, guards, replay, access, clock } = this.d;
		const config = this.config;
		log.info("command", { command: cmd });
		const tier = this.tierFor(msg.author.id, who.roles);
		const pro = tier.name === "pro";
		let text: string;
		switch (cmd) {
			case "help":
				text = helpText({
					botName: fluxer.botUser?.globalName ?? fluxer.botUser?.username ?? "Clanker",
					provider: tier.config.model.provider,
					model: tier.config.model.name,
					effort: tier.config.model.effort,
					dailyCap: spend.userCap(msg.author.id, who.roles, pro),
					monthlyCap: spend.monthlyCap,
					sourceUrl: config.source_url,
					webSearch: config.tools.web_search.enabled,
					webFetch: config.tools.web_fetch.enabled,
					webProvider: config.tools.provider,
					// DMs are for the owner, admins and users allowed by ID, not for roles.
					dms: config.dms.enabled && (who.reason === "owner" || who.reason === "admin" || who.reason === "user"),
					pro,
					owner: access.isOwner(msg.author.id),
					admin: access.isAdmin(msg.author.id),
				});
				break;
			case "usage": {
				const u = spend.usage(msg.author.id);
				const p = spend.periods();
				text = usageText({
					today: u.today,
					dailyCap: spend.userCap(msg.author.id, who.roles, pro),
					month: spend.monthTotal(),
					monthlyCap: spend.monthlyCap,
					now: clock.now(),
					dayResetAt: p.dayResetAt,
					monthResetAt: p.monthResetAt,
					timezone: config.timezone,
				});
				break;
			}
			case "usage all":
			case "status": {
				if (!access.isOwner(msg.author.id) && !access.isAdmin(msg.author.id)) {
					text = OPERATOR_ONLY;
					break;
				}
				const p = spend.periods();
				if (cmd === "usage all") {
					text = usageAllText({
						rows: store.perUser(p.day, p.month),
						month: spend.monthTotal(),
						monthlyCap: spend.monthlyCap,
					});
				} else {
					text = statusText({
						version: this.d.version,
						uptimeMs: clock.now() - this.d.startedAt,
						connection: fluxer.connectionState,
						provider: config.model.provider,
						model: config.model.name,
						effort: config.model.effort,
						pro: this.d.loaded.pro
							? {
									provider: this.d.loaded.pro.config.model.provider,
									model: this.d.loaded.pro.config.model.name,
									effort: this.d.loaded.pro.config.model.effort,
								}
							: null,
						webProvider: config.tools.provider,
						guilds: Object.keys(config.guilds).map((id) => {
							const raw = fluxer.guild(id)?.name;
							const clean = raw ? untrustedInline(raw, GUILD_NAME_MAX) : "";
							return { id, name: clean || null };
						}),
						today: store.dayStats(p.day),
						month: spend.monthTotal(),
						monthlyCap: spend.monthlyCap,
						replayEntries: replay.size,
						active: guards.active,
						queued: guards.queued,
					});
				}
				break;
			}
		}
		await this.notice(msg, text, log);
	}

	/**
	 * Owner and admin commands: personality, access grants, revokes and blocks, the pro tier, admins,
	 * daily usage resets. Admins get ADMIN_COMMANDS, never against the owner or another admin, and the
	 * owner gets a DM about each change they make.
	 */
	private async ownerCommand(cmd: OwnerCommand, msg: ChatMessage, log: Logger): Promise<void> {
		const { loaded, store, access, spend } = this.d;
		const asAdmin = !access.isOwner(msg.author.id);
		log.info(asAdmin ? "admin command" : "owner command", { command: cmd.kind });
		if (asAdmin) {
			const target = "id" in cmd && (!("target" in cmd) || cmd.target === "user") ? cmd.id : null;
			const refusal = !ADMIN_COMMANDS.has(cmd.kind)
				? "Only the owner can do that."
				: target && (access.isOwner(target) || access.isAdmin(target))
					? "Only the owner can change the owner's or an admin's access."
					: null;
			if (refusal) {
				await this.notice(msg, refusal, log);
				return;
			}
		}
		let text: string;
		/** Set when the command changed something, for the owner's DM about an admin's change. */
		let changed = false;
		try {
			switch (cmd.kind) {
				case "personality-show":
					text = personalityText(loaded.personality, store.getSetting(PERSONALITY_KEY) === null);
					break;
				case "personality-set":
					if (cmd.text.length > MAX_PERSONALITY_CHARS) {
						text = `That's ${cmd.text.length} characters; the limit is ${MAX_PERSONALITY_CHARS}.`;
						break;
					}
					store.setSetting(PERSONALITY_KEY, cmd.text, this.d.clock.now());
					applyPersonality(loaded, cmd.text);
					text = `Personality updated. It applies from the next answer.\n\n${personalityText(loaded.personality, false)}`;
					break;
				case "personality-reset":
					store.setSetting(PERSONALITY_KEY, null);
					applyPersonality(loaded, null);
					text = `Personality reset to the default.\n\n${personalityText(loaded.personality, true)}`;
					break;
				case "presence-show": {
					const current = customStatus(store.getSetting(PRESENCE_KEY), this.config.presence.custom_status);
					const source = store.getSetting(PRESENCE_KEY) === null ? "from the config" : "set with `presence set`";
					text = current ? `Status message (${source}): ${current}` : `No status message (${source}).`;
					break;
				}
				case "presence-set":
				case "presence-clear":
				case "presence-reset": {
					if (cmd.kind === "presence-set" && cmd.text.length > MAX_PRESENCE_CHARS) {
						text = `That's ${cmd.text.length} characters; the limit is ${MAX_PRESENCE_CHARS}.`;
						break;
					}
					const stored = cmd.kind === "presence-set" ? cmd.text : cmd.kind === "presence-clear" ? "" : null;
					store.setSetting(PRESENCE_KEY, stored, this.d.clock.now());
					const shown = customStatus(stored, this.config.presence.custom_status);
					await this.d.fluxer.setPresence(this.config.presence.status, shown);
					text =
						cmd.kind === "presence-reset"
							? `Status message reset to the config's: ${shown ?? "none"}.`
							: shown
								? `Status message set: ${shown}`
								: "Status message removed.";
					break;
				}
				case "reset": {
					const before = spend.resetDaily(cmd.userId);
					text = `Reset <@${cmd.userId}>'s usage for today (was ${formatUsd(before)}). The monthly total still counts it.`;
					break;
				}
				case "grant":
				case "revoke": {
					if (cmd.target === "user" && access.isOwner(cmd.id)) {
						text = "The owner always has access.";
						break;
					}
					// A community's @everyone role has the community's ID.
					const target = cmd.target === "role" && access.guildAllowed(cmd.id) ? "community" : cmd.target;
					if (target === "community") {
						if (!access.guildAllowed(cmd.id)) {
							text = "I don't serve that community. List it under `[guilds]` in the config first.";
							break;
						}
						access[cmd.kind]("community", cmd.id);
						changed = true;
						const name = this.communityName(cmd.id);
						text =
							cmd.kind === "grant"
								? `Everyone in ${name} can use me now there. DMs still need \`grant user\`.`
								: `${name} no longer gives access to all its members. Members may still have access through a role or as a listed user.`;
						break;
					}
					const who = target === "user" ? `<@${cmd.id}>` : `<@&${cmd.id}>`;
					if (target === "user" && cmd.kind === "grant" && access.isBlocked(cmd.id)) {
						text = `${who} is blocked. Unblock them first with \`unblock user\`.`;
						break;
					}
					access[cmd.kind](target, cmd.id);
					changed = true;
					text =
						cmd.kind === "grant"
							? target === "user"
								? `${who} can use me now.`
								: `Members with ${who} can use me now, in the communities I serve.`
							: target === "user"
								? `${who} no longer has access by ID. They may still have it through a role or community; \`block user\` stops that.`
								: `${who} no longer gives access. Members may still have access through another role or as a listed user.`;
					break;
				}
				case "block": {
					const who = `<@${cmd.id}>`;
					if (access.isOwner(cmd.id)) text = "The owner can't be blocked.";
					else if (access.isAdmin(cmd.id)) text = `${who} is an admin. Remove them first with \`admin remove user\`.`;
					else if (access.isBlocked(cmd.id)) text = `${who} is already blocked.`;
					else {
						access.setBlocked(cmd.id, true);
						changed = true;
						text = `${who} is blocked: they can't use me, whatever their grants and roles.`;
					}
					break;
				}
				case "unblock": {
					const who = `<@${cmd.id}>`;
					if (access.blockedInConfig(cmd.id)) {
						text = `${who} is blocked in the config (\`access.blocked_users\`). Remove them there.`;
					} else if (!access.isBlocked(cmd.id)) text = `${who} isn't blocked.`;
					else {
						access.setBlocked(cmd.id, false);
						changed = true;
						text = `${who} is unblocked. They can use me again if a grant, role or community allows them.`;
					}
					break;
				}
				case "admin-add":
				case "admin-remove": {
					const who = `<@${cmd.id}>`;
					const adding = cmd.kind === "admin-add";
					if (access.isOwner(cmd.id)) text = "The owner already has every command.";
					else if (adding && access.isBlocked(cmd.id)) text = `${who} is blocked. Unblock them first.`;
					else if (adding === access.isAdmin(cmd.id)) text = `${who} ${adding ? "is already" : "isn't"} an admin.`;
					else {
						access.setAdmin(cmd.id, adding);
						text = adding
							? `${who} is an admin now: they can manage access, blocks and the pro tier, and use \`status\` and \`usage all\`. I'll DM you about each change they make.`
							: `${who} is no longer an admin.`;
					}
					break;
				}
				case "access":
					text = accessText(access.listing(), (id) => this.communityName(id), loaded.pro ? access.proListing() : null);
					break;
				case "pro":
					text = proText(access.proListing(), this.proSummary());
					break;
				case "pro-add":
				case "pro-remove": {
					if (!loaded.pro) {
						text = proText(access.proListing(), null);
						break;
					}
					const adding = cmd.kind === "pro-add";
					access.setPro(cmd.target, cmd.id, adding ? "add" : "remove");
					changed = true;
					const model = `\`${loaded.pro.config.model.name}\``;
					text =
						cmd.target === "user"
							? adding
								? `<@${cmd.id}> gets the pro tier now (${model}). They still need access to use me.`
								: `<@${cmd.id}> is off the pro tier, whatever their roles.`
							: adding
								? `Members with <@&${cmd.id}> get the pro tier now (${model}).`
								: `<@&${cmd.id}> no longer gives the pro tier. Members may still have it through another role or by ID.`;
					break;
				}
				case "usage-error":
					text = `Usage: ${cmd.usage}`;
					break;
			}
		} catch (err) {
			log.error("owner command failed", { command: cmd.kind, err });
			text = "That didn't work: I couldn't save the change. Check the logs.";
		}
		await this.notice(msg, text, log);
		if (asAdmin && changed) await this.alertOwner(`Admin <@${msg.author.id}> made a change: ${text}`);
	}

	/** The pro tier's model and default daily cap for `pro`, or null when it's off. */
	private proSummary(): { model: string; effort: string; dailyCap: Micros } | null {
		const pro = this.d.loaded.pro;
		if (!pro) return null;
		const dailyCap = usd(Math.max(this.config.limits.user_daily_usd, this.config.pro.user_daily_usd));
		return { model: pro.config.model.name, effort: pro.config.model.effort, dailyCap };
	}

	/** "Privacy Guides (1559249183368544256)", or just the ID while the community isn't loaded. */
	private communityName(guildId: string): string {
		const raw = this.d.fluxer.guild(guildId)?.name;
		const name = raw ? untrustedInline(raw, GUILD_NAME_MAX) : "";
		return name ? `${name} (${guildId})` : guildId;
	}

	/** Replies with a code-written message and remembers it as a notice (not chain context). */
	private async notice(msg: ChatMessage, content: string, log: Logger): Promise<void> {
		try {
			const sent = await this.d.fluxer.sendMessage(msg.channelId, {
				content,
				// Fluxer shows no replies in threads.
				replyTo: msg.isThread ? undefined : msg.id,
				pingReplied: false,
				suppressEmbeds: true,
			});
			this.d.notices.add(sent.id);
		} catch (err) {
			log.warn("couldn't send a notice", { err });
		}
	}

	private async react(msg: ChatMessage, emoji: string, log: Logger): Promise<void> {
		try {
			await this.d.fluxer.addReaction(msg.channelId, msg.id, emoji);
		} catch (err) {
			log.warn("couldn't add a reaction", { emoji, err });
		}
	}

	// ------------------------------------------------------------ owner alerts

	private async monthlyAlert(pct: 80 | 100, month: number): Promise<void> {
		const { spend } = this.d;
		const cap = spend.monthlyCap;
		await this.alertOwner(
			pct >= 100
				? `Monthly spend limit reached: ${formatUsd(month)} of ${formatUsd(cap)}. I won't answer anyone until next month.`
				: `Monthly spend is at ${Math.floor((month / cap) * 100)}%: ${formatUsd(month)} of ${formatUsd(cap)}.`,
		);
	}

	private async recordFailure(err: unknown): Promise<void> {
		this.consecutiveFailures++;
		const kind = err instanceof ClaudeError ? err.kind : null;
		if (err instanceof ClaudeError && (kind === "auth" || kind === "spend_limit")) {
			// These fail until the owner acts: one DM per incident (and day), not one per request.
			const key = `${err.provider}:${kind}:${this.d.spend.periods().day}`;
			if (this.alerted.has(key)) return;
			this.alerted.add(key); // before the await, so concurrent failures can't both alert
			await this.alertOwner(
				err.provider === "opencode-go"
					? kind === "auth"
						? "OpenCode Go rejected my API key or subscription. Check OPENCODE_API_KEY and your Go plan."
						: "OpenCode Go refused a request because of a usage limit or billing problem (5-hour, weekly, or monthly limit, or no credit left). Check the OpenCode Console."
					: err.provider === "opencode-zen"
						? kind === "auth"
							? "OpenCode Zen rejected my API key. Check OPENCODE_API_KEY."
							: "OpenCode Zen refused a request because of a spend limit or billing problem (budget limit or no credit left). Check the OpenCode Console."
						: err.provider === "neuralwatt"
							? kind === "auth"
								? "Neuralwatt rejected my API key. Check NEURALWATT_API_KEY."
								: "Neuralwatt refused a request because of a budget, allowance, or credit limit. Check the Neuralwatt dashboard."
							: kind === "auth"
								? "The Anthropic API rejected my API key. Check ANTHROPIC_API_KEY."
								: "The Anthropic API refused a request because of a spend limit or billing problem (workspace limit, usage tier cap, or no credit left). Check the Console.",
			);
			return;
		}
		if (this.consecutiveFailures === FAILURE_ALERT_AFTER) {
			await this.alertOwner(
				`My last ${FAILURE_ALERT_AFTER} answers failed (latest: ${failureLabel(err)}). I'll keep trying; check the logs.`,
			);
		}
	}

	/** Alerts the owner once per day when Exa rejects the API key or credits run out. */
	private async recordWebFailure(err: ExaError): Promise<void> {
		if (err.kind !== "auth" && err.kind !== "spend_limit") return;
		const key = `exa:${err.kind}:${this.d.spend.periods().day}`;
		if (this.alerted.has(key)) return;
		this.alerted.add(key);
		await this.alertOwner(
			err.kind === "auth"
				? "The Exa API rejected my API key. Check EXA_API_KEY."
				: "The Exa API refused a request because of a credit or spending limit. Check the Exa dashboard.",
		);
	}

	/** Tells the owner once when the spending ledger can't be written, and again only after it recovered. */
	private ledgerHealth(recorded: boolean): void {
		if (recorded) {
			this.ledgerAlerted = false;
			return;
		}
		if (this.ledgerAlerted) return;
		this.ledgerAlerted = true;
		void this.alertOwner(
			"I couldn't write to the spending ledger (disk full?). I'm counting spend in memory until it works again, but that is lost if I restart. Check the logs.",
		);
	}

	/** Alerts the owner once per day per model when neither provider cost metadata nor fallback prices exist. */
	private async unpricedAlert(model: string): Promise<void> {
		const key = `${model}:${this.d.spend.periods().day}`;
		if (this.unpricedAlerted.has(key)) return;
		if (this.unpricedAlerted.size >= 100) this.unpricedAlerted.clear();
		this.unpricedAlerted.add(key);
		await this.alertOwner(
			`A call to \`${model}\` had no provider cost metadata and no \`[prices."${model}"]\` fallback, so its model cost was recorded as $0. Add fallback prices if you need strict spending caps.`,
		);
	}

	/** DMs the owner. Failures are logged, never thrown (the owner may block bot DMs). */
	async alertOwner(text: string): Promise<void> {
		const { fluxer, log } = this.d;
		try {
			const channel = await fluxer.openDm(this.config.owner_id);
			const sent = await fluxer.sendMessage(channel, { content: text, suppressEmbeds: true });
			this.d.notices.add(sent.id);
			log.info("owner alerted");
		} catch (err) {
			log.warn("couldn't DM the owner", { err });
		}
	}
}

/**
 * Inserts bot answers posted for earlier turns in the same active thread batch right after the
 * message they answered, so later queued turns see them (and hit replay) without re-answering them.
 */
function insertBatchAnswers(
	fetched: readonly ChatMessage[],
	scoped: readonly ChatMessage[],
	inserted: ReadonlyArray<{ afterMsgId: string; botMsgIds: string[] }>,
): ChatMessage[] {
	if (inserted.length === 0) return [...scoped];
	const byId = new Map(fetched.map((m) => [m.id, m]));
	const present = new Set(scoped.map((m) => m.id));
	const afterMap = new Map<string, ChatMessage[]>();
	for (const item of inserted) {
		const msgs = item.botMsgIds
			.filter((id) => !present.has(id))
			.map((id) => byId.get(id))
			.filter((m): m is ChatMessage => m !== undefined);
		if (msgs.length > 0) afterMap.set(item.afterMsgId, [...(afterMap.get(item.afterMsgId) ?? []), ...msgs]);
	}
	if (afterMap.size === 0) return [...scoped];
	const out: ChatMessage[] = [];
	for (const m of scoped) {
		out.push(m);
		const extra = afterMap.get(m.id);
		if (extra) out.push(...extra);
	}
	return out;
}

/** Where a failed answer went wrong, for the owner alert. */
function failureLabel(err: unknown): string {
	if (err instanceof ClaudeError) {
		const who =
			err.provider === "opencode-go"
				? "OpenCode Go"
				: err.provider === "opencode-zen"
					? "OpenCode Zen"
					: err.provider === "neuralwatt"
						? "Neuralwatt"
						: "Claude";
		return `${who} ${err.kind}`;
	}
	if (err instanceof FluxerRequestError) return `Fluxer ${err.status ?? err.code ?? "network error"}`;
	return err instanceof Error ? err.name : "unknown error";
}

/**
 * Estimated size of a stored answer when it is replayed: its output tokens (text and hidden
 * thinking) plus the tool calls and results it carries, which come back as input next time.
 */
export function replayedTurnTokens(
	pieces: ContentBlock[][],
	outputTokens: number,
	history?: readonly MessageParam[],
): number {
	if (history) {
		const carried: unknown[] = [];
		for (const msg of history) {
			if (msg.role === "user") {
				carried.push(msg.content);
			} else if (typeof msg.content !== "string") {
				for (const b of msg.content) {
					if (b.type !== "text" && b.type !== "thinking" && b.type !== "redacted_thinking") carried.push(b);
				}
			}
		}
		return outputTokens + (carried.length > 0 ? estimateTokens(JSON.stringify(carried)) : 0);
	}
	const carried = pieces
		.flat()
		.filter((b) => b.type !== "text" && b.type !== "thinking" && b.type !== "redacted_thinking");
	return outputTokens + (carried.length > 0 ? estimateTokens(JSON.stringify(carried)) : 0);
}

/**
 * Copies messages without cache_control markers on content blocks. Stored turns must not
 * keep the per-request breakpoint, or markers would pile up past the limit of four.
 */
export function withoutCacheMarkers(messages: MessageParam[]): MessageParam[] {
	return messages.map((m) => {
		if (typeof m.content === "string") return m;
		if (!m.content.some((b) => "cache_control" in b && b.cache_control)) return m;
		return {
			...m,
			content: m.content.map((b) => {
				if (!("cache_control" in b) || !b.cache_control) return b;
				const { cache_control: _drop, ...rest } = b;
				return rest;
			}),
		} as MessageParam;
	});
}

export type { BuildResult };

/** A thread name from the question: its first line without bot mentions, at most 80 characters. */
export function threadName(msg: ChatMessage, botId: string): string {
	const line = stripBotMentions(msg.content, botId)
		.split("\n")
		.map((l) => l.trim())
		.find((l) => l !== "");
	if (!line) return "Clanker";
	return line.length > 80 ? `${line.slice(0, 79).trimEnd()}…` : line;
}
