// SPDX-License-Identifier: AGPL-3.0-or-later
import { describe, expect, it } from "vitest";
import { buildParams, ClaudeRunner, parseNeuralwattUsage } from "../src/claude.js";
import { parseConfig } from "../src/config.js";
import type { WebTools } from "../src/exa.js";
import { createNeuralwattTransport, toChatCompletionParams } from "../src/neuralwatt.js";
import type { CallCostMeta, MessageParam, ToolStatus, Usage } from "../src/types.js";
import { quietLog } from "./helpers.js";

const BASE_TOML = `
owner_id = "1"
[model]
provider = "neuralwatt"
name = "deepseek-v4.1-flash"
effort = "high"
max_tokens = 4096
[tools]
provider = "exa"
[tools.web_search]
max_uses = 2
[tools.web_fetch]
max_uses = 2
`;

const ENV = {
	FLUXER_BOT_TOKEN: "100.secret",
	NEURALWATT_API_KEY: "nw_sk_test",
	EXA_API_KEY: "exa_test",
};

function nwConfig(extra = "") {
	return parseConfig(`${BASE_TOML}\n${extra}`, ENV);
}

function sseResponse(
	chunks: string[],
	headers: Record<string, string> = {
		"content-type": "text/event-stream; charset=utf-8",
		"x-request-id": "req-nw-1",
		"x-nw-resolved-model": "deepseek-ai/DeepSeek-V4.1-Flash",
		"x-nw-service-tier": "standard",
	},
): Response {
	const encoder = new TextEncoder();
	const body = new ReadableStream<Uint8Array>({
		start(controller) {
			for (const chunk of chunks) controller.enqueue(encoder.encode(chunk));
			controller.close();
		},
	});
	return new Response(body, { status: 200, headers });
}

function jsonResponse(status: number, body: unknown, headers: Record<string, string> = {}): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { "content-type": "application/json", ...headers },
	});
}

describe("toChatCompletionParams", () => {
	it("converts system prompt, text/image user messages, thinking/tool_calls assistant messages, tool results, and tools", () => {
		const loaded = nwConfig();
		const messages: MessageParam[] = [
			{
				role: "user",
				content: [
					{ type: "text", text: "[Context: DM]" },
					{ type: "text", text: "What is in this picture?" },
					{
						type: "image",
						source: { type: "base64", media_type: "image/png", data: "iVBORw0KGgo=" },
					},
				],
			},
			{
				role: "assistant",
				content: [
					{ type: "thinking", thinking: "Let me look it up.", signature: "sig" },
					{ type: "text", text: "Checking now." },
					{ type: "tool_use", id: "call_1", name: "web_search", input: { query: "test" }, caller: { type: "direct" } },
				],
			},
			{
				role: "user",
				content: [{ type: "tool_result", tool_use_id: "call_1", content: "[1] Result — https://example.com" }],
			},
			{
				role: "user",
				content: [
					{ type: "text", text: "Line one" },
					{ type: "text", text: "Line two" },
				],
			},
		];
		const req = toChatCompletionParams(buildParams(loaded, messages));
		expect(req.model).toBe("deepseek-v4.1-flash");
		expect(req.max_tokens).toBe(4096);
		expect(req.reasoning_effort).toBe("high");
		expect(req.stream).toBe(true);
		expect(req.stream_options).toEqual({ include_usage: true });
		expect(req.messages[0]).toEqual({ role: "system", content: loaded.systemPrompt });
		expect(req.messages[1]).toEqual({
			role: "user",
			content: [
				{ type: "text", text: "[Context: DM]" },
				{ type: "text", text: "What is in this picture?" },
				{ type: "image_url", image_url: { url: "data:image/png;base64,iVBORw0KGgo=" } },
			],
		});
		expect(req.messages[2]).toEqual({
			role: "assistant",
			content: "Checking now.",
			reasoning_content: "Let me look it up.",
			tool_calls: [{ id: "call_1", type: "function", function: { name: "web_search", arguments: '{"query":"test"}' } }],
		});
		expect(req.messages[3]).toEqual({
			role: "tool",
			tool_call_id: "call_1",
			content: "[1] Result — https://example.com",
		});
		// Text-only user turns flatten to a plain string for compatibility with text-only backends.
		expect(req.messages[4]).toEqual({ role: "user", content: "Line one\n\nLine two" });
		expect(req.tools).toHaveLength(2);
		expect(req.tools?.[0]).toMatchObject({ type: "function", function: { name: "web_search" } });
		expect(req.tools?.[1]).toMatchObject({ type: "function", function: { name: "web_fetch" } });
	});
});

describe("createNeuralwattTransport", () => {
	it("rejects an empty API key", () => {
		expect(() => createNeuralwattTransport("")).toThrow(/Neuralwatt API key is empty/);
	});

	it("streams reasoning, text, usage, and :energy/:cost SSE comments across arbitrary chunk splits", async () => {
		const loaded = nwConfig();
		let seenUrl = "";
		let seenHeaders: Record<string, string> = {};
		const rawSse = [
			'data: {"id":"chatcmpl-1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"role":"assistant"}}]}\n\n',
			'data: {"id":"chatcmpl-1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"reasoning":"Step 1."}}]}\n\n',
			'data: {"id":"chatcmpl-1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"reasoning_content":" Step 2."}}]}\n\n',
			'data: {"id":"chatcmpl-1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"content":"Hello "}}]}\n\n',
			'data: {"id":"chatcmpl-1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"content":"world!"}}]}\n\n',
			'data: {"id":"chatcmpl-1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n',
			'data: {"id":"chatcmpl-1","model":"deepseek-v4.1-flash","choices":[],"usage":{"prompt_tokens":604,"completion_tokens":57,"prompt_tokens_details":{"cached_tokens":256,"created_cache_tokens":256}}}\n\n',
			': energy {"energy_joules":0.72,"energy_kwh":2e-7,"attribution_method":"counter_exact"}\n\n',
			': cost {"request_cost_usd":0.000004,"cache_savings_usd":0.00001,"allowance_remaining_usd":24.99}\n\n',
			"data: [DONE]\n\n",
		].join("");
		// Slice into small arbitrary chunks to verify line buffering.
		const chunks: string[] = [];
		for (let i = 0; i < rawSse.length; i += 23) chunks.push(rawSse.slice(i, i + 23));

		const fakeFetch: typeof fetch = async (input, init) => {
			seenUrl = String(input);
			seenHeaders = (init?.headers ?? {}) as Record<string, string>;
			return sseResponse(chunks);
		};

		const transport = createNeuralwattTransport("nw_sk_secret", {
			version: "0.8.0",
			fetch: fakeFetch,
			maxRetries: 0,
			log: quietLog,
		});
		const runner = new ClaudeRunner({ loaded, transports: { neuralwatt: transport }, log: quietLog });
		const streamed: string[] = [];
		const recorded: Array<{ usage: Usage | null; model: string; meta: CallCostMeta | undefined }> = [];
		const res = await runner.run(
			[{ role: "user", content: "ping" }],
			{
				progress: { onText: (t) => streamed.push(t), onToolStatus: () => {} },
				onCallEnd: (u, m, meta) => recorded.push({ usage: u, model: m, meta }),
			},
			loaded,
			{ sessionId: "ses_abc123" },
		);

		expect(seenUrl).toBe("https://api.neuralwatt.com/v1/chat/completions");
		expect(seenHeaders.authorization).toBe("Bearer nw_sk_secret");
		expect(seenHeaders["user-agent"]).toBe("clanker/0.8.0");
		expect(seenHeaders["x-nw-conversation-id"]).toBe("ses_abc123");
		expect(res.stop).toBe("end_turn");
		expect(streamed.at(-1)).toBe("Hello world!");
		expect(res.content).toEqual([
			{ type: "thinking", thinking: "Step 1. Step 2.", signature: "" },
			{ type: "text", text: "Hello world!", citations: null },
		]);
		expect(recorded).toHaveLength(1);
		expect(recorded[0]?.usage).toMatchObject({
			input_tokens: 92, // 604 - 256 cached - 256 created
			output_tokens: 57,
			cache_read_input_tokens: 256,
			cache_creation_input_tokens: 256,
			cache_creation: { ephemeral_5m_input_tokens: 256, ephemeral_1h_input_tokens: 0 },
		});
		expect(recorded[0]?.meta).toEqual({
			reportedCost: 4,
			neuralwatt: {
				requestCostUsd: 0.000004,
				cacheSavingsUsd: 0.00001,
				allowanceRemainingUsd: 24.99,
				energyJoules: 0.72,
				energyKwh: 2e-7,
				attributionMethod: "counter_exact",
				resolvedModel: "deepseek-ai/DeepSeek-V4.1-Flash",
				serviceTier: "standard",
			},
		});
	});

	it("runs multi-tool Exa loops with streaming tool status and sums Neuralwatt and Exa costs", async () => {
		const loaded = nwConfig();
		let call = 0;
		const requestBodies: Array<Record<string, unknown>> = [];
		const fakeFetch: typeof fetch = async (_input, init) => {
			requestBodies.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
			call++;
			if (call === 1) {
				return sseResponse([
					'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"reasoning":"Need search."}}]}\n\n',
					'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"web_search","arguments":"{\\"query\\":"}}]}}]}\n\n',
					'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\\"fedora 45\\"}"}}]}}]}\n\n',
					'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}\n\n',
					'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[],"usage":{"prompt_tokens":200,"completion_tokens":40}}\n\n',
					': cost {"request_cost_usd":0.000006}\n\n',
					"data: [DONE]\n\n",
				]);
			}
			return sseResponse([
				'data: {"id":"c2","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"content":"Fedora 45 shipped [1]."}}]}\n\n',
				'data: {"id":"c2","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n',
				'data: {"id":"c2","model":"deepseek-v4.1-flash","choices":[],"usage":{"prompt_tokens":400,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":200}}}\n\n',
				': cost {"request_cost_usd":0.000005}\n\n',
				"data: [DONE]\n\n",
			]);
		};
		const webTools: WebTools = {
			async search(query) {
				expect(query).toBe("fedora 45");
				return {
					cost: 7_000,
					results: [
						{ url: "https://fedoraproject.org/", title: "Fedora", publishedDate: "2026-10-27", snippet: "Released." },
					],
				};
			},
			async fetch() {
				throw new Error("unused");
			},
		};
		const statuses: Array<ToolStatus | null> = [];
		const metas: Array<CallCostMeta | undefined> = [];
		const transport = createNeuralwattTransport("nw_sk_secret", { fetch: fakeFetch, maxRetries: 0, log: quietLog });
		const runner = new ClaudeRunner({ loaded, transports: { neuralwatt: transport }, webTools, log: quietLog });
		const res = await runner.run(
			[{ role: "user", content: "News on Fedora 45?" }],
			{
				progress: { onText: () => {}, onToolStatus: (s) => statuses.push(s) },
				onCallEnd: (_u, _m, meta) => metas.push(meta),
			},
			loaded,
		);

		expect(res.stop).toBe("end_turn");
		expect(statuses).toContainEqual({ tool: "web_search", query: "fedora 45" });
		expect(statuses.at(-1)).toBeNull();
		expect(metas[0]).toMatchObject({ reportedCost: 6, webSearches: 1, webCost: 7_000 });
		expect(metas[1]).toMatchObject({ reportedCost: 5 });
		// Round 2 sent assistant reasoning_content + tool_calls and role: "tool" result back.
		const secondMsgs = requestBodies[1]?.messages as Array<Record<string, unknown>>;
		expect(secondMsgs[2]).toMatchObject({ role: "assistant", reasoning_content: "Need search." });
		expect(secondMsgs[3]).toMatchObject({ role: "tool", tool_call_id: "call_a" });
	});

	it("handles zero cost without unpriced warning, and omits reportedCost when :cost is absent", async () => {
		const loaded = nwConfig();
		const callMetas: Array<CallCostMeta | undefined> = [];
		let n = 0;
		const fakeFetch: typeof fetch = async () => {
			n++;
			if (n === 1) {
				return sseResponse([
					'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"content":"free"},"finish_reason":"stop"}]}\n\n',
					'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1}}\n\n',
					': cost {"request_cost_usd":0}\n\n',
					"data: [DONE]\n\n",
				]);
			}
			return sseResponse([
				'data: {"id":"c2","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"content":"unpriced"},"finish_reason":"stop"}]}\n\n',
				'data: {"id":"c2","model":"deepseek-v4.1-flash","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1}}\n\n',
				': energy {"energy_joules":1.2,"energy_kwh":3.3e-7}\n\n',
				"data: [DONE]\n\n",
			]);
		};
		const transport = createNeuralwattTransport("nw_sk_secret", { fetch: fakeFetch, maxRetries: 0, log: quietLog });
		const runner = new ClaudeRunner({ loaded, transports: { neuralwatt: transport }, log: quietLog });
		for (let i = 0; i < 2; i++) {
			await runner.run(
				[{ role: "user", content: "hi" }],
				{
					progress: { onText: () => {}, onToolStatus: () => {} },
					onCallEnd: (_u, _m, meta) => callMetas.push(meta),
				},
				loaded,
			);
		}
		expect(callMetas[0]?.reportedCost).toBe(0);
		expect(callMetas[1]?.reportedCost).toBeUndefined();
		expect(callMetas[1]?.neuralwatt?.energyJoules).toBe(1.2);
	});

	it("classifies HTTP and in-stream errors, retries transient 503s, and honors x-should-retry: false", async () => {
		const loaded = nwConfig();
		const runWith = async (responses: Response[], maxRetries = 0) => {
			let attempts = 0;
			const fakeFetch: typeof fetch = async () => {
				attempts++;
				return responses.shift()!;
			};
			const transport = createNeuralwattTransport("nw_sk_secret", {
				fetch: fakeFetch,
				maxRetries,
				retryDelayMs: 1,
				log: quietLog,
			});
			const runner = new ClaudeRunner({
				loaded,
				transports: { neuralwatt: transport },
				retryDelayMs: 1,
				log: quietLog,
			});
			let caught: unknown;
			try {
				await runner.run(
					[{ role: "user", content: "hi" }],
					{ progress: { onText: () => {}, onToolStatus: () => {} }, onCallEnd: () => {} },
					loaded,
				);
			} catch (err) {
				caught = err;
			}
			return { caught, attempts };
		};

		expect(
			(await runWith([jsonResponse(401, { error: { type: "authentication_error", message: "bad key" } })])).caught,
		).toMatchObject({ provider: "neuralwatt", kind: "auth", status: 401 });

		expect(
			(
				await runWith([
					jsonResponse(
						402,
						{ error: { type: "billing_error", code: "credit_balance_exhausted", message: "out of budget" } },
						{ "x-api-key-allowance-exceeded": "true" },
					),
				])
			).caught,
		).toMatchObject({ provider: "neuralwatt", kind: "spend_limit", status: 402 });

		// Non-retryable 429 (x-should-retry: false) must not retry even with maxRetries = 2.
		const nonRetryable = await runWith(
			[
				jsonResponse(
					429,
					{ error: { type: "rate_limit_error", code: "tpm_uncached_request_too_large", retryable: false } },
					{ "x-should-retry": "false" },
				),
			],
			2,
		);
		expect(nonRetryable.attempts).toBe(1);
		expect(nonRetryable.caught).toMatchObject({ provider: "neuralwatt", kind: "rate_limited", status: 429 });

		// Retryable 503 retries and succeeds.
		let retried = 0;
		const retryFetch: typeof fetch = async () => {
			retried++;
			if (retried === 1) return jsonResponse(503, { error: { type: "server_error", message: "busy" } });
			return sseResponse([
				'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\n',
				'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":1}}\n\n',
				': cost {"request_cost_usd":0.000001}\n\n',
				"data: [DONE]\n\n",
			]);
		};
		const retryRunner = new ClaudeRunner({
			loaded,
			transports: {
				neuralwatt: createNeuralwattTransport("nw_sk_secret", {
					fetch: retryFetch,
					maxRetries: 2,
					retryDelayMs: 1,
					log: quietLog,
				}),
			},
			log: quietLog,
		});
		const ok = await retryRunner.run(
			[{ role: "user", content: "hi" }],
			{ progress: { onText: () => {}, onToolStatus: () => {} }, onCallEnd: () => {} },
			loaded,
		);
		expect(retried).toBe(2);
		expect(ok.stop).toBe("end_turn");

		// In-stream error (e.g. flex hold refused).
		const inStream = await runWith([
			sseResponse(['data: {"error":{"type":"rate_limit_error","message":"flex hold queue full"}}\n\n']),
		]);
		expect(inStream.caught).toMatchObject({ provider: "neuralwatt", kind: "rate_limited", status: null });

		// Truncated stream without [DONE] or finish_reason triggers network error (and runner retries once).
		const truncated = await runWith([
			sseResponse([
				'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"role":"assistant"}}]}\n\n',
			]),
			sseResponse([
				'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"role":"assistant"}}]}\n\n',
			]),
		]);
		expect(truncated.caught).toMatchObject({ provider: "neuralwatt", kind: "network", status: null });

		// Invalid JSON event never quotes raw body text.
		const badJson = await runWith([
			sseResponse(["data: {SECRET_ANSWER_TEXT\n\n"]),
			sseResponse(["data: {SECRET_ANSWER_TEXT\n\n"]),
		]);
		expect(badJson.caught).toMatchObject({ provider: "neuralwatt", kind: "network" });
		expect(String((badJson.caught as Error).message)).not.toContain("SECRET_ANSWER_TEXT");
	});

	it("does not allow custom headers to override authorization", async () => {
		const loaded = nwConfig();
		let auth = "";
		const fakeFetch: typeof fetch = async (_input, init) => {
			auth = ((init?.headers ?? {}) as Record<string, string>).authorization ?? "";
			return sseResponse([
				'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\n',
				'data: {"id":"c1","model":"deepseek-v4.1-flash","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":1}}\n\n',
				"data: [DONE]\n\n",
			]);
		};
		const transport = createNeuralwattTransport("nw_real_key", { fetch: fakeFetch, maxRetries: 0 });
		const s = transport.stream(buildParams(loaded, [{ role: "user", content: "hi" }]), {
			headers: { Authorization: "Bearer spoofed", "x-nw-conversation-id": "ses_1" },
		});
		for await (const _ev of s) {
			// drain
		}
		await s.finalMessage();
		expect(auth).toBe("Bearer nw_real_key");
	});
});

describe("parseNeuralwattUsage", () => {
	it("extracts Neuralwatt metadata and ignores absent or non-object payloads", () => {
		expect(parseNeuralwattUsage(null)).toBeNull();
		expect(parseNeuralwattUsage({})).toBeNull();
		expect(
			parseNeuralwattUsage({
				neuralwatt: {
					requestCostUsd: 0.000015,
					cacheSavingsUsd: 0.0001,
					allowanceRemainingUsd: 24.99,
					energyJoules: 5.57,
					energyKwh: 1.549e-6,
					attributionMethod: "counter_prorated",
					resolvedModel: "moonshotai/Kimi-K3.1-Pro",
					serviceTier: "standard",
				},
			}),
		).toEqual({
			requestCostUsd: 0.000015,
			cacheSavingsUsd: 0.0001,
			allowanceRemainingUsd: 24.99,
			energyJoules: 5.57,
			energyKwh: 1.549e-6,
			attributionMethod: "counter_prorated",
			resolvedModel: "moonshotai/Kimi-K3.1-Pro",
			serviceTier: "standard",
		});
	});
});
