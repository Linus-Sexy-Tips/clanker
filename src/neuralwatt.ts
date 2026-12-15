// SPDX-License-Identifier: AGPL-3.0-or-later
// Neuralwatt Chat Completions streaming transport: plain HTTPS over Node's built-in fetch,
// translating Clanker's Messages requests to /v1/chat/completions and extracting exact
// energy-billed costs and energy telemetry from Neuralwatt's `: cost` and `: energy` SSE comments.

import { ClaudeError, type ClaudeErrorKind } from "./claude.js";
import type {
	ApiMessage,
	ClaudeStream,
	ClaudeTransport,
	ContentBlock,
	Logger,
	MessageCreateParams,
	MessageParam,
	NeuralwattUsage,
	StreamEvent,
	StreamRequestOptions,
	Usage,
} from "./types.js";

/** Fixed, so environment variables can't redirect requests. */
const NEURALWATT_BASE_URL = "https://api.neuralwatt.com";
const DEFAULT_MAX_RETRIES = 2;
const DEFAULT_TIMEOUT_MS = 60_000;
const DEFAULT_RETRY_DELAY_MS = 500;
const MAX_RETRY_AFTER_MS = 10_000;
const ENDED_EARLY = "the response stream ended before the message was complete";

export interface NeuralwattTransportOptions {
	/** Bot version for the User-Agent header. */
	version?: string;
	/** Retries before the response starts (408, 409, retryable 429, 5xx, network/timeout). Default 2. */
	maxRetries?: number;
	/** Timeout until response headers arrive, per attempt. Default 60 s. */
	timeoutMs?: number;
	/** Base delay for pre-stream retry backoff (ms). Default 500. */
	retryDelayMs?: number;
	/** Replaces the HTTP client (tests). */
	fetch?: typeof fetch;
	log?: Logger;
}

// ---------------------------------------------------------------- request conversion

type ChatContentPart = { type: "text"; text: string } | { type: "image_url"; image_url: { url: string } };

interface ChatToolCall {
	id: string;
	type: "function";
	function: { name: string; arguments: string };
}

type ChatMessageParam =
	| { role: "system"; content: string }
	| { role: "user"; content: string | ChatContentPart[] }
	| { role: "assistant"; content: string | null; reasoning_content?: string; tool_calls?: ChatToolCall[] }
	| { role: "tool"; tool_call_id: string; content: string };

interface ChatFunctionTool {
	type: "function";
	function: { name: string; description?: string; parameters: Record<string, unknown> };
}

export interface ChatCompletionRequest {
	model: string;
	max_tokens: number;
	reasoning_effort?: string;
	messages: ChatMessageParam[];
	tools?: ChatFunctionTool[];
	stream: true;
	stream_options: { include_usage: true };
}

function systemText(system: MessageCreateParams["system"]): string {
	if (!system) return "";
	if (typeof system === "string") return system;
	return system
		.filter((b) => b.type === "text" && b.text !== "")
		.map((b) => b.text)
		.join("\n\n");
}

function toolResultText(content: unknown): string {
	if (typeof content === "string") return content;
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const item of content) {
		if (typeof item === "object" && item !== null && (item as { type?: unknown }).type === "text") {
			const text = (item as { text?: unknown }).text;
			if (typeof text === "string" && text !== "") parts.push(text);
		}
	}
	return parts.join("\n\n");
}

function convertMessage(msg: MessageParam, out: ChatMessageParam[]): void {
	if (msg.role === "user") {
		if (typeof msg.content === "string") {
			out.push({ role: "user", content: msg.content });
			return;
		}
		const toolMessages: ChatMessageParam[] = [];
		const parts: ChatContentPart[] = [];
		let hasImage = false;
		for (const block of msg.content) {
			if (block.type === "tool_result") {
				toolMessages.push({
					role: "tool",
					tool_call_id: block.tool_use_id,
					content: toolResultText(block.content),
				});
			} else if (block.type === "text") {
				parts.push({ type: "text", text: block.text });
			} else if (block.type === "image" && block.source.type === "base64") {
				hasImage = true;
				parts.push({
					type: "image_url",
					image_url: { url: `data:${block.source.media_type};base64,${block.source.data}` },
				});
			}
		}
		out.push(...toolMessages);
		if (parts.length > 0) {
			if (hasImage) {
				out.push({ role: "user", content: parts });
			} else {
				const joined = parts
					.filter((p): p is { type: "text"; text: string } => p.type === "text")
					.map((p) => p.text)
					.join("\n\n");
				out.push({ role: "user", content: joined });
			}
		}
		return;
	}

	if (typeof msg.content === "string") {
		out.push({ role: "assistant", content: msg.content });
		return;
	}
	const texts: string[] = [];
	const thinkings: string[] = [];
	const toolCalls: ChatToolCall[] = [];
	for (const block of msg.content) {
		if (block.type === "text" && block.text !== "") {
			texts.push(block.text);
		} else if (block.type === "thinking" && block.thinking !== "") {
			thinkings.push(block.thinking);
		} else if (block.type === "tool_use") {
			toolCalls.push({
				id: block.id,
				type: "function",
				function: { name: block.name, arguments: JSON.stringify(block.input ?? {}) },
			});
		}
	}
	const text = texts.join("\n\n");
	const reasoning = thinkings.join("\n\n");
	out.push({
		role: "assistant",
		content: text !== "" ? text : toolCalls.length > 0 ? null : "",
		...(reasoning !== "" ? { reasoning_content: reasoning } : {}),
		...(toolCalls.length > 0 ? { tool_calls: toolCalls } : {}),
	});
}

/** Converts Clanker's Anthropic-shaped Messages params to Neuralwatt's OpenAI Chat Completions body. */
export function toChatCompletionParams(params: MessageCreateParams): ChatCompletionRequest {
	const messages: ChatMessageParam[] = [];
	const sys = systemText(params.system);
	if (sys !== "") messages.push({ role: "system", content: sys });
	for (const msg of params.messages) convertMessage(msg, messages);

	const tools: ChatFunctionTool[] = [];
	if (params.tools) {
		for (const t of params.tools) {
			if ("input_schema" in t) {
				tools.push({
					type: "function",
					function: {
						name: t.name,
						...(t.description ? { description: t.description } : {}),
						parameters: t.input_schema as Record<string, unknown>,
					},
				});
			}
		}
	}

	const effort = params.output_config?.effort;
	return {
		model: params.model,
		max_tokens: params.max_tokens,
		...(effort ? { reasoning_effort: effort } : {}),
		messages,
		...(tools.length > 0 ? { tools } : {}),
		stream: true,
		stream_options: { include_usage: true },
	};
}

// ---------------------------------------------------------------- errors and usage helpers

const str = (v: unknown): string | null => (typeof v === "string" && v !== "" ? v : null);
const nonNeg = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null);

interface RawErrorPayload {
	error?: {
		type?: unknown;
		code?: unknown;
		message?: unknown;
		retryable?: unknown;
	};
	detail?: unknown;
}

function classifyStreamError(type: string | null, code: string | null): ClaudeErrorKind {
	if (type === "authentication_error" || type === "permission_error") return "auth";
	if (type === "billing_error" || code === "credit_balance_exhausted") return "spend_limit";
	if (type === "overloaded_error" || code === "service_unavailable") return "overloaded";
	if (type === "rate_limit_error") return "rate_limited";
	if (type === "invalid_request_error") return "invalid_request";
	return "server";
}

function classifyHttpError(
	status: number,
	headers: Headers,
	body: RawErrorPayload | null,
	requestId: string | null,
): { error: ClaudeError; retryable: boolean } {
	const inner = body && typeof body.error === "object" && body.error !== null ? body.error : null;
	const type = str(inner?.type);
	const code = str(inner?.code);
	const message =
		str(inner?.message) ??
		(typeof body?.detail === "string" ? body.detail : null) ??
		`Neuralwatt API error (HTTP ${status})`;
	const allowanceExceeded = headers.has("x-api-key-allowance-exceeded") || headers.has("x-session-allowance-exceeded");

	let kind: ClaudeErrorKind;
	if (status === 401 || status === 403) kind = "auth";
	else if (status === 402 || allowanceExceeded || code === "credit_balance_exhausted" || type === "billing_error") {
		kind = "spend_limit";
	} else if (status === 429) kind = "rate_limited";
	else if (status === 503 || status === 529) kind = "overloaded";
	else if (status === 408) kind = "timeout";
	else if (status === 400 || status === 404 || status === 413 || status === 422) kind = "invalid_request";
	else if (status >= 500) kind = "server";
	else kind = "other";

	const shouldRetryHeader = headers.get("x-should-retry")?.trim().toLowerCase();
	const bodyRetryable = typeof inner?.retryable === "boolean" ? inner.retryable : null;
	const retryStatus = status === 408 || status === 409 || status === 429 || status >= 500;
	const retryable = retryStatus && shouldRetryHeader !== "false" && bodyRetryable !== false;

	return {
		error: new ClaudeError(message, kind, status, { provider: "neuralwatt", requestId }),
		retryable,
	};
}

function retryAfterMs(headers: Headers): number | null {
	const raw = headers.get("retry-after")?.trim();
	if (!raw) return null;
	const secs = Number(raw);
	if (Number.isFinite(secs) && secs >= 0) return Math.min(MAX_RETRY_AFTER_MS, Math.round(secs * 1000));
	return null;
}

function mapFinishReason(reason: unknown): ApiMessage["stop_reason"] {
	switch (reason) {
		case "stop":
			return "end_turn";
		case "length":
			return "max_tokens";
		case "tool_calls":
		case "function_call":
			return "tool_use";
		case "content_filter":
			return "refusal";
		default:
			return typeof reason === "string" && reason !== "" ? "end_turn" : null;
	}
}

interface RawOpenAiUsage {
	prompt_tokens?: unknown;
	completion_tokens?: unknown;
	prompt_tokens_details?: {
		cached_tokens?: unknown;
		created_cache_tokens?: unknown;
	} | null;
}

function zeroUsage(): Usage {
	return {
		input_tokens: 0,
		output_tokens: 0,
		cache_creation_input_tokens: 0,
		cache_read_input_tokens: 0,
		cache_creation: { ephemeral_5m_input_tokens: 0, ephemeral_1h_input_tokens: 0 },
		server_tool_use: null,
		inference_geo: null,
		output_tokens_details: null,
		service_tier: "standard",
		speed: null,
	} as Usage;
}

function mapUsage(raw: RawOpenAiUsage, serviceTier: string | null): Usage {
	const promptTotal = Math.trunc(nonNeg(raw.prompt_tokens) ?? 0);
	const output = Math.trunc(nonNeg(raw.completion_tokens) ?? 0);
	const rawCached = Math.trunc(nonNeg(raw.prompt_tokens_details?.cached_tokens) ?? 0);
	const rawCreated = Math.trunc(nonNeg(raw.prompt_tokens_details?.created_cache_tokens) ?? 0);
	const cacheRead = Math.min(promptTotal, rawCached);
	const cacheWrite = Math.min(Math.max(0, promptTotal - cacheRead), rawCreated);
	const uncachedInput = Math.max(0, promptTotal - cacheRead - cacheWrite);
	return {
		...zeroUsage(),
		input_tokens: uncachedInput,
		output_tokens: output,
		cache_creation_input_tokens: cacheWrite,
		cache_read_input_tokens: cacheRead,
		cache_creation: { ephemeral_5m_input_tokens: cacheWrite, ephemeral_1h_input_tokens: 0 },
		...(serviceTier ? { service_tier: serviceTier } : {}),
	} as Usage;
}

function parseJsonObject(raw: string): Record<string, unknown> | null {
	try {
		const parsed = JSON.parse(raw) as unknown;
		return typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)
			? (parsed as Record<string, unknown>)
			: null;
	} catch {
		return null;
	}
}

function parseToolInput(raw: string): Record<string, unknown> {
	if (!raw.trim()) return {};
	return parseJsonObject(raw) ?? {};
}

class HeaderTimeoutError extends Error {
	override name = "HeaderTimeoutError";
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
	if (ms <= 0) return Promise.resolve();
	return new Promise((resolve, reject) => {
		if (signal.aborted) {
			reject(new ClaudeError("the request was aborted", "other", null, { provider: "neuralwatt" }));
			return;
		}
		const onAbort = () => {
			clearTimeout(timer);
			reject(new ClaudeError("the request was aborted", "other", null, { provider: "neuralwatt" }));
		};
		const timer = setTimeout(() => {
			signal.removeEventListener("abort", onAbort);
			resolve();
		}, ms);
		signal.addEventListener("abort", onAbort, { once: true });
	});
}

// ---------------------------------------------------------------- SSE stream adapter

interface OpenToolBlock {
	blockIndex: number;
	id: string;
	name: string;
	argsJson: string;
}

interface RawChunkDelta {
	content?: unknown;
	reasoning?: unknown;
	reasoning_content?: unknown;
	tool_calls?: Array<{
		index?: unknown;
		id?: unknown;
		function?: { name?: unknown; arguments?: unknown };
	}>;
}

interface RawChunk {
	id?: unknown;
	model?: unknown;
	choices?: Array<{
		delta?: RawChunkDelta | null;
		finish_reason?: unknown;
	}>;
	usage?: RawOpenAiUsage | null;
	error?: { type?: unknown; code?: unknown; message?: unknown } | null;
}

/** Real Neuralwatt transport using Node's built-in fetch against https://api.neuralwatt.com/v1/chat/completions. */
export function createNeuralwattTransport(apiKey: string, opts: NeuralwattTransportOptions = {}): ClaudeTransport {
	if (!apiKey) throw new Error("createNeuralwattTransport: the Neuralwatt API key is empty");
	const fetchFn = opts.fetch ?? globalThis.fetch;
	const maxRetries = opts.maxRetries ?? DEFAULT_MAX_RETRIES;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;
	const retryDelayMs = opts.retryDelayMs ?? DEFAULT_RETRY_DELAY_MS;
	const userAgent = `clanker/${opts.version ?? "0.0.0"}`;
	const log = opts.log;

	return {
		stream(params: MessageCreateParams, reqOpts?: StreamRequestOptions): ClaudeStream {
			const controller = new AbortController();
			const payload = JSON.stringify(toChatCompletionParams(params));
			const headers: Record<string, string> = {};
			if (reqOpts?.headers) {
				for (const [k, v] of Object.entries(reqOpts.headers)) {
					if (k.toLowerCase() !== "authorization") headers[k] = v;
				}
			}
			headers.authorization = `Bearer ${apiKey}`;
			headers["content-type"] = "application/json";
			headers.accept = "text/event-stream";
			headers["user-agent"] = userAgent;

			let resolveFinal!: (msg: ApiMessage) => void;
			let rejectFinal!: (err: unknown) => void;
			let settled = false;
			const finalPromise = new Promise<ApiMessage>((resolve, reject) => {
				resolveFinal = resolve;
				rejectFinal = reject;
			});
			// Avoid unhandledRejection if the consumer catches the iterator error and never awaits finalMessage().
			finalPromise.catch(() => {});

			const finishOk = (msg: ApiMessage) => {
				if (settled) return;
				settled = true;
				resolveFinal(msg);
			};
			const finishErr = (err: unknown) => {
				if (settled) return;
				settled = true;
				rejectFinal(err);
			};

			async function openResponse(): Promise<Response> {
				for (let attempt = 0; ; attempt++) {
					if (controller.signal.aborted) {
						throw new ClaudeError("the request was aborted", "other", null, { provider: "neuralwatt" });
					}
					const attemptCtrl = new AbortController();
					const forwardAbort = () => attemptCtrl.abort(controller.signal.reason);
					controller.signal.addEventListener("abort", forwardAbort, { once: true });
					const headerTimer = setTimeout(() => attemptCtrl.abort(new HeaderTimeoutError()), timeoutMs);
					let res: Response;
					try {
						res = await fetchFn(`${NEURALWATT_BASE_URL}/v1/chat/completions`, {
							method: "POST",
							headers,
							body: payload,
							signal: attemptCtrl.signal,
						});
					} catch (err) {
						clearTimeout(headerTimer);
						controller.signal.removeEventListener("abort", forwardAbort);
						if (controller.signal.aborted) {
							throw new ClaudeError("the request was aborted", "other", null, { cause: err, provider: "neuralwatt" });
						}
						const isTimeout =
							attemptCtrl.signal.reason instanceof HeaderTimeoutError ||
							(err instanceof Error && err.name === "TimeoutError");
						const classified = isTimeout
							? new ClaudeError("the API didn't respond in time", "timeout", null, {
									cause: err,
									provider: "neuralwatt",
								})
							: new ClaudeError(
									`can't reach the API: ${err instanceof Error ? err.message : String(err)}`,
									"network",
									null,
									{ cause: err, provider: "neuralwatt" },
								);
						if (attempt < maxRetries) {
							log?.debug("neuralwatt retrying after transport error", { attempt: attempt + 1, kind: classified.kind });
							await sleep(retryDelayMs * 2 ** attempt, controller.signal);
							continue;
						}
						throw classified;
					}
					clearTimeout(headerTimer);
					// Keep controller.signal wired to attemptCtrl while the streaming body is read.
					if (res.ok) return res;

					controller.signal.removeEventListener("abort", forwardAbort);
					const requestId = res.headers.get("x-request-id");
					let rawBody: RawErrorPayload | null = null;
					try {
						const text = await res.text();
						rawBody = parseJsonObject(text) as RawErrorPayload | null;
					} catch {
						// Ignore unreadable error bodies; status still classifies the error.
					}
					const { error, retryable } = classifyHttpError(res.status, res.headers, rawBody, requestId);
					if (retryable && attempt < maxRetries) {
						const waitMs = retryAfterMs(res.headers) ?? retryDelayMs * 2 ** attempt;
						log?.debug("neuralwatt retrying after HTTP error", {
							attempt: attempt + 1,
							status: res.status,
							waitMs,
						});
						await sleep(waitMs, controller.signal);
						continue;
					}
					throw error;
				}
			}

			async function* iterate(): AsyncGenerator<StreamEvent, void, void> {
				try {
					const res = await openResponse();
					const requestId = res.headers.get("x-request-id");
					const resolvedModel = str(res.headers.get("x-nw-resolved-model"));
					const serviceTier = str(res.headers.get("x-nw-service-tier"));
					if (!res.body) {
						throw new ClaudeError(ENDED_EARLY, "network", null, { provider: "neuralwatt", requestId });
					}

					const reader = res.body.getReader();
					const decoder = new TextDecoder("utf-8");
					let buffer = "";
					let messageStarted = false;
					let gotDone = false;
					let messageId = requestId ? `chatcmpl-${requestId}` : "chatcmpl-neuralwatt";
					let model = params.model;
					let stopReason: ApiMessage["stop_reason"] = null;
					let usage = zeroUsage();

					let requestCostUsd: number | null = null;
					let cacheSavingsUsd: number | null = null;
					let allowanceRemainingUsd: number | null = null;
					let energyJoules: number | null = null;
					let energyKwh: number | null = null;
					let attributionMethod: string | null = null;
					let sawCostOrEnergy = false;

					let nextBlockIndex = 0;
					let openThinking: { index: number; text: string } | null = null;
					let openText: { index: number; text: string } | null = null;
					const openTools = new Map<number, OpenToolBlock>();
					const completedBlocks = new Map<number, ContentBlock>();

					const closeThinking = function* (): Generator<StreamEvent, void, void> {
						if (!openThinking) return;
						const b = openThinking;
						openThinking = null;
						completedBlocks.set(b.index, { type: "thinking", thinking: b.text, signature: "" } as ContentBlock);
						yield { type: "content_block_stop", index: b.index };
					};

					const closeText = function* (): Generator<StreamEvent, void, void> {
						if (!openText) return;
						const b = openText;
						openText = null;
						completedBlocks.set(b.index, { type: "text", text: b.text, citations: null } as ContentBlock);
						yield { type: "content_block_stop", index: b.index };
					};

					const processLine = function* (rawLine: string): Generator<StreamEvent, boolean, void> {
						const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
						if (line === "") return false;
						if (line.startsWith(":")) {
							if (line.startsWith(": cost ")) {
								const obj = parseJsonObject(line.slice(7));
								if (obj) {
									sawCostOrEnergy = true;
									requestCostUsd = nonNeg(obj.request_cost_usd);
									cacheSavingsUsd = nonNeg(obj.cache_savings_usd);
									allowanceRemainingUsd = nonNeg(obj.allowance_remaining_usd);
								}
							} else if (line.startsWith(": energy ")) {
								const obj = parseJsonObject(line.slice(9));
								if (obj) {
									sawCostOrEnergy = true;
									energyJoules = nonNeg(obj.energy_joules);
									energyKwh = nonNeg(obj.energy_kwh);
									attributionMethod = str(obj.attribution_method);
								}
							}
							return false;
						}
						if (!line.startsWith("data:")) return false;
						const data = line.slice(5).trim();
						if (data === "" || data === "[DONE]") {
							if (data === "[DONE]") gotDone = true;
							return data === "[DONE]";
						}
						let parsed: RawChunk;
						try {
							parsed = JSON.parse(data) as RawChunk;
						} catch (err) {
							throw new ClaudeError("the API sent an event that isn't valid JSON", "network", null, {
								cause: err,
								provider: "neuralwatt",
								requestId,
							});
						}
						if (parsed.error && typeof parsed.error === "object") {
							const type = str(parsed.error.type);
							const code = str(parsed.error.code);
							const msg = str(parsed.error.message) ?? "Neuralwatt stream error";
							throw new ClaudeError(msg, classifyStreamError(type, code), null, {
								provider: "neuralwatt",
								requestId,
							});
						}

						if (typeof parsed.id === "string" && parsed.id !== "") messageId = parsed.id;
						if (typeof parsed.model === "string" && parsed.model !== "") model = parsed.model;

						if (!messageStarted) {
							messageStarted = true;
							yield {
								type: "message_start",
								message: {
									id: messageId,
									type: "message",
									role: "assistant",
									content: [],
									model,
									stop_reason: null,
									stop_sequence: null,
									stop_details: null,
									container: null,
									diagnostics: null,
									usage,
								} as ApiMessage,
							};
						}

						if (parsed.usage && typeof parsed.usage === "object") {
							usage = mapUsage(parsed.usage, serviceTier);
						}

						const choice = Array.isArray(parsed.choices) ? parsed.choices[0] : undefined;
						if (!choice) return false;
						const delta = choice.delta;
						if (delta && typeof delta === "object") {
							const reasoningDelta =
								typeof delta.reasoning_content === "string" && delta.reasoning_content !== ""
									? delta.reasoning_content
									: typeof delta.reasoning === "string" && delta.reasoning !== ""
										? delta.reasoning
										: null;
							if (reasoningDelta !== null) {
								if (!openThinking) {
									yield* closeText();
									const idx = nextBlockIndex++;
									openThinking = { index: idx, text: "" };
									yield {
										type: "content_block_start",
										index: idx,
										content_block: { type: "thinking", thinking: "", signature: "" } as ContentBlock,
									};
								}
								openThinking.text += reasoningDelta;
								yield {
									type: "content_block_delta",
									index: openThinking.index,
									delta: { type: "thinking_delta", thinking: reasoningDelta },
								};
							}

							if (typeof delta.content === "string" && delta.content !== "") {
								if (!openText) {
									yield* closeThinking();
									const idx = nextBlockIndex++;
									openText = { index: idx, text: "" };
									yield {
										type: "content_block_start",
										index: idx,
										content_block: { type: "text", text: "", citations: null } as ContentBlock,
									};
								}
								openText.text += delta.content;
								yield {
									type: "content_block_delta",
									index: openText.index,
									delta: { type: "text_delta", text: delta.content },
								};
							}

							if (Array.isArray(delta.tool_calls)) {
								for (const tc of delta.tool_calls) {
									const tcIdx = typeof tc.index === "number" && Number.isInteger(tc.index) ? tc.index : 0;
									let tool = openTools.get(tcIdx);
									if (!tool) {
										yield* closeThinking();
										yield* closeText();
										const blockIndex = nextBlockIndex++;
										const id = str(tc.id) ?? `call_${tcIdx}`;
										const name = str(tc.function?.name) ?? "";
										tool = { blockIndex, id, name, argsJson: "" };
										openTools.set(tcIdx, tool);
										yield {
											type: "content_block_start",
											index: blockIndex,
											content_block: { type: "tool_use", id, name, input: {} } as ContentBlock,
										};
									} else {
										if (str(tc.id)) tool.id = tc.id as string;
										if (str(tc.function?.name)) tool.name = tc.function?.name as string;
									}
									if (typeof tc.function?.arguments === "string" && tc.function.arguments !== "") {
										tool.argsJson += tc.function.arguments;
										yield {
											type: "content_block_delta",
											index: tool.blockIndex,
											delta: { type: "input_json_delta", partial_json: tc.function.arguments },
										};
									}
								}
							}
						}

						if (choice.finish_reason !== null && choice.finish_reason !== undefined) {
							stopReason = mapFinishReason(choice.finish_reason);
						}
						return false;
					};

					try {
						while (true) {
							const { value, done } = await reader.read();
							if (done) break;
							buffer += decoder.decode(value, { stream: true });
							let nl = buffer.indexOf("\n");
							while (nl !== -1) {
								const line = buffer.slice(0, nl);
								buffer = buffer.slice(nl + 1);
								const stop = yield* processLine(line);
								if (stop) break;
								nl = buffer.indexOf("\n");
							}
							if (gotDone) break;
						}
						buffer += decoder.decode();
						if (!gotDone && buffer !== "") {
							for (const line of buffer.split("\n")) {
								const stop = yield* processLine(line);
								if (stop) break;
							}
						}
					} catch (err) {
						if (err instanceof ClaudeError) throw err;
						if (controller.signal.aborted) {
							throw new ClaudeError("the request was aborted", "other", null, {
								cause: err,
								provider: "neuralwatt",
								requestId,
							});
						}
						throw new ClaudeError(
							`stream error: ${err instanceof Error ? err.message : String(err)}`,
							"network",
							null,
							{ cause: err, provider: "neuralwatt", requestId },
						);
					} finally {
						reader.cancel().catch(() => {});
					}

					if (!messageStarted || (!gotDone && stopReason === null)) {
						throw new ClaudeError(ENDED_EARLY, "network", null, { provider: "neuralwatt", requestId });
					}

					yield* closeThinking();
					yield* closeText();
					for (const tool of [...openTools.values()].sort((a, b) => a.blockIndex - b.blockIndex)) {
						completedBlocks.set(tool.blockIndex, {
							type: "tool_use",
							id: tool.id,
							name: tool.name,
							input: parseToolInput(tool.argsJson),
						} as ContentBlock);
						yield { type: "content_block_stop", index: tool.blockIndex };
					}

					const finalStop: ApiMessage["stop_reason"] = stopReason ?? "end_turn";
					const neuralwatt: NeuralwattUsage | undefined =
						sawCostOrEnergy || resolvedModel || serviceTier
							? {
									requestCostUsd,
									cacheSavingsUsd,
									allowanceRemainingUsd,
									energyJoules,
									energyKwh,
									attributionMethod,
									resolvedModel,
									serviceTier,
								}
							: undefined;

					yield {
						type: "message_delta",
						delta: { stop_reason: finalStop, stop_sequence: null },
						usage: {
							input_tokens: usage.input_tokens,
							output_tokens: usage.output_tokens,
							cache_creation_input_tokens: usage.cache_creation_input_tokens,
							cache_read_input_tokens: usage.cache_read_input_tokens,
							server_tool_use: null,
							...(neuralwatt ? { neuralwatt } : {}),
						},
					} as unknown as StreamEvent;
					yield { type: "message_stop" };

					const content = [...completedBlocks.entries()].sort((a, b) => a[0] - b[0]).map(([, block]) => block);
					finishOk({
						id: messageId,
						type: "message",
						role: "assistant",
						content,
						model,
						stop_reason: finalStop,
						stop_sequence: null,
						stop_details: null,
						container: null,
						diagnostics: null,
						usage,
					} as ApiMessage);
				} catch (err) {
					finishErr(err);
					throw err;
				}
			}

			return {
				[Symbol.asyncIterator]: () => iterate(),
				finalMessage: () => finalPromise,
				abort: () => controller.abort(),
			};
		},
	};
}
