// SPDX-License-Identifier: AGPL-3.0-or-later
import { describe, expect, it } from "vitest";
import { SEARCH_RESULT_TOKENS } from "../src/config.js";
import { checkFetchUrl, createExaWebTools, ExaError, matchesDomainRule, truncateUtf8Bytes } from "../src/exa.js";
import { quietLog } from "./helpers.js";

function jsonResponse(status: number, body: unknown, headers: Record<string, string> = {}): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { "content-type": "application/json", ...headers },
	});
}

describe("checkFetchUrl and matchesDomainRule", () => {
	it("accepts http(s) URLs and rejects other schemes, bad URLs, and credentials", () => {
		expect(checkFetchUrl("https://example.com/path?a=1", [], [])).toEqual({
			ok: true,
			url: "https://example.com/path?a=1",
		});
		expect(checkFetchUrl("http://example.com", [], [])).toEqual({ ok: true, url: "http://example.com/" });
		expect(checkFetchUrl("not a url", [], []).ok).toBe(false);
		expect(checkFetchUrl("file:///etc/passwd", [], []).ok).toBe(false);
		expect(checkFetchUrl("javascript:alert(1)", [], []).ok).toBe(false);
		expect(checkFetchUrl("https://user:pass@example.com/", [], []).ok).toBe(false);
	});

	it("matches exact domains, subdomains, wildcards, and path prefixes", () => {
		const u = new URL("https://docs.example.com/guides/intro");
		expect(matchesDomainRule(u, "example.com")).toBe(true);
		expect(matchesDomainRule(u, "*.example.com")).toBe(true);
		expect(matchesDomainRule(u, "docs.example.com")).toBe(true);
		expect(matchesDomainRule(u, "docs.example.com/guides")).toBe(true);
		expect(matchesDomainRule(u, "docs.example.com/guide")).toBe(false);
		expect(matchesDomainRule(u, "otherexample.com")).toBe(false);
	});

	it("enforces allowed_domains and blocked_domains", () => {
		expect(checkFetchUrl("https://sub.allowed.org/a", ["allowed.org"], []).ok).toBe(true);
		expect(checkFetchUrl("https://other.org/a", ["allowed.org"], [])).toEqual({
			ok: false,
			reason: "Fetching that domain is not allowed.",
		});
		expect(checkFetchUrl("https://sub.blocked.org/a", [], ["blocked.org"])).toEqual({
			ok: false,
			reason: "Fetching that domain is not allowed.",
		});
		expect(checkFetchUrl("https://allowed.org/a", [], ["blocked.org"]).ok).toBe(true);
	});

	it("canonicalizes percent-encoded paths, dot segments, and Unicode IDNs while keeping path case", () => {
		expect(checkFetchUrl("https://example.com/%61dmin", [], ["example.com/admin"]).ok).toBe(false);
		expect(checkFetchUrl("https://example.com/a/%2e%2e/admin/panel", [], ["example.com/admin"]).ok).toBe(false);
		expect(checkFetchUrl("https://example.com//admin", [], ["example.com/admin"]).ok).toBe(false);
		// URL paths remain case-sensitive.
		expect(checkFetchUrl("https://example.com/Admin", [], ["example.com/admin"]).ok).toBe(true);
		expect(checkFetchUrl("https://example.com/%41dmin", [], ["example.com/admin"]).ok).toBe(true);
		// Unicode IDN rules match punycode hosts.
		expect(checkFetchUrl("https://xn--bcher-kva.example/docs", ["bücher.example"], []).ok).toBe(true);
		expect(checkFetchUrl("https://xn--bcher-kva.example/secret", [], ["bücher.example/secret"]).ok).toBe(false);
	});
});

describe("truncateUtf8Bytes", () => {
	it("leaves short text untouched and truncates multi-byte UTF-8 safely within maxBytes", () => {
		expect(truncateUtf8Bytes("hello", 20)).toBe("hello");
		const emoji = "😀".repeat(30); // 120 UTF-8 bytes
		const out = truncateUtf8Bytes(emoji, 40);
		expect(Buffer.byteLength(out, "utf8")).toBeLessThanOrEqual(40);
		expect(out.endsWith("\n\n[Truncated]")).toBe(true);
		expect(out).not.toContain("\uFFFD");
	});
});

describe("createExaWebTools", () => {
	it("rejects an empty API key", () => {
		expect(() => createExaWebTools("")).toThrow(/Exa API key is empty/);
	});

	it("sends /search with headers, domain filters, location, and extracts costDollars", async () => {
		const calls: Array<{ url: string; headers: Headers; body: Record<string, unknown> }> = [];
		const fakeFetch: typeof fetch = async (input, init) => {
			calls.push({
				url: String(input),
				headers: new Headers(init?.headers),
				body: JSON.parse(String(init?.body)) as Record<string, unknown>,
			});
			return jsonResponse(200, {
				requestId: "req_1",
				costDollars: { total: 0.007 },
				results: [
					{
						url: "https://fluxer.app/docs",
						title: "Fluxer Docs",
						publishedDate: "2026-11-20T00:00:00.000Z",
						highlights: ["First highlight.", "Second highlight."],
					},
					{
						url: "https://blog.fluxer.app/text-only",
						title: "Fallback",
						text: "Body text.",
					},
					{
						url: "https://disallowed.example/leak",
						title: "Should Be Filtered",
						text: "Ignored.",
					},
				],
			});
		};
		const exa = createExaWebTools("exa-secret", { userAgent: "clanker/0.7.0", fetch: fakeFetch, log: quietLog });
		const res = await exa.search("fluxer bots", {
			allowedDomains: ["fluxer.app"],
			blockedDomains: [],
			country: "CA",
		});

		expect(calls).toHaveLength(1);
		expect(calls[0]?.url).toBe("https://api.exa.ai/search");
		expect(calls[0]?.headers.get("x-api-key")).toBe("exa-secret");
		expect(calls[0]?.headers.get("user-agent")).toBe("clanker/0.7.0");
		expect(calls[0]?.body).toEqual({
			query: "fluxer bots",
			type: "auto",
			numResults: 8,
			includeDomains: ["fluxer.app"],
			userLocation: "CA",
			contents: { highlights: { maxCharacters: 1000 } },
		});
		expect(res).toEqual({
			cost: 7_000,
			results: [
				{
					url: "https://fluxer.app/docs",
					title: "Fluxer Docs",
					publishedDate: "2026-11-20",
					snippet: "First highlight.\n…\nSecond highlight.",
				},
				{
					url: "https://blog.fluxer.app/text-only",
					title: "Fallback",
					publishedDate: null,
					snippet: "Body text.",
				},
			],
		});
	});

	it("revalidates final redirect URLs on /contents and caps adversarial result metadata", async () => {
		const redirectExa = createExaWebTools("exa-secret", {
			fetch: async () =>
				jsonResponse(200, {
					costDollars: { total: 0.001 },
					results: [{ url: "https://blocked.example/secret", title: "Secret", text: "sensitive" }],
				}),
		});
		const blocked = await redirectExa.fetch("https://allowed.example/go", {
			maxContentTokens: 2000,
			allowedDomains: ["allowed.example"],
			blockedDomains: [],
		});
		expect(blocked).toEqual({ ok: false, error: "Fetching that domain is not allowed.", cost: 1_000 });

		const metaExa = createExaWebTools("exa-secret", {
			fetch: async () =>
				jsonResponse(200, {
					costDollars: { total: 0.007 },
					results: Array.from({ length: 20 }, (_, i) => ({
						url: `https://site${i}.example/`,
						title: "T".repeat(500),
						highlights: ["ok"],
					})),
				}),
		});
		const res = await metaExa.search("many", { allowedDomains: [], blockedDomains: [] });
		expect(res.results).toHaveLength(8);
		expect(res.results.every((r) => (r.title?.length ?? 0) <= 200)).toBe(true);
	});

	it("falls back to list price when costDollars is omitted and caps search text size", async () => {
		const big = "x".repeat(20_000);
		const fakeFetch: typeof fetch = async () =>
			jsonResponse(200, {
				results: Array.from({ length: 8 }, (_, i) => ({
					url: `https://site${i}.example/`,
					title: `Site ${i}`,
					highlights: [big],
				})),
			});
		const exa = createExaWebTools("exa-secret", { fetch: fakeFetch });
		const res = await exa.search("big", { allowedDomains: [], blockedDomains: [] });
		expect(res.cost).toBe(7_000);
		const totalBytes = res.results.reduce((n, r) => n + Buffer.byteLength(r.snippet, "utf8"), 0);
		expect(totalBytes).toBeLessThanOrEqual(SEARCH_RESULT_TOKENS * 2);
	});

	it("sends /contents with maxCharacters and maxAgeHours, and skips network on blocked URLs", async () => {
		let fetchCount = 0;
		const fakeFetch: typeof fetch = async (input, init) => {
			fetchCount++;
			expect(String(input)).toBe("https://api.exa.ai/contents");
			const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
			expect(body).toEqual({
				urls: ["https://example.com/article"],
				text: { maxCharacters: 4000 },
				maxAgeHours: 24,
			});
			return jsonResponse(200, {
				requestId: "req_2",
				costDollars: { total: 0.001 },
				statuses: [{ id: "https://example.com/article", status: "success", source: "crawled" }],
				results: [{ url: "https://example.com/article", title: "Article", text: "Hello world." }],
			});
		};
		const exa = createExaWebTools("exa-secret", { fetch: fakeFetch });

		const blocked = await exa.fetch("https://evil.example/x", {
			maxContentTokens: 2000,
			allowedDomains: [],
			blockedDomains: ["evil.example"],
		});
		expect(blocked).toEqual({ ok: false, error: "Fetching that domain is not allowed.", cost: 0 });
		expect(fetchCount).toBe(0);

		const ok = await exa.fetch("https://example.com/article", {
			maxContentTokens: 2000,
			allowedDomains: ["example.com"],
			blockedDomains: [],
		});
		expect(ok).toEqual({
			ok: true,
			url: "https://example.com/article",
			title: "Article",
			text: "Hello world.",
			cost: 1_000,
		});
		expect(fetchCount).toBe(1);
	});

	it("returns a clean non-throwing failure when Exa reports a page-level error", async () => {
		const fakeFetch: typeof fetch = async () =>
			jsonResponse(200, {
				requestId: "req_3",
				costDollars: { total: 0 },
				statuses: [
					{
						id: "https://example.com/404",
						status: "error",
						error: { tag: "CRAWL_NOT_FOUND", httpStatusCode: 404 },
					},
				],
				results: [],
			});
		const exa = createExaWebTools("exa-secret", { fetch: fakeFetch });
		const res = await exa.fetch("https://example.com/404", {
			maxContentTokens: 2000,
			allowedDomains: [],
			blockedDomains: [],
		});
		expect(res).toEqual({
			ok: false,
			error: "Couldn't fetch that page (CRAWL_NOT_FOUND, HTTP 404).",
			cost: 0,
		});
	});

	it("classifies HTTP and transport errors into ExaError kinds", async () => {
		for (const [status, kind] of [
			[401, "auth"],
			[403, "auth"],
			[402, "spend_limit"],
			[429, "rate_limited"],
			[400, "invalid_request"],
			[503, "server"],
		] as const) {
			const exa = createExaWebTools("k", {
				fetch: async () => jsonResponse(status, { requestId: `r${status}`, error: "boom", tag: "ERR" }),
			});
			await expect(exa.search("q", { allowedDomains: [], blockedDomains: [] })).rejects.toMatchObject({
				name: "ExaError",
				kind,
				status,
				requestId: `r${status}`,
			});
		}

		const net = createExaWebTools("k", {
			fetch: async () => {
				throw new TypeError("fetch failed");
			},
		});
		await expect(net.search("q", { allowedDomains: [], blockedDomains: [] })).rejects.toBeInstanceOf(ExaError);
		await expect(net.search("q", { allowedDomains: [], blockedDomains: [] })).rejects.toMatchObject({
			kind: "network",
			status: null,
		});

		const timed = createExaWebTools("k", {
			fetch: async () => {
				const e = new Error("timed out");
				e.name = "TimeoutError";
				throw e;
			},
		});
		await expect(timed.search("q", { allowedDomains: [], blockedDomains: [] })).rejects.toMatchObject({
			kind: "timeout",
			status: null,
		});
	});
});
