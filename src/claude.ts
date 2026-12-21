// SPDX-License-Identifier: AGPL-3.0-or-later
// Talking to the model provider (Anthropic API, OpenCode Go, OpenCode Zen, or Neuralwatt): request
// parameters from the config, the SDK transport, error classification, and ClaudeRunner, which streams
// one answer (with pause_turn, Exa client web tools, and stray tool call continuations) and reports progress.

import Anthropic, {
	AnthropicError,
	APIConnectionError,
	APIConnectionTimeoutError,
	APIError,
	APIUserAbortError,
	type ClientOptions,
} from "@anthropic-ai/sdk";
import type { Config, LoadedConfig, Tier } from "./config.js";
import { ExaError, type WebTools } from "./exa.js";
import {
	type ApiMessage,
	type CallCostMeta,
	type ClaudeStream,
	type ClaudeTransport,
	type Clock,
	type ContentBlock,
	type ContentBlockParam,
	type Logger,
	type MessageCreateParams,
	type MessageParam,
	type Micros,
	type ModelProvider,
	type NeuralwattUsage,
	type OpenCodeUsage,
	type StreamEvent,
	type StreamRequestOptions,
	systemClock,
	type ToolStatus,
	type TurnProgress,
	type TurnResult,
	type TurnStop,
	type Usage,
	type WebSource,
} from "./types.js";

/** Fixed, so a stray ANTHROPIC_BASE_URL in the environment can't redirect requests. */
const ANTHROPIC_BASE_URL = "https://api.anthropic.com";
/** OpenCode Go's Anthropic Messages endpoint, which serves and translates all Go text models. */
const OPENCODE_GO_BASE_URL = "https://opencode.ai/inference/go/anthropic";
/** OpenCode Zen's Anthropic Messages endpoint, which serves and translates pay-as-you-go Console models. */
const OPENCODE_ZEN_BASE_URL = "https://opencode.ai/inference/anthropic";
/** Part of the 400 message when a replayed thinking block doesn't match its prefix. */
const THINKING_MISMATCH_TEXT = "bound to a different conversation";
/**
 * Starts of 400 messages that mean the account can't be charged: an org or workspace spend limit set
 * in the Console (documented, api/rate-limits), and prepaid credit used up (not in the docs; the text
 * the API has long returned).
 */
const ACCOUNT_LIMIT_PREFIXES = ["You have reached your specified", "Your credit balance is too low"];
/** `error.details.error_code` of the 429 when the usage tier's monthly spend cap is reached. */
const TIER_CAP_CODE = "enforced_spend_limit_reached";
/** Message of the error for a response that stopped before the message was complete. */
const ENDED_EARLY = "the response stream ended before the message was complete";

const DEFAULT_MAX_CONTINUATIONS = 3;
const DEFAULT_RETRY_DELAY_MS = 1_000;
/** Floor of the per-call deadline. */
const MIN_DEADLINE_MS = 180_000;
/** Time to first token, prefill and API overhead per call. */
const DEADLINE_BASE_MS = 60_000;
/** 50 output tokens a second: slow enough for Sonnet and Opus at high effort (thinking counts toward max_tokens). */
const DEADLINE_PER_TOKEN_MS = 20;
/** Per allowed web search or fetch. */
const DEADLINE_PER_TOOL_USE_MS = 10_000;
/** Cap on a multi-call turn deadline when 2x one call would otherwise exceed 30 minutes. */
const MAX_TURN_DEADLINE_MS = 30 * 60_000;

/** Overall time limit of one API call, scaled to how long a full-length answer can take. */
export function callDeadlineMs(config: Config): number {
	const { web_search: search, web_fetch: fetch } = config.tools;
	const toolUses = (search.enabled ? search.max_uses : 0) + (fetch.enabled ? fetch.max_uses : 0);
	return Math.max(
		MIN_DEADLINE_MS,
		DEADLINE_BASE_MS + config.model.max_tokens * DEADLINE_PER_TOKEN_MS + toolUses * DEADLINE_PER_TOOL_USE_MS,
	);
}

/** Overall time limit of an entire turn across all model continuations and web tool calls. */
export function turnDeadlineMs(config: Config): number {
	const oneCall = callDeadlineMs(config);
	return Math.max(oneCall, Math.min(oneCall * 2, MAX_TURN_DEADLINE_MS));
}

// ---------------------------------------------------------------- errors

export type ClaudeErrorKind =
	| "invalid_request"
	| "thinking_mismatch"
	/**
	 * The account can't be charged: a Console spend limit, the tier's monthly cap, no credit left, or a
	 * billing problem. Fails until the owner acts or the period resets.
	 */
	| "spend_limit"
	| "auth"
	| "rate_limited"
	| "overloaded"
	| "server"
	| "network"
	| "timeout"
	| "other";

/** A failed call to the model provider. `status` is the HTTP status, or null (stream errors, network, timeouts). */
export class ClaudeError extends Error {
	override name = "ClaudeError";
	/** Provider's request ID, for support requests and logs. */
	readonly requestId: string | null;
	/** Which model provider failed. */
	readonly provider: ModelProvider;

	constructor(
		message: string,
		readonly kind: ClaudeErrorKind,
		readonly status: number | null,
		opts: { cause?: unknown; requestId?: string | null; provider?: ModelProvider } = {},
	) {
		super(message, opts.cause === undefined ? undefined : { cause: opts.cause });
		this.requestId = opts.requestId ?? null;
		this.provider = opts.provider ?? "anthropic";
	}
}

interface ErrorBody {
	type: string | null;
	message: string | null;
	/** `error.details.error_code`, when present. */
	code: string | null;
}

const str = (v: unknown): string | null => (typeof v === "string" ? v : null);

/** The `{ type: "error", error: { type, message, details? } }` body of an API error, as far as it's present. */
function errorBody(body: unknown): ErrorBody {
	const inner = typeof body === "object" && body !== null ? (body as { error?: unknown }).error : undefined;
	if (typeof inner !== "object" || inner === null) return { type: null, message: null, code: null };
	const { type, message, details } = inner as { type?: unknown; message?: unknown; details?: unknown };
	const code =
		typeof details === "object" && details !== null ? (details as { error_code?: unknown }).error_code : null;
	return { type: str(type), message: str(message), code: str(code) };
}

function apiErrorKind(
	status: number | null,
	type: string | null,
	message: string,
	code: string | null,
): ClaudeErrorKind {
	if (type === "overloaded_error" || status === 529) return "overloaded";
	if (type === "billing_error" || status === 402 || code === TIER_CAP_CODE) return "spend_limit";
	if (type === "EntitlementError") {
		return /limit|quota|allowance|credit|billing|budget|spend/i.test(message) ? "spend_limit" : "auth";
	}
	if (status === 429 && (type === "UsageLimitError" || /usage limit|allowance|quota|budget|spend/i.test(message))) {
		return "spend_limit";
	}
	const invalid = status === 400 || (status === null && type === "invalid_request_error");
	if (invalid) {
		if (ACCOUNT_LIMIT_PREFIXES.some((prefix) => message.startsWith(prefix))) return "spend_limit";
		return message.includes(THINKING_MISMATCH_TEXT) ? "thinking_mismatch" : "invalid_request";
	}
	if (status === null) {
		// An error event in the middle of a stream: only the body type says what happened.
		if (type === "authentication_error" || type === "permission_error") return "auth";
		if (type === "rate_limit_error") return "rate_limited";
		return "server";
	}
	if (status === 401 || status === 403) return "auth";
	if (status === 429) return "rate_limited";
	if (status === 408) return "timeout";
	if (status >= 500) return "server";
	if (status === 404 || status === 413 || status === 422) return "invalid_request";
	return "other";
}

/** Maps anything thrown by the SDK (or a transport) to a ClaudeError. */
export function classifyError(err: unknown, provider: ModelProvider = "anthropic"): ClaudeError {
	if (err instanceof ClaudeError) return err;
	// Order matters: the abort and connection errors are APIError subclasses without a status.
	if (err instanceof APIUserAbortError) {
		return new ClaudeError("the request was aborted", "other", null, { cause: err, provider });
	}
	if (err instanceof APIConnectionTimeoutError) {
		return new ClaudeError("the API didn't respond in time", "timeout", null, { cause: err, provider });
	}
	if (err instanceof APIConnectionError) {
		return new ClaudeError(`can't reach the API: ${err.message}`, "network", null, { cause: err, provider });
	}
	if (err instanceof APIError) {
		const status = err.status ?? null;
		const body = errorBody(err.error);
		const message = body.message ?? err.message;
		const kind = apiErrorKind(status, err.type ?? body.type, message, body.code);
		return new ClaudeError(message, kind, status, { cause: err, requestId: err.requestID ?? null, provider });
	}
	if (err instanceof AnthropicError) {
		// The SDK wraps errors from reading the response body (a dropped connection, an event that
		// isn't JSON) with a cause.
		if (err.cause instanceof SyntaxError) {
			// V8's JSON.parse messages quote the input, which can be answer text: keep it out of logs.
			return new ClaudeError("the API sent an event that isn't valid JSON", "network", null, { cause: err, provider });
		}
		const kind = err.cause === undefined ? "other" : "network";
		return new ClaudeError(err.message, kind, null, { cause: err, provider });
	}
	const message = err instanceof Error ? err.message : String(err);
	return new ClaudeError(message, "other", null, { cause: err, provider });
}

/**
 * The SDK reports a body that ended early (before message_start or message_stop) as a bare
 * AnthropicError: not an APIError, and without a cause.
 */
function isBareSdkError(err: unknown): boolean {
	return err instanceof AnthropicError && !(err instanceof APIError) && err.cause === undefined;
}

/** Errors worth one more try: they happened mid-stream or on the wire, after the SDK's own retries. */
function isRetryable(err: ClaudeError): boolean {
	return err.status === null && (err.kind === "overloaded" || err.kind === "server" || err.kind === "network");
}

// ---------------------------------------------------------------- request parameters

type WebSearchTool = Anthropic.Messages.WebSearchTool20260318;
type WebFetchTool = Anthropic.Messages.WebFetchTool20260318;
type UserLocation = Anthropic.Messages.UserLocation;

/** Only the non-empty domain list (config validation rejects setting both). */
function domainFilter(t: { allowed_domains: string[]; blocked_domains: string[] }) {
	return {
		...(t.allowed_domains.length > 0 ? { allowed_domains: [...t.allowed_domains] } : {}),
		...(t.blocked_domains.length > 0 ? { blocked_domains: [...t.blocked_domains] } : {}),
	};
}

function userLocation(loc: Config["tools"]["web_search"]["user_location"]): UserLocation | null {
	if (!loc) return null;
	const fields = {
		...(loc.city ? { city: loc.city } : {}),
		...(loc.region ? { region: loc.region } : {}),
		...(loc.country ? { country: loc.country } : {}),
		...(loc.timezone ? { timezone: loc.timezone } : {}),
	};
	// The API wants at least one field.
	return Object.keys(fields).length > 0 ? { type: "approximate", ...fields } : null;
}

function webSearchTool(t: Config["tools"]["web_search"]): WebSearchTool {
	const location = userLocation(t.user_location);
	return {
		type: "web_search_20260318",
		name: "web_search",
		max_uses: t.max_uses,
		...domainFilter(t),
		...(location ? { user_location: location } : {}),
		// Direct calls only: no dynamic filtering through code execution, so no extra blocks or containers.
		allowed_callers: ["direct"],
	};
}

function webFetchTool(t: Config["tools"]["web_fetch"]): WebFetchTool {
	return {
		type: "web_fetch_20260318",
		name: "web_fetch",
		max_uses: t.max_uses,
		max_content_tokens: t.max_content_tokens,
		...domainFilter(t),
		...(t.citations ? { citations: { enabled: true } } : {}),
		allowed_callers: ["direct"],
	};
}

function exaWebSearchTool(): Anthropic.Messages.Tool {
	return {
		name: "web_search",
		description:
			"Search the web for up-to-date information. Returns numbered results with titles, URLs, and relevant snippets.",
		input_schema: {
			type: "object",
			properties: {
				query: { type: "string", description: "The search query." },
			},
			required: ["query"],
		},
	};
}

function exaWebFetchTool(): Anthropic.Messages.Tool {
	return {
		name: "web_fetch",
		description:
			"Fetch and read the text content of a web page by URL. Only URLs shared in the conversation or returned by web_search can be fetched.",
		input_schema: {
			type: "object",
			properties: {
				url: { type: "string", description: "The http:// or https:// URL to fetch." },
			},
			required: ["url"],
		},
	};
}

/**
 * The request body for one call. Built the same way every time (fixed key order) so the cached
 * prefix stays byte-identical across requests.
 */
export function buildParams(tier: Tier, messages: MessageParam[]): MessageCreateParams {
	const { config } = tier;
	const tools: Anthropic.Messages.ToolUnion[] = [];
	if (config.tools.provider === "exa") {
		if (config.tools.web_search.enabled) tools.push(exaWebSearchTool());
		if (config.tools.web_fetch.enabled) tools.push(exaWebFetchTool());
	} else {
		if (config.tools.web_search.enabled) tools.push(webSearchTool(config.tools.web_search));
		if (config.tools.web_fetch.enabled) tools.push(webFetchTool(config.tools.web_fetch));
	}

	return {
		model: config.model.name,
		max_tokens: config.model.max_tokens,
		thinking: { type: "adaptive", display: "omitted" },
		output_config: { effort: config.model.effort },
		system: [
			{
				type: "text",
				text: tier.systemPrompt,
				cache_control: { type: "ephemeral", ttl: config.cache.system_ttl },
			},
		],
		...(tools.length > 0 ? { tools } : {}),
		// Automatic caching: a 5-minute breakpoint on the last cacheable block.
		cache_control: { type: "ephemeral" },
		messages,
		stream: true,
	};
}

// ---------------------------------------------------------------- transport

export interface TransportOptions {
	/** Which provider this transport targets. Default "anthropic". */
	provider?: ModelProvider;
	/** Bot version for the User-Agent header (used by OpenCode Go). */
	version?: string;
	/** SDK retries before the response starts (408, 409, 429, 5xx, connection errors). Default 2. */
	maxRetries?: number;
	/** SDK timeout until response headers arrive, per attempt. Default 60 s. */
	timeoutMs?: number;
	/** Replaces the HTTP client (tests). */
	fetch?: (input: string | URL | Request, init?: RequestInit) => Promise<Response>;
	/** Receives the SDK's own warnings and errors. Without it they go to the console (message only). */
	log?: Logger;
}

type SdkLogger = NonNullable<ClientOptions["logger"]>;
type SdkLogLevel = keyof SdkLogger;

/**
 * The SDK's own log lines. Their extra arguments can hold raw stream data (an unparsable event with
 * message text in it), so those are only kept when the log level is debug.
 */
function sdkLogger(log: Logger | undefined): SdkLogger {
	const forward =
		(level: SdkLogLevel) =>
		(message: string, ...rest: unknown[]): void => {
			const msg = `anthropic sdk: ${message}`;
			if (!log) console[level](msg);
			else if (log.level === "debug" && rest.length > 0) log[level](msg, { details: rest });
			else log[level](msg);
		};
	return { error: forward("error"), warn: forward("warn"), info: forward("info"), debug: forward("debug") };
}

/** The real transport: the SDK's streaming helper on the Anthropic Messages API, OpenCode Go, or OpenCode Zen. */
export function createTransport(apiKey: string, opts: TransportOptions = {}): ClaudeTransport {
	const provider = opts.provider ?? "anthropic";
	const openCode = provider === "opencode-go" || provider === "opencode-zen";
	if (!apiKey) {
		throw new Error(
			openCode ? "createTransport: the OpenCode API key is empty" : "createTransport: the Anthropic API key is empty",
		);
	}
	const client = new Anthropic({
		// Passed explicitly, so the SDK reads no other credential from the environment or disk.
		...(openCode
			? {
					apiKey: null,
					authToken: apiKey,
					baseURL: provider === "opencode-zen" ? OPENCODE_ZEN_BASE_URL : OPENCODE_GO_BASE_URL,
					defaultHeaders: { "user-agent": `clanker/${opts.version ?? "0.0.0"}` },
				}
			: {
					apiKey,
					baseURL: ANTHROPIC_BASE_URL,
				}),
		maxRetries: opts.maxRetries ?? 2,
		timeout: opts.timeoutMs ?? 60_000,
		// No tracing spans (they can carry message content) and no request logging from ANTHROPIC_LOG.
		openTelemetry: false,
		logLevel: "warn",
		logger: sdkLogger(opts.log),
		...(opts.fetch ? { fetch: opts.fetch } : {}),
	});
	return {
		stream(params: MessageCreateParams, reqOpts?: StreamRequestOptions): ClaudeStream {
			const stream = reqOpts?.headers
				? client.messages.stream(params, { headers: reqOpts.headers })
				: client.messages.stream(params);
			// Errors reach the runner through iteration and finalMessage(). Without a listener the SDK
			// would also raise an unhandled rejection once nobody iterates any more (after a timeout).
			stream.on("error", () => {});
			stream.on("abort", () => {});
			return stream;
		},
	};
}

// ---------------------------------------------------------------- runner

export interface RunHooks {
	progress: TurnProgress;
	/**
	 * Exactly once per started API call, success or failure (null = no usage known).
	 * `model` answered the call. `meta` is passed when provider-reported cost or Exa web tool
	 * usage is present.
	 */
	onCallEnd(usage: Usage | null, model: string, meta?: CallCostMeta): void;
	/** Called when an Exa web search or fetch fails at the API level (for owner auth/billing alerts). */
	onWebToolError?(err: ExaError): void;
	/**
	 * Re-checks whether actual spend plus any unrecorded `pendingCost` is still under the daily and
	 * monthly caps before starting a continuation call, retry, or Exa web tool request.
	 */
	canSpend?(pendingCost?: Micros): boolean;
}

export interface RunOptions {
	/** Stable conversation session ID sent as `x-opencode-session` (OpenCode Go/Zen) or `x-nw-conversation-id` (Neuralwatt). */
	sessionId?: string;
}

export interface RunnerOptions {
	loaded: LoadedConfig;
	/** Single transport (used for any provider not listed in `transports`). */
	transport?: ClaudeTransport;
	/** Per-provider transports when multiple model providers are in use. */
	transports?: Partial<Record<ModelProvider, ClaudeTransport>>;
	/** Client-side web search/fetch implementation (Exa), used when `tools.provider = "exa"`. */
	webTools?: WebTools;
	log: Logger;
	/** Non-web continuations per turn (pause_turn, stray or over-limit tool calls). Default 3. */
	maxContinuations?: number;
	/** Overall time limit of one API call, from request to final event. Default: callDeadlineMs(tier config). */
	deadlineMs?: number;
	/** Overall time limit of a whole turn across continuations and web tools. Default: turnDeadlineMs(tier config). */
	turnDeadlineMs?: number;
	/** Wait before retrying a call that failed mid-stream. Default 1 s. */
	retryDelayMs?: number;
	clock?: Clock;
}

type MessageDeltaUsage = Anthropic.Messages.MessageDeltaUsage;

/** message_delta counts are cumulative: overwrite what's present, never add (like the SDK's helper). */
function mergeUsage(usage: Usage, delta: MessageDeltaUsage): Usage {
	return {
		...usage,
		output_tokens: delta.output_tokens,
		...(delta.input_tokens != null ? { input_tokens: delta.input_tokens } : {}),
		...(delta.cache_creation_input_tokens != null
			? { cache_creation_input_tokens: delta.cache_creation_input_tokens }
			: {}),
		...(delta.cache_read_input_tokens != null ? { cache_read_input_tokens: delta.cache_read_input_tokens } : {}),
		...(delta.server_tool_use != null ? { server_tool_use: delta.server_tool_use } : {}),
		...(delta.output_tokens_details != null ? { output_tokens_details: delta.output_tokens_details } : {}),
	};
}

function nonNeg(v: unknown): number | null {
	return typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null;
}

/**
 * Extracts OpenCode Go/Zen's `cost` and `opencode` metadata from a `message_delta` usage object.
 * The Anthropic SDK strips unknown fields from `finalMessage().usage`, so we read them from the raw event.
 */
export function parseOpenCodeUsage(rawUsage: unknown): OpenCodeUsage | null {
	if (typeof rawUsage !== "object" || rawUsage === null) return null;
	const u = rawUsage as { cost?: unknown; opencode?: unknown };
	if (typeof u.opencode !== "object" || u.opencode === null) return null;
	const oc = u.opencode as {
		billing_source?: unknown;
		list_cost?: unknown;
		allowance?: unknown;
		tokens?: unknown;
	};
	const costUsd = nonNeg(u.cost) ?? 0;
	const allowanceUsd = nonNeg(oc.allowance) ?? 0;
	const listCostUsd = nonNeg(oc.list_cost);
	const billingSource = str(oc.billing_source);
	let tokens: OpenCodeUsage["tokens"];
	if (typeof oc.tokens === "object" && oc.tokens !== null) {
		const t = oc.tokens as Record<string, unknown>;
		const input = nonNeg(t.input);
		const output = nonNeg(t.output);
		if (input !== null && output !== null) {
			tokens = {
				input,
				output,
				reasoning: nonNeg(t.reasoning) ?? 0,
				cacheRead: nonNeg(t.cache_read) ?? 0,
				cacheWrite5m: nonNeg(t.cache_write_5m) ?? 0,
				cacheWrite1h: nonNeg(t.cache_write_1h) ?? 0,
			};
		}
	}
	return { billingSource, costUsd, allowanceUsd, listCostUsd, ...(tokens ? { tokens } : {}) };
}

function reportedMicros(oc: OpenCodeUsage): Micros {
	const total = oc.costUsd + oc.allowanceUsd;
	return total === 0 ? 0 : Math.ceil(total * 1_000_000 - 1e-6);
}

function usdMicros(dollars: number): Micros {
	return dollars === 0 ? 0 : Math.ceil(dollars * 1_000_000 - 1e-6);
}

/** Extracts Neuralwatt cost and energy metadata attached to `message_delta.usage` by the Neuralwatt transport. */
export function parseNeuralwattUsage(rawUsage: unknown): NeuralwattUsage | null {
	if (typeof rawUsage !== "object" || rawUsage === null) return null;
	const nw = (rawUsage as { neuralwatt?: unknown }).neuralwatt;
	if (typeof nw !== "object" || nw === null) return null;
	const o = nw as Record<string, unknown>;
	return {
		requestCostUsd: nonNeg(o.requestCostUsd),
		cacheSavingsUsd: nonNeg(o.cacheSavingsUsd),
		allowanceRemainingUsd: nonNeg(o.allowanceRemainingUsd),
		energyJoules: nonNeg(o.energyJoules),
		energyKwh: nonNeg(o.energyKwh),
		attributionMethod: str(o.attributionMethod),
		resolvedModel: str(o.resolvedModel),
		serviceTier: str(o.serviceTier),
	};
}

/** What one API call has shown so far, for the accounting of calls that fail or carry provider metadata. */
class CallState {
	usage: Usage | null = null;
	opencode: OpenCodeUsage | null = null;
	neuralwatt: NeuralwattUsage | null = null;
	contentStarted = false;
	/** message_stop arrived: the stream delivered the whole message. */
	complete = false;

	constructor(public model: string) {}

	observe(event: StreamEvent): void {
		if (event.type === "message_start") {
			this.model = event.message.model;
			this.usage = { ...event.message.usage };
		} else if (event.type === "content_block_start") {
			this.contentStarted = true;
		} else if (event.type === "message_delta") {
			if (this.usage) this.usage = mergeUsage(this.usage, event.usage);
			const oc = parseOpenCodeUsage(event.usage);
			if (oc) this.opencode = oc;
			const nw = parseNeuralwattUsage(event.usage);
			if (nw) this.neuralwatt = nw;
		} else if (event.type === "message_stop") {
			this.complete = true;
		}
	}

	callMeta(): CallCostMeta | undefined {
		if (this.opencode) return { reportedCost: reportedMicros(this.opencode), opencode: this.opencode };
		if (this.neuralwatt) {
			return {
				...(this.neuralwatt.requestCostUsd !== null ? { reportedCost: usdMicros(this.neuralwatt.requestCostUsd) } : {}),
				neuralwatt: this.neuralwatt,
			};
		}
		return undefined;
	}
}

interface PendingTool {
	id: string;
	name: "web_search" | "web_fetch";
	json: string;
	reported: boolean;
}

function parseJson(text: string): unknown {
	try {
		return JSON.parse(text);
	} catch {
		return undefined;
	}
}

function toolStatus(name: PendingTool["name"], input: unknown): ToolStatus | null {
	if (typeof input !== "object" || input === null) return null;
	const { query, url } = input as { query?: unknown; url?: unknown };
	if (name === "web_search" && typeof query === "string" && query) return { tool: "web_search", query };
	if (name === "web_fetch" && typeof url === "string" && url) return { tool: "web_fetch", url };
	return null;
}

/** Turns stream events of a whole turn into progress callbacks: visible text and tool status. */
class ProgressTracker {
	/** Text of the earlier calls of this turn. */
	private earlier = "";
	private current = "";
	/** Web search/fetch blocks of the running call, by block index (indices restart every call). */
	private readonly tools = new Map<number, PendingTool>();
	/** The tool whose status is on screen; it can span a pause_turn continuation. */
	private shownToolId: string | null = null;
	/** A non-text block came after the last text, so the next text may need a paragraph break. */
	private separated = false;

	constructor(
		private readonly progress: TurnProgress,
		private readonly log: Logger,
		private readonly clientWebTools = false,
	) {}

	startCall(): void {
		this.current = "";
		this.tools.clear();
	}

	endCall(): void {
		this.earlier += this.current;
		this.current = "";
		this.tools.clear();
	}

	/** Shows or clears a tool status line during client-side tool execution (Exa). */
	setToolStatus(status: ToolStatus | null): void {
		if (status === null) {
			if (this.shownToolId === null) return;
			this.shownToolId = null;
			this.call(() => this.progress.onToolStatus(null));
			return;
		}
		this.shownToolId = "client";
		this.call(() => this.progress.onToolStatus(status));
	}

	/** Clears a status that's still shown when the turn ends (for example a tool cut off by max_tokens). */
	finish(): void {
		if (this.shownToolId === null) return;
		this.shownToolId = null;
		this.call(() => this.progress.onToolStatus(null));
	}

	observe(event: StreamEvent): void {
		switch (event.type) {
			case "content_block_start":
				this.blockStart(event.index, event.content_block);
				break;
			case "content_block_delta":
				if (event.delta.type === "text_delta") this.addText(event.delta.text);
				else if (event.delta.type === "input_json_delta") this.toolInput(event.index, event.delta.partial_json);
				break;
			case "content_block_stop":
				this.blockStop(event.index);
				break;
		}
	}

	private blockStart(index: number, block: ContentBlock): void {
		if (block.type !== "text") this.separated = true;
		switch (block.type) {
			case "text":
				if (block.text) this.addText(block.text);
				break;
			case "server_tool_use":
				// Other server tools (code execution) don't get a status line.
				if (block.name === "web_search" || block.name === "web_fetch") {
					const pending: PendingTool = { id: block.id, name: block.name, json: "", reported: false };
					this.tools.set(index, pending);
					this.report(pending, block.input);
				}
				break;
			case "tool_use":
				if (this.clientWebTools && (block.name === "web_search" || block.name === "web_fetch")) {
					const pending: PendingTool = { id: block.id, name: block.name, json: "", reported: false };
					this.tools.set(index, pending);
					this.report(pending, block.input);
				}
				break;
			case "web_search_tool_result":
			case "web_fetch_tool_result":
				if (block.tool_use_id === this.shownToolId) {
					this.shownToolId = null;
					this.call(() => this.progress.onToolStatus(null));
				}
				break;
		}
	}

	private toolInput(index: number, partialJson: string): void {
		const pending = this.tools.get(index);
		if (!pending || pending.reported) return;
		pending.json += partialJson;
		this.report(pending, parseJson(pending.json));
	}

	private blockStop(index: number): void {
		const pending = this.tools.get(index);
		if (pending && !pending.reported) {
			this.report(pending, parseJson(pending.json));
			if (!pending.reported) this.log.debug("web tool input has no query or URL", { tool: pending.name });
		}
		this.tools.delete(index);
	}

	private report(pending: PendingTool, input: unknown): void {
		if (pending.reported) return;
		const status = toolStatus(pending.name, input);
		if (!status) return;
		pending.reported = true;
		this.shownToolId = pending.id;
		this.call(() => this.progress.onToolStatus(status));
	}

	private addText(text: string): void {
		if (text === "") return;
		if (this.separated) {
			// Same rule as render.formatAnswer, so the live view matches the final text.
			const before = this.earlier + this.current;
			if (before !== "" && !/\s$/.test(before) && !/^\s/.test(text)) this.current += "\n\n";
			this.separated = false;
		}
		this.current += text;
		const full = this.earlier + this.current;
		this.call(() => this.progress.onText(full));
	}

	/** Progress is cosmetic: a failing callback must not cost the answer. */
	private call(fn: () => void): void {
		try {
			fn();
		} catch (err) {
			this.log.warn("progress callback failed", { err });
		}
	}
}

type Attempt = { ok: true; message: ApiMessage; call: CallState } | { ok: false; error: ClaudeError; call: CallState };

interface CompletedCall {
	message: ApiMessage;
	meta: CallCostMeta | undefined;
	durationMs: number;
}

function turnResult(stop: TurnStop, pieces: ContentBlock[][], lastUsage: Usage): TurnResult {
	return { stop, content: pieces.flat(), pieces, refusalCategory: null, lastUsage };
}

/** Error result for an unknown or disabled client tool call. */
function strayToolResult(block: Anthropic.Messages.ToolUseBlock): ContentBlockParam {
	return {
		type: "tool_result",
		tool_use_id: block.id,
		is_error: true,
		content: `There is no "${block.name}" tool here. Use web_search or web_fetch if you still need to look something up, or answer with what you have.`,
	};
}

/** Error results for client tool calls when Clanker defines no client tools. */
function strayToolResults(content: ContentBlock[]): ContentBlockParam[] {
	return content.filter((b): b is Anthropic.Messages.ToolUseBlock => b.type === "tool_use").map(strayToolResult);
}

/** Block types (and tool names) of a response, for logs; never any text. */
function blockSummary(content: ContentBlock[]): string[] {
	return content.map((b) => ("name" in b && typeof b.name === "string" ? `${b.type}:${b.name}` : b.type));
}

/** Turn-local registry of Exa URLs, assigning consistent `[n]` IDs across search and fetch calls. */
class WebSourceRegistry {
	readonly sources: WebSource[] = [];
	private readonly byUrl = new Map<string, WebSource>();

	register(url: string, title: string | null, kind: "search" | "fetch"): number {
		const existing = this.byUrl.get(url);
		if (existing) {
			if (!existing.title && title) existing.title = title;
			if (kind === "fetch") existing.kind = "fetch";
			return existing.id;
		}
		const entry: WebSource = { id: this.sources.length + 1, url, title, kind };
		this.sources.push(entry);
		this.byUrl.set(url, entry);
		return entry.id;
	}
}

function readStringArg(input: unknown, key: string): string | null {
	if (typeof input !== "object" || input === null) return null;
	const value = (input as Record<string, unknown>)[key];
	return typeof value === "string" && value.trim() !== "" ? value.trim() : null;
}

function mergeCallMeta(
	base: CallCostMeta | undefined,
	web: { webSearches: number; webFetches: number; webCost: Micros },
): CallCostMeta | undefined {
	if (web.webSearches === 0 && web.webFetches === 0 && web.webCost === 0) return base;
	return {
		...base,
		webSearches: (base?.webSearches ?? 0) + web.webSearches,
		webFetches: (base?.webFetches ?? 0) + web.webFetches,
		webCost: (base?.webCost ?? 0) + web.webCost,
	};
}

function notifyCallEnd(hooks: RunHooks, usage: Usage | null, model: string, meta: CallCostMeta | undefined): void {
	if (meta) hooks.onCallEnd(usage, model, meta);
	else hooks.onCallEnd(usage, model);
}

/** Canonical http(s) URL without fragment, used to verify web_fetch provenance. */
export function canonicalFetchUrl(raw: string): string | null {
	let parsed: URL;
	try {
		parsed = new URL(raw.trim());
	} catch {
		return null;
	}
	if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) return null;
	parsed.hash = "";
	return parsed.href;
}

const URL_IN_TEXT = /https?:\/\/[^\s<>[\]"']+/gi;
const SEARCH_HEADER_URL = /^\[\d+\] .* — (https?:\/\/\S+?)(?: \(\d{4}-\d{2}-\d{2}\))?$/gm;

/** Extracts http(s) URLs from human chat text, trimming trailing sentence punctuation and unmatched parens. */
export function extractUrlsFromText(text: string): string[] {
	const out: string[] = [];
	for (const match of text.matchAll(URL_IN_TEXT)) {
		let candidate = match[0];
		while (candidate.length > 0) {
			const last = candidate.at(-1);
			if (last && ".,;:!?".includes(last)) {
				candidate = candidate.slice(0, -1);
				continue;
			}
			if (last === ")") {
				const opens = (candidate.match(/\(/g) ?? []).length;
				const closes = (candidate.match(/\)/g) ?? []).length;
				if (closes > opens) {
					candidate = candidate.slice(0, -1);
					continue;
				}
			}
			break;
		}
		const canonical = canonicalFetchUrl(candidate);
		if (canonical) out.push(canonical);
	}
	return out;
}

/**
 * Collects URLs the model is allowed to pass to Exa `web_fetch`: exact URLs from human chat messages
 * and earlier `web_search` result headers (never from `web_fetch` tool results or search snippets).
 */
export function collectAllowedFetchUrls(messages: readonly MessageParam[]): Set<string> {
	const allowed = new Set<string>();
	const searchToolUseIds = new Set<string>();
	for (const msg of messages) {
		if (msg.role === "assistant" && typeof msg.content !== "string") {
			for (const block of msg.content) {
				if (block.type === "tool_use" && block.name === "web_search") {
					searchToolUseIds.add(block.id);
				} else if (block.type === "web_search_tool_result" && Array.isArray(block.content)) {
					for (const item of block.content) {
						if (item.type === "web_search_result") {
							const canonical = canonicalFetchUrl(item.url);
							if (canonical) allowed.add(canonical);
						}
					}
				}
			}
		} else if (msg.role === "user") {
			if (typeof msg.content === "string") {
				for (const url of extractUrlsFromText(msg.content)) allowed.add(url);
				continue;
			}
			for (const block of msg.content) {
				if (block.type === "text") {
					for (const url of extractUrlsFromText(block.text)) allowed.add(url);
				} else if (block.type === "tool_result" && searchToolUseIds.has(block.tool_use_id)) {
					const text = typeof block.content === "string" ? block.content : "";
					for (const match of text.matchAll(SEARCH_HEADER_URL)) {
						const canonical = match[1] ? canonicalFetchUrl(match[1]) : null;
						if (canonical) allowed.add(canonical);
					}
				}
			}
		}
	}
	return allowed;
}

/** Streams one answer from the model provider, handling continuations and client web tools. */
export class ClaudeRunner {
	private readonly loaded: LoadedConfig;
	private readonly transport: ClaudeTransport | undefined;
	private readonly transports: Partial<Record<ModelProvider, ClaudeTransport>>;
	private readonly webTools: WebTools | undefined;
	private readonly log: Logger;
	private readonly clock: Clock;
	private readonly maxContinuations: number;
	/** Set in the options (tests); otherwise per tier. */
	private readonly fixedDeadlineMs: number | null;
	private readonly fixedTurnDeadlineMs: number | null;
	private readonly retryDelayMs: number;

	constructor(opts: RunnerOptions) {
		this.loaded = opts.loaded;
		this.transport = opts.transport;
		this.transports = opts.transports ?? {};
		this.webTools = opts.webTools;
		this.log = opts.log;
		this.clock = opts.clock ?? systemClock;
		this.maxContinuations = opts.maxContinuations ?? DEFAULT_MAX_CONTINUATIONS;
		this.fixedDeadlineMs = opts.deadlineMs ?? null;
		this.fixedTurnDeadlineMs = opts.turnDeadlineMs ?? null;
		this.retryDelayMs = opts.retryDelayMs ?? DEFAULT_RETRY_DELAY_MS;
	}

	private transportFor(provider: ModelProvider): ClaudeTransport {
		const t = this.transports[provider] ?? this.transport;
		if (!t) throw new Error(`ClaudeRunner: no transport configured for provider "${provider}"`);
		return t;
	}

	/**
	 * Runs one turn with the tier's model and budgets (default: the standard tier). `messages` must
	 * end with the user turn; it isn't modified. Throws ClaudeError.
	 */
	async run(
		messages: MessageParam[],
		hooks: RunHooks,
		tier: Tier = this.loaded,
		opts: RunOptions = {},
	): Promise<TurnResult> {
		const exaMode = tier.config.tools.provider === "exa" && this.webTools !== undefined;
		const progress = new ProgressTracker(hooks.progress, this.log, exaMode);
		const pieces: ContentBlock[][] = [];
		const turnMessages: MessageParam[] = [];
		const webSources = new WebSourceRegistry();
		const allowedFetchUrls = exaMode ? collectAllowedFetchUrls(messages) : new Set<string>();
		const maxWebRounds =
			(tier.config.tools.web_search.enabled ? tier.config.tools.web_search.max_uses : 0) +
			(tier.config.tools.web_fetch.enabled ? tier.config.tools.web_fetch.max_uses : 0);
		const webState = { searchesUsed: 0, fetchesUsed: 0 };
		const turnLimitMs =
			this.fixedTurnDeadlineMs ??
			(this.fixedDeadlineMs !== null ? this.fixedDeadlineMs * 2 : turnDeadlineMs(tier.config));
		const turnDeadlineAt = this.clock.now() + turnLimitMs;
		let conversation = messages;
		let container: string | null = null;
		let replayable = true;
		let hasToolResults = false;
		let nonWebContinuations = 0;
		let lastUsage: Usage | null = null;

		const decorate = (r: TurnResult): TurnResult => ({
			...r,
			...(hasToolResults ? { history: turnMessages } : {}),
			...(webSources.sources.length > 0 ? { webSources: webSources.sources } : {}),
			...(replayable ? {} : { replayable }),
		});

		try {
			for (let round = 0; ; round++) {
				if (round > 0 && hooks.canSpend && !hooks.canSpend()) {
					replayable = false;
					return decorate({ stop: "spend_limit", content: pieces.flat(), pieces, refusalCategory: null, lastUsage });
				}
				const completed = await this.call(
					tier,
					conversation,
					container,
					progress,
					hooks,
					turnDeadlineAt,
					opts.sessionId,
				);
				const { message } = completed;
				lastUsage = message.usage;
				pieces.push(message.content);
				const stop = message.stop_reason;

				if (stop !== "pause_turn" && stop !== "tool_use") {
					notifyCallEnd(hooks, message.usage, message.model, completed.meta);
					this.logCall(tier.config.model.provider, message, completed.durationMs, completed.meta);
					turnMessages.push({ role: "assistant", content: message.content });
					return this.result(
						message,
						pieces,
						replayable,
						hasToolResults ? turnMessages : undefined,
						webSources.sources,
					);
				}

				// Client-side Exa web tools: execute web_search and web_fetch tool_use blocks locally.
				if (stop === "tool_use" && exaMode && this.webTools) {
					const toolBlocks = message.content.filter((b): b is Anthropic.Messages.ToolUseBlock => b.type === "tool_use");
					if (toolBlocks.length > 0) {
						const webCall = { webSearches: 0, webFetches: 0, webCost: 0 as Micros };
						let toolResults: ContentBlockParam[] = [];
						let ranWebTool = false;
						let hitWebLimit = false;
						let hitSpendLimit = false;
						let hadStray = false;
						try {
							const exec = await this.runExaTools(
								toolBlocks,
								tier.config,
								this.webTools,
								webState,
								webSources,
								allowedFetchUrls,
								webCall,
								progress,
								hooks,
								turnDeadlineAt,
							);
							toolResults = exec.results;
							ranWebTool = exec.ranWebTool;
							hitWebLimit = exec.hitWebLimit;
							hitSpendLimit = exec.hitSpendLimit;
							hadStray = exec.hadStray;
						} finally {
							progress.setToolStatus(null);
							const fullMeta = mergeCallMeta(completed.meta, webCall);
							notifyCallEnd(hooks, message.usage, message.model, fullMeta);
							this.logCall(tier.config.model.provider, message, completed.durationMs, fullMeta);
						}
						if (hitSpendLimit) {
							replayable = false;
							return decorate(turnResult("spend_limit", pieces, message.usage));
						}
						if (hadStray) {
							replayable = false;
							this.log.warn("tool_use stop; answering stray tool calls with an error", {
								blocks: blockSummary(message.content),
							});
						}
						if (!ranWebTool) nonWebContinuations++;
						if (nonWebContinuations > this.maxContinuations || round >= maxWebRounds + this.maxContinuations) {
							return decorate(turnResult(hitWebLimit ? "pause_limit" : "unexpected", pieces, message.usage));
						}
						const assistantMsg: MessageParam = { role: "assistant", content: message.content };
						const resultMsg: MessageParam = { role: "user", content: toolResults };
						conversation = [...conversation, assistantMsg, resultMsg];
						turnMessages.push(assistantMsg, resultMsg);
						hasToolResults = true;
						container = message.container?.id ?? container;
						continue;
					}
				}

				// pause_turn, or stray tool_use when no client tools are configured (or a tool_use stop with no blocks).
				notifyCallEnd(hooks, message.usage, message.model, completed.meta);
				this.logCall(tier.config.model.provider, message, completed.durationMs, completed.meta);

				const stray = stop === "tool_use" ? strayToolResults(message.content) : null;
				if (stop === "tool_use") {
					this.log.warn("tool_use stop; answering stray tool calls with an error", {
						blocks: blockSummary(message.content),
						stray: stray?.length ?? 0,
					});
				}
				nonWebContinuations++;
				if (nonWebContinuations > this.maxContinuations) {
					return decorate(turnResult(stop === "pause_turn" ? "pause_limit" : "unexpected", pieces, message.usage));
				}
				const assistantMsg: MessageParam = { role: "assistant", content: message.content };
				conversation = [...conversation, assistantMsg];
				turnMessages.push(assistantMsg);
				if (stray && stray.length > 0) {
					const resultMsg: MessageParam = { role: "user", content: stray };
					conversation = [...conversation, resultMsg];
					turnMessages.push(resultMsg);
					replayable = false;
				}
				container = message.container?.id ?? container;
			}
		} finally {
			progress.finish();
		}
	}

	private async runExaTools(
		blocks: readonly Anthropic.Messages.ToolUseBlock[],
		config: Config,
		webTools: WebTools,
		state: { searchesUsed: number; fetchesUsed: number },
		registry: WebSourceRegistry,
		allowedFetchUrls: Set<string>,
		callTotals: { webSearches: number; webFetches: number; webCost: Micros },
		progress: ProgressTracker,
		hooks: RunHooks,
		turnDeadlineAt: number,
	): Promise<{
		results: ContentBlockParam[];
		ranWebTool: boolean;
		hitWebLimit: boolean;
		hitSpendLimit: boolean;
		hadStray: boolean;
	}> {
		const results: ContentBlockParam[] = [];
		let ranWebTool = false;
		let hitWebLimit = false;
		let hitSpendLimit = false;
		let hadStray = false;
		const { web_search: searchCfg, web_fetch: fetchCfg } = config.tools;

		for (const block of blocks) {
			if (block.name === "web_search" && searchCfg.enabled) {
				if (state.searchesUsed >= searchCfg.max_uses) {
					hitWebLimit = true;
					results.push({
						type: "tool_result",
						tool_use_id: block.id,
						is_error: true,
						content: "Web search limit reached for this answer. Answer with what you have.",
					});
					continue;
				}
				const query = readStringArg(block.input, "query");
				if (!query) {
					results.push({
						type: "tool_result",
						tool_use_id: block.id,
						is_error: true,
						content: "web_search requires a non-empty query string.",
					});
					continue;
				}
				if (hooks.canSpend && !hooks.canSpend(callTotals.webCost)) {
					hitSpendLimit = true;
					break;
				}
				const remainingMs = turnDeadlineAt - this.clock.now();
				if (remainingMs <= 0) {
					throw new ClaudeError("the turn timed out", "timeout", null, { provider: config.model.provider });
				}
				state.searchesUsed++;
				ranWebTool = true;
				progress.setToolStatus({ tool: "web_search", query });
				try {
					const res = await webTools.search(query, {
						allowedDomains: searchCfg.allowed_domains,
						blockedDomains: searchCfg.blocked_domains,
						country: searchCfg.user_location?.country,
						signal: AbortSignal.timeout(remainingMs),
					});
					callTotals.webSearches++;
					callTotals.webCost += res.cost;
					if (res.results.length === 0) {
						results.push({ type: "tool_result", tool_use_id: block.id, content: "No search results found." });
					} else {
						const formatted = res.results.map((item) => {
							const canonical = canonicalFetchUrl(item.url);
							if (canonical) allowedFetchUrls.add(canonical);
							const id = registry.register(item.url, item.title, "search");
							const header = `[${id}] ${item.title ?? item.url} — ${item.url}${item.publishedDate ? ` (${item.publishedDate})` : ""}`;
							return item.snippet ? `${header}\n${item.snippet}` : header;
						});
						results.push({ type: "tool_result", tool_use_id: block.id, content: formatted.join("\n\n") });
					}
				} catch (err) {
					if (err instanceof ExaError) {
						this.log.warn("exa search failed", { kind: err.kind, status: err.status, requestId: err.requestId });
						hooks.onWebToolError?.(err);
					} else {
						this.log.warn("exa search failed", { err });
					}
					results.push({
						type: "tool_result",
						tool_use_id: block.id,
						is_error: true,
						content: "Web search failed right now. Answer with what you have or try again.",
					});
				}
			} else if (block.name === "web_fetch" && fetchCfg.enabled) {
				if (state.fetchesUsed >= fetchCfg.max_uses) {
					hitWebLimit = true;
					results.push({
						type: "tool_result",
						tool_use_id: block.id,
						is_error: true,
						content: "Web fetch limit reached for this answer. Answer with what you have.",
					});
					continue;
				}
				const url = readStringArg(block.input, "url");
				if (!url) {
					results.push({
						type: "tool_result",
						tool_use_id: block.id,
						is_error: true,
						content: "web_fetch requires a non-empty url string.",
					});
					continue;
				}
				const canonical = canonicalFetchUrl(url);
				if (!canonical || !allowedFetchUrls.has(canonical)) {
					results.push({
						type: "tool_result",
						tool_use_id: block.id,
						is_error: true,
						content:
							"web_fetch can only fetch URLs that appeared in the conversation or in web_search results. Use web_search first or answer with what you have.",
					});
					continue;
				}
				if (hooks.canSpend && !hooks.canSpend(callTotals.webCost)) {
					hitSpendLimit = true;
					break;
				}
				const remainingMs = turnDeadlineAt - this.clock.now();
				if (remainingMs <= 0) {
					throw new ClaudeError("the turn timed out", "timeout", null, { provider: config.model.provider });
				}
				state.fetchesUsed++;
				ranWebTool = true;
				progress.setToolStatus({ tool: "web_fetch", url });
				try {
					const res = await webTools.fetch(url, {
						maxContentTokens: fetchCfg.max_content_tokens,
						allowedDomains: fetchCfg.allowed_domains,
						blockedDomains: fetchCfg.blocked_domains,
						signal: AbortSignal.timeout(remainingMs),
					});
					callTotals.webCost += res.cost;
					if (!res.ok) {
						results.push({ type: "tool_result", tool_use_id: block.id, is_error: true, content: res.error });
					} else {
						callTotals.webFetches++;
						const header = fetchCfg.citations
							? `[${registry.register(res.url, res.title, "fetch")}] ${res.title ?? res.url} — ${res.url}`
							: `${res.title ?? res.url} — ${res.url}`;
						results.push({ type: "tool_result", tool_use_id: block.id, content: `${header}\n\n${res.text}` });
					}
				} catch (err) {
					if (err instanceof ExaError) {
						this.log.warn("exa fetch failed", { kind: err.kind, status: err.status, requestId: err.requestId });
						hooks.onWebToolError?.(err);
					} else {
						this.log.warn("exa fetch failed", { err });
					}
					results.push({
						type: "tool_result",
						tool_use_id: block.id,
						is_error: true,
						content: "Web fetch failed right now. Answer without this page.",
					});
				}
			} else {
				hadStray = true;
				results.push(strayToolResult(block));
			}
		}

		return { results, ranWebTool, hitWebLimit, hitSpendLimit, hadStray };
	}

	private result(
		message: ApiMessage,
		pieces: ContentBlock[][],
		replayable: boolean,
		history: MessageParam[] | undefined,
		webSources: WebSource[],
	): TurnResult {
		const done = (r: TurnResult): TurnResult => ({
			...r,
			...(history ? { history } : {}),
			...(webSources.length > 0 ? { webSources } : {}),
			...(replayable ? {} : { replayable }),
		});
		switch (message.stop_reason) {
			case "end_turn":
				return done(turnResult("end_turn", pieces, message.usage));
			case "max_tokens":
				return done(turnResult("max_tokens", pieces, message.usage));
			case "refusal":
				// A refusal can arrive after partial output; that output must not be shown or kept.
				return {
					stop: "refusal",
					content: [],
					pieces: [],
					refusalCategory: message.stop_details?.category ?? null,
					lastUsage: message.usage,
				};
			default:
				// stop_sequence, model_context_window_exceeded: not expected here; show what we have.
				this.log.warn("unexpected stop reason", {
					stopReason: message.stop_reason,
					blocks: blockSummary(message.content),
				});
				return done(turnResult("unexpected", pieces, message.usage));
		}
	}

	/** One API call, retried once if it failed mid-stream or on the wire before any content arrived. */
	private async call(
		tier: Tier,
		messages: MessageParam[],
		container: string | null,
		progress: ProgressTracker,
		hooks: RunHooks,
		turnDeadlineAt: number,
		sessionId?: string,
	): Promise<CompletedCall> {
		const provider = tier.config.model.provider;
		const transport = this.transportFor(provider);
		const base = buildParams(tier, messages);
		const perCallDeadlineMs = this.fixedDeadlineMs ?? callDeadlineMs(tier.config);
		const params: MessageCreateParams = container ? { ...base, container } : base;
		const reqOpts: StreamRequestOptions | undefined =
			sessionId && (provider === "opencode-go" || provider === "opencode-zen")
				? { headers: { "x-opencode-session": sessionId } }
				: sessionId && provider === "neuralwatt"
					? { headers: { "x-nw-conversation-id": sessionId } }
					: undefined;
		for (let attempt = 1; ; attempt++) {
			const remainingMs = turnDeadlineAt - this.clock.now();
			if (remainingMs <= 0) {
				throw new ClaudeError("the turn timed out", "timeout", null, { provider });
			}
			const deadlineMs = Math.min(perCallDeadlineMs, remainingMs);
			const started = this.clock.now();
			progress.startCall();
			const outcome = await this.attempt(transport, provider, params, reqOpts, progress, deadlineMs);
			const durationMs = this.clock.now() - started;
			const { call } = outcome;

			if (outcome.ok) {
				progress.endCall();
				return { message: outcome.message, meta: call.callMeta(), durationMs };
			}

			notifyCallEnd(hooks, call.usage, call.model, call.callMeta());
			const { error } = outcome;
			const canContinueSpend = !hooks.canSpend || hooks.canSpend();
			const hasTimeForRetry = turnDeadlineAt - this.clock.now() > this.retryDelayMs;
			const retry = attempt === 1 && !call.contentStarted && isRetryable(error) && canContinueSpend && hasTimeForRetry;
			// Provider error text can echo prompt snippets: keep raw messages at debug only.
			this.log.warn("claude call failed", {
				provider,
				model: call.model,
				kind: error.kind,
				status: error.status,
				requestId: error.requestId,
				contentStarted: call.contentStarted,
				retry,
				durationMs,
			});
			this.log.debug("claude call failure detail", {
				provider,
				kind: error.kind,
				status: error.status,
				requestId: error.requestId,
				error: error.message,
			});
			if (!retry) throw error;
			await new Promise((resolve) => setTimeout(resolve, this.retryDelayMs));
		}
	}

	/** Streams one request under the deadline. Never throws; the caller does the accounting. */
	private async attempt(
		transport: ClaudeTransport,
		provider: ModelProvider,
		params: MessageCreateParams,
		reqOpts: StreamRequestOptions | undefined,
		progress: ProgressTracker,
		deadlineMs: number,
	): Promise<Attempt> {
		const call = new CallState(params.model);
		let stream: ClaudeStream | undefined;
		let timer: ReturnType<typeof setTimeout> | undefined;
		let timedOut = false;
		try {
			const s = reqOpts ? transport.stream(params, reqOpts) : transport.stream(params);
			stream = s;
			// Racing the deadline (not just aborting) also covers a stream that ignores abort().
			const deadline = new Promise<never>((_resolve, reject) => {
				timer = setTimeout(() => {
					timedOut = true;
					s.abort();
					reject(new ClaudeError(`no complete answer within ${deadlineMs / 1000} s`, "timeout", null, { provider }));
				}, deadlineMs);
			});
			// Events that still arrive after the deadline are ignored.
			const consuming = this.consume(s, provider, call, progress, () => timedOut);
			const message = await Promise.race([consuming, deadline]);
			return { ok: true, message, call };
		} catch (err) {
			stream?.abort();
			return { ok: false, error: classifyError(err, provider), call };
		} finally {
			clearTimeout(timer);
		}
	}

	private async consume(
		stream: ClaudeStream,
		provider: ModelProvider,
		call: CallState,
		progress: ProgressTracker,
		stopped: () => boolean,
	): Promise<ApiMessage> {
		let message: ApiMessage;
		try {
			for await (const event of stream) {
				if (stopped()) break;
				call.observe(event);
				progress.observe(event);
			}
			// Rejects with the API error if the stream failed (the iterator doesn't always throw).
			message = await stream.finalMessage();
		} catch (err) {
			// A body that just stopped (a proxy or the server closing early) is a dropped connection.
			if (!call.complete && isBareSdkError(err)) {
				throw new ClaudeError(ENDED_EARLY, "network", null, { cause: err, provider });
			}
			throw err;
		}
		// Not seen with the SDK (it only completes a message at message_stop); guards other transports.
		if (message.stop_reason === null) throw new ClaudeError(ENDED_EARLY, "network", null, { provider });
		return message;
	}

	private logCall(
		provider: ModelProvider,
		message: ApiMessage,
		durationMs: number,
		meta: CallCostMeta | undefined,
	): void {
		const u = message.usage;
		const oc = meta?.opencode;
		const ocTokens = oc?.tokens;
		const nw = meta?.neuralwatt;
		this.log.info("claude call", {
			provider,
			model: message.model,
			messageId: message.id,
			stopReason: message.stop_reason,
			inputTokens: ocTokens ? ocTokens.input : u.input_tokens,
			outputTokens: ocTokens ? ocTokens.output : u.output_tokens,
			cacheReadTokens: ocTokens ? ocTokens.cacheRead : (u.cache_read_input_tokens ?? 0),
			cacheWriteTokens: ocTokens ? ocTokens.cacheWrite5m + ocTokens.cacheWrite1h : (u.cache_creation_input_tokens ?? 0),
			webSearches: (u.server_tool_use?.web_search_requests ?? 0) + (meta?.webSearches ?? 0),
			webFetches: (u.server_tool_use?.web_fetch_requests ?? 0) + (meta?.webFetches ?? 0),
			...(oc
				? {
						billingSource: oc.billingSource,
						allowanceUsd: oc.allowanceUsd,
						listCostUsd: oc.listCostUsd,
					}
				: {}),
			...(nw
				? {
						...(nw.resolvedModel ? { resolvedModel: nw.resolvedModel } : {}),
						...(nw.serviceTier ? { serviceTier: nw.serviceTier } : {}),
						...(nw.requestCostUsd !== null ? { requestCostUsd: nw.requestCostUsd } : {}),
						...(nw.energyKwh !== null ? { energyKwh: nw.energyKwh } : {}),
						...(nw.energyJoules !== null ? { energyJoules: nw.energyJoules } : {}),
						...(nw.attributionMethod ? { attributionMethod: nw.attributionMethod } : {}),
					}
				: {}),
			...(message.stop_details ? { refusalCategory: message.stop_details.category } : {}),
			durationMs,
		});
	}
}
