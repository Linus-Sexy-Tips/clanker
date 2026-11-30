// SPDX-License-Identifier: AGPL-3.0-or-later
// Exa web search and fetch client: plain HTTPS JSON calls over Node's built-in fetch,
// with domain filtering, context-safe truncation, and actual cost extraction from costDollars.

import { SEARCH_RESULT_TOKENS } from "./config.js";
import type { Logger, Micros } from "./types.js";

/** Fixed, so environment variables can't redirect requests. */
const EXA_BASE_URL = "https://api.exa.ai";
/** Up to 10 stays inside Exa's base search price (US$0.007 for type "auto"). */
const EXA_SEARCH_RESULTS = 8;
/** Per-result highlight cap; keeps an 8-result response comfortably inside SEARCH_RESULT_TOKENS. */
const EXA_HIGHLIGHT_CHARS = 1000;
/** Caps on result metadata so adversarial titles or URLs cannot blow the prompt budget. */
const MAX_RESULT_TITLE_CHARS = 200;
const MAX_RESULT_URL_CHARS = 2048;
/** Fallback list prices (USD) used only if a response omits costDollars.total. */
const EXA_SEARCH_FALLBACK_USD = 0.007;
const EXA_FETCH_FALLBACK_USD = 0.001;
/** Cached content up to 24 h old is returned immediately; older or uncached pages are crawled live. */
const EXA_FETCH_MAX_AGE_HOURS = 24;
const DEFAULT_TIMEOUT_MS = 20_000;
const MAX_EXA_CHARS = 1_000_000;

export type ExaErrorKind =
	| "auth"
	| "spend_limit"
	| "rate_limited"
	| "invalid_request"
	| "server"
	| "network"
	| "timeout";

export class ExaError extends Error {
	override name = "ExaError";
	readonly requestId: string | null;

	constructor(
		message: string,
		readonly kind: ExaErrorKind,
		readonly status: number | null,
		opts: { cause?: unknown; requestId?: string | null } = {},
	) {
		super(message, opts.cause === undefined ? undefined : { cause: opts.cause });
		this.requestId = opts.requestId ?? null;
	}
}

export interface WebSearchResultItem {
	url: string;
	title: string | null;
	publishedDate: string | null;
	snippet: string;
}

export interface WebSearchResponse {
	results: WebSearchResultItem[];
	cost: Micros;
}

export type WebFetchResponse =
	| { ok: true; url: string; title: string | null; text: string; cost: Micros }
	| { ok: false; error: string; cost: Micros };

export interface WebSearchCallOptions {
	allowedDomains: readonly string[];
	blockedDomains: readonly string[];
	country?: string;
	signal?: AbortSignal;
}

export interface WebFetchCallOptions {
	maxContentTokens: number;
	allowedDomains: readonly string[];
	blockedDomains: readonly string[];
	signal?: AbortSignal;
}

/** Thin seam over the Exa API so tests can fake web search and fetch without network access. */
export interface WebTools {
	search(query: string, opts: WebSearchCallOptions): Promise<WebSearchResponse>;
	fetch(url: string, opts: WebFetchCallOptions): Promise<WebFetchResponse>;
}

export interface ExaClientOptions {
	userAgent?: string;
	timeoutMs?: number;
	fetch?: typeof fetch;
	log?: Logger;
}

// ---------------------------------------------------------------- URL and domain filtering

/**
 * Validates a URL for web_fetch and checks allowed/blocked domain rules before contacting Exa.
 * Rejects non-http(s) URLs and URLs carrying embedded credentials.
 */
export function checkFetchUrl(
	raw: string,
	allowedDomains: readonly string[],
	blockedDomains: readonly string[],
): { ok: true; url: string } | { ok: false; reason: string } {
	let parsed: URL;
	try {
		parsed = new URL(raw.trim());
	} catch {
		return { ok: false, reason: "Invalid URL: must be an http:// or https:// URL." };
	}
	if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) {
		return { ok: false, reason: "Invalid URL: only http:// and https:// URLs are supported." };
	}
	if (parsed.username !== "" || parsed.password !== "") {
		return { ok: false, reason: "Invalid URL: URLs with embedded credentials aren't allowed." };
	}
	if (parsed.href.length > MAX_RESULT_URL_CHARS) {
		return { ok: false, reason: "Invalid URL: URL is too long." };
	}
	if (allowedDomains.length > 0 && !allowedDomains.some((rule) => matchesDomainRule(parsed, rule))) {
		return { ok: false, reason: "Fetching that domain is not allowed." };
	}
	if (blockedDomains.length > 0 && blockedDomains.some((rule) => matchesDomainRule(parsed, rule))) {
		return { ok: false, reason: "Fetching that domain is not allowed." };
	}
	return { ok: true, url: parsed.href };
}

/**
 * Decodes valid percent-encoded sequences, resolves dot segments (such as `/%2e%2e/admin`),
 * and collapses repeated slashes while preserving case sensitivity for URL paths.
 */
function canonicalizePath(rawPath: string): string {
	const decode = (input: string) =>
		input.replace(/(?:%[0-9a-fA-F]{2})+/g, (seq) => {
			try {
				return decodeURIComponent(seq);
			} catch {
				return seq;
			}
		});
	const decoded = decode(rawPath).replace(/\/+/g, "/");
	let resolved: string;
	try {
		resolved = new URL(decoded.startsWith("/") ? decoded : `/${decoded}`, "http://x").pathname;
	} catch {
		resolved = decoded;
	}
	return decode(resolved).replace(/\/+/g, "/").replace(/\/+$/, "") || "/";
}

/** Matches `example.com`, `*.example.com`, Unicode IDNs, or `example.com/path` against a parsed URL. */
export function matchesDomainRule(url: URL, rawRule: string): boolean {
	const cleaned = rawRule
		.trim()
		.replace(/^https?:\/\//i, "")
		.replace(/^\*\./, "");
	if (!cleaned) return false;
	let parsedRule: URL;
	try {
		parsedRule = new URL(`http://${cleaned}`);
	} catch {
		return false;
	}
	const ruleHost = parsedRule.hostname.toLowerCase().replace(/\.$/, "");
	if (!ruleHost) return false;
	const host = url.hostname.toLowerCase().replace(/\.$/, "");
	if (host !== ruleHost && !host.endsWith(`.${ruleHost}`)) return false;
	if (!cleaned.includes("/")) return true;
	const rulePath = canonicalizePath(parsedRule.pathname);
	if (rulePath === "/") return true;
	const path = canonicalizePath(url.pathname);
	return path === rulePath || path.startsWith(`${rulePath}/`);
}

function capTitle(raw: unknown): string | null {
	const text = str(raw);
	if (!text) return null;
	const single = text
		.replace(/[\r\n\t]+/g, " ")
		.replace(/ {2,}/g, " ")
		.trim();
	if (!single) return null;
	return single.length > MAX_RESULT_TITLE_CHARS ? `${single.slice(0, MAX_RESULT_TITLE_CHARS - 1).trimEnd()}…` : single;
}

// ---------------------------------------------------------------- truncation and cost

/** Truncates UTF-8 text to at most `maxBytes` bytes without splitting a multi-byte character. */
export function truncateUtf8Bytes(text: string, maxBytes: number): string {
	if (Buffer.byteLength(text, "utf8") <= maxBytes) return text;
	const suffix = "\n\n[Truncated]";
	const suffixBytes = Buffer.byteLength(suffix, "utf8");
	const budget = Math.max(0, maxBytes - suffixBytes);
	const buf = Buffer.from(text, "utf8");
	let end = Math.min(buf.length, budget);
	// Step back past any UTF-8 continuation bytes (10xxxxxx) and the incomplete lead byte, if any.
	while (end > 0 && ((buf[end] ?? 0) & 0xc0) === 0x80) end--;
	return `${buf.subarray(0, end).toString("utf8").trimEnd()}${suffix}`;
}

function microsFromDollars(reported: unknown, fallbackUsd: number): Micros {
	const dollars = typeof reported === "number" && Number.isFinite(reported) && reported >= 0 ? reported : fallbackUsd;
	return dollars === 0 ? 0 : Math.ceil(dollars * 1_000_000 - 1e-6);
}

// ---------------------------------------------------------------- HTTP client

interface RawExaResult {
	url?: unknown;
	title?: unknown;
	publishedDate?: unknown;
	text?: unknown;
	highlights?: unknown;
}

interface RawExaStatus {
	id?: unknown;
	status?: unknown;
	error?: { tag?: unknown; httpStatusCode?: unknown } | null;
}

interface RawExaBody {
	requestId?: unknown;
	results?: unknown;
	statuses?: unknown;
	costDollars?: { total?: unknown } | null;
	error?: unknown;
	tag?: unknown;
}

function classifyHttpError(status: number, body: RawExaBody | null, requestId: string | null): ExaError {
	const detail = typeof body?.error === "string" && body.error ? body.error : `Exa API error (HTTP ${status})`;
	let kind: ExaErrorKind;
	if (status === 401 || status === 403) kind = "auth";
	else if (status === 402) kind = "spend_limit";
	else if (status === 429) kind = "rate_limited";
	else if (status === 400 || status === 422) kind = "invalid_request";
	else if (status >= 500) kind = "server";
	else kind = "network";
	return new ExaError(detail, kind, status, { requestId });
}

function str(v: unknown): string | null {
	return typeof v === "string" && v.trim() !== "" ? v.trim() : null;
}

function mergeSignals(timeoutMs: number, external?: AbortSignal): AbortSignal {
	const timer = AbortSignal.timeout(timeoutMs);
	return external ? AbortSignal.any([timer, external]) : timer;
}

/** Real Exa client using Node's built-in fetch against https://api.exa.ai. */
export function createExaWebTools(apiKey: string, opts: ExaClientOptions = {}): WebTools {
	if (!apiKey) throw new Error("createExaWebTools: the Exa API key is empty");
	const fetchFn = opts.fetch ?? globalThis.fetch;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;
	const userAgent = opts.userAgent ?? "clanker";
	const log = opts.log;

	async function post(path: "/search" | "/contents", payload: Record<string, unknown>, signal?: AbortSignal) {
		const started = Date.now();
		let res: Response;
		try {
			res = await fetchFn(`${EXA_BASE_URL}${path}`, {
				method: "POST",
				headers: {
					"x-api-key": apiKey,
					"content-type": "application/json",
					"user-agent": userAgent,
				},
				body: JSON.stringify(payload),
				signal: mergeSignals(timeoutMs, signal),
			});
		} catch (err) {
			const isTimeout = err instanceof Error && (err.name === "TimeoutError" || err.name === "AbortError");
			throw new ExaError(
				isTimeout
					? "Exa didn't respond in time"
					: `can't reach Exa: ${err instanceof Error ? err.message : String(err)}`,
				isTimeout ? "timeout" : "network",
				null,
				{ cause: err },
			);
		}

		const headerReqId = res.headers.get("x-request-id");
		let body: RawExaBody | null = null;
		try {
			const parsed = (await res.json()) as unknown;
			if (typeof parsed === "object" && parsed !== null) body = parsed as RawExaBody;
		} catch (err) {
			if (!res.ok) throw classifyHttpError(res.status, null, headerReqId);
			throw new ExaError("Exa returned a response that isn't valid JSON", "network", res.status, {
				cause: err,
				requestId: headerReqId,
			});
		}
		const requestId = str(body?.requestId) ?? headerReqId;
		if (!res.ok) throw classifyHttpError(res.status, body, requestId);
		if (!body) throw new ExaError("Exa returned an empty response", "network", res.status, { requestId });
		log?.debug("exa call", { path, status: res.status, requestId, durationMs: Date.now() - started });
		return body;
	}

	return {
		async search(query, callOpts) {
			const payload: Record<string, unknown> = {
				query,
				type: "auto",
				numResults: EXA_SEARCH_RESULTS,
				...(callOpts.allowedDomains.length > 0 ? { includeDomains: [...callOpts.allowedDomains] } : {}),
				...(callOpts.blockedDomains.length > 0 ? { excludeDomains: [...callOpts.blockedDomains] } : {}),
				...(callOpts.country ? { userLocation: callOpts.country } : {}),
				contents: { highlights: { maxCharacters: EXA_HIGHLIGHT_CHARS } },
			};
			const body = await post("/search", payload, callOpts.signal);
			const cost = microsFromDollars(body.costDollars?.total, EXA_SEARCH_FALLBACK_USD);
			const rawResults = Array.isArray(body.results) ? (body.results as RawExaResult[]) : [];
			const results: WebSearchResultItem[] = [];
			// Keep total result size strictly inside SEARCH_RESULT_TOKENS (2 UTF-8 bytes per estimated token).
			let remainingBytes = SEARCH_RESULT_TOKENS * 2;
			for (const item of rawResults) {
				if (results.length >= EXA_SEARCH_RESULTS || remainingBytes <= 0) break;
				const rawUrl = str(item.url);
				if (!rawUrl) continue;
				const urlCheck = checkFetchUrl(rawUrl, callOpts.allowedDomains, callOpts.blockedDomains);
				if (!urlCheck.ok) continue;
				const url = urlCheck.url;
				const title = capTitle(item.title);
				const publishedRaw = str(item.publishedDate);
				const publishedDate = publishedRaw ? publishedRaw.slice(0, 10) : null;
				const headerBytes =
					Buffer.byteLength(url, "utf8") + Buffer.byteLength(title ?? "", "utf8") + (publishedDate ? 14 : 0) + 24;
				if (headerBytes > remainingBytes) continue;
				remainingBytes -= headerBytes;
				const highlights = Array.isArray(item.highlights)
					? item.highlights.filter((h): h is string => typeof h === "string" && h.trim() !== "")
					: [];
				const rawSnippet = (highlights.length > 0 ? highlights.join("\n…\n") : (str(item.text) ?? "")).trim();
				const snippet = remainingBytes > 100 ? truncateUtf8Bytes(rawSnippet, remainingBytes) : "";
				remainingBytes = Math.max(0, remainingBytes - Buffer.byteLength(snippet, "utf8") - 8);
				results.push({ url, title, publishedDate, snippet });
			}
			return { results, cost };
		},

		async fetch(url, callOpts) {
			const checked = checkFetchUrl(url, callOpts.allowedDomains, callOpts.blockedDomains);
			if (!checked.ok) return { ok: false, error: checked.reason, cost: 0 };
			const maxBytes = callOpts.maxContentTokens * 2;
			const payload: Record<string, unknown> = {
				urls: [checked.url],
				text: { maxCharacters: Math.min(MAX_EXA_CHARS, maxBytes) },
				maxAgeHours: EXA_FETCH_MAX_AGE_HOURS,
			};
			const body = await post("/contents", payload, callOpts.signal);
			const rawResults = Array.isArray(body.results) ? (body.results as RawExaResult[]) : [];
			const rawStatuses = Array.isArray(body.statuses) ? (body.statuses as RawExaStatus[]) : [];
			const first = rawResults[0];
			const status = rawStatuses[0];
			const text = first ? str(first.text) : null;
			if (!first || !text) {
				const cost = microsFromDollars(body.costDollars?.total, 0);
				const errTag = str(status?.error?.tag);
				const errCode = typeof status?.error?.httpStatusCode === "number" ? status.error.httpStatusCode : null;
				const detail =
					errTag && errCode ? `${errTag}, HTTP ${errCode}` : (errTag ?? (errCode ? `HTTP ${errCode}` : null));
				return {
					ok: false,
					error: detail ? `Couldn't fetch that page (${detail}).` : "Couldn't extract text from that page.",
					cost,
				};
			}
			const cost = microsFromDollars(body.costDollars?.total, EXA_FETCH_FALLBACK_USD);
			const finalRawUrl = str(first.url) ?? checked.url;
			const finalChecked = checkFetchUrl(finalRawUrl, callOpts.allowedDomains, callOpts.blockedDomains);
			if (!finalChecked.ok) return { ok: false, error: finalChecked.reason, cost };
			const title = capTitle(first.title);
			const headerBytes = Buffer.byteLength(finalChecked.url, "utf8") + Buffer.byteLength(title ?? "", "utf8") + 32;
			const bodyBudget = Math.max(0, maxBytes - headerBytes);
			return {
				ok: true,
				url: finalChecked.url,
				title,
				text: truncateUtf8Bytes(text, bodyBudget),
				cost,
			};
		},
	};
}
