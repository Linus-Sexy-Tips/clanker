// SPDX-License-Identifier: AGPL-3.0-or-later
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { applyPersonality, ConfigError, contextBudget, DEFAULT_PRICES, parseConfig } from "../src/config.js";
import { composeSystemPrompt, DEFAULT_PERSONALITY, DEFAULT_SYSTEM_PROMPT, toolLimitsSection } from "../src/prompt.js";

const env = { FLUXER_BOT_TOKEN: "1234.abcdef", ANTHROPIC_API_KEY: "sk-ant-test" };
const minimal = 'owner_id = "42"';

function errorOf(fn: () => unknown): string {
	try {
		fn();
	} catch (err) {
		expect(err).toBeInstanceOf(ConfigError);
		return (err as Error).message;
	}
	throw new Error("expected a ConfigError");
}

describe("parseConfig", () => {
	it("applies every default from a minimal file", () => {
		const { config, secrets, systemPrompt, prices, heartbeatFile } = parseConfig(minimal, env);
		expect(config.owner_id).toBe("42");
		expect(config.api_url).toBe("https://api.fluxer.app/v1");
		expect(config.timezone).toBe("UTC");
		expect(config.access).toEqual({ users: [], blocked_users: [], guilds_leave_unlisted: true });
		expect(config.guilds).toEqual({});
		expect(config.dms.enabled).toBe(true);
		expect(config.model).toEqual({
			provider: "anthropic",
			name: "claude-haiku-5-5",
			effort: "medium",
			max_tokens: 8000,
			system_prompt_file: "",
			personality: "",
		});
		expect(config.tools.provider).toBe("anthropic");
		expect(config.tools.web_search).toMatchObject({ enabled: true, max_uses: 3 });
		expect(config.tools.web_fetch).toMatchObject({ enabled: true, max_uses: 3, max_content_tokens: 10_000 });
		expect(config.context).toEqual({
			max_messages: 50,
			max_chain_tokens: 50_000,
			max_request_tokens: 100_000,
			max_images: 4,
		});
		expect(config.cache).toEqual({ system_ttl: "1h", replay_ttl_seconds: 300, replay_max_mb: 64 });
		expect(config.limits).toMatchObject({
			user_daily_usd: 5,
			monthly_usd: 100,
			notice: "reply",
			cooldown_seconds: 5,
			max_concurrent: 4,
			max_queue: 8,
			overrides: [],
		});
		expect(config.presence).toEqual({ status: "online", custom_status: "@mention me to ask" });
		expect(secrets).toEqual({
			fluxerToken: "1234.abcdef",
			anthropicApiKey: "sk-ant-test",
			opencodeApiKey: null,
			neuralwattApiKey: null,
			exaApiKey: null,
		});
		expect(systemPrompt).toBe(
			composeSystemPrompt(DEFAULT_SYSTEM_PROMPT, DEFAULT_PERSONALITY, { searches: 3, fetches: 3 }),
		);
		expect(prices).toBe(DEFAULT_PRICES["claude-haiku-5-5"]);
		expect(heartbeatFile).toBe("/data/heartbeat");
	});

	it("parses the example config", () => {
		const text = readFileSync(new URL("../clanker.example.toml", import.meta.url), "utf8");
		const { config } = parseConfig(text, env);
		expect(config.owner_id).toBe("1234567890");
	});

	it("parses guilds and overrides", () => {
		const { config } = parseConfig(
			`${minimal}
[guilds."100"]
roles = ["200"]
[guilds."101"]
[[limits.overrides]]
role = "200"
user_daily_usd = 10`,
			env,
		);
		expect(config.guilds).toEqual({
			"100": { everyone: false, roles: ["200"], channels: [] },
			"101": { everyone: false, roles: [], channels: [] },
		});
		expect(config.limits.overrides).toEqual([{ role: "200", user_daily_usd: 10 }]);
	});

	it("rejects unknown keys and bad values, listing them all", () => {
		const msg = errorOf(() =>
			parseConfig(
				`owner_id = "42"
colour = "red"
timezone = "Mars/Base"
[model]
effort = "extreme"
[access]
users = [123]`,
				env,
			),
		);
		expect(msg).toMatch(/colour/);
		expect(msg).toMatch(/^timezone: /m);
		expect(msg).toMatch(/^model\.effort: /m);
		expect(msg).toMatch(/^access\.users\.0: /m);
		expect(msg).toMatch(/More checks run once these are fixed/);
	});

	it("requires owner_id", () => {
		expect(errorOf(() => parseConfig("", env))).toMatch(/owner_id/);
	});

	it("rejects a context budget over max_request_tokens", () => {
		const msg = errorOf(() => parseConfig(`${minimal}\n[context]\nmax_chain_tokens = 90000`, env));
		expect(msg).toMatch(/worst-case request/);
		// Turning web fetch off frees room.
		const ok = parseConfig(`${minimal}\n[context]\nmax_chain_tokens = 80000\n[tools.web_fetch]\nenabled = false`, env);
		expect(contextBudget(ok.config).total).toBe(3000 + 80_000 + 12_000);
	});

	it("checks overrides, the owner, domains and prices; fallbacks is not an option", () => {
		expect(errorOf(() => parseConfig(`${minimal}\n[[limits.overrides]]\nuser_daily_usd = 1`, env))).toMatch(
			/exactly one of user or role/,
		);
		expect(errorOf(() => parseConfig(`${minimal}\n[access]\nblocked_users = ["42"]`, env))).toMatch(
			/owner can't be blocked/,
		);
		expect(
			errorOf(() =>
				parseConfig(`${minimal}\n[tools.web_search]\nallowed_domains = ["a.com"]\nblocked_domains = ["b.com"]`, env),
			),
		).toMatch(/not both/);
		expect(errorOf(() => parseConfig(`${minimal}\n[model]\nname = "claude-unknown"`, env))).toMatch(/no prices/);
		expect(errorOf(() => parseConfig(`${minimal}\n[model]\nfallbacks = true`, env))).toMatch(/fallbacks/);
		const custom = parseConfig(
			`${minimal}\n[model]\nname = "claude-x"\n[prices."claude-x"]\ninput = 1\noutput = 5\ncache_write_5m = 1.25\ncache_write_1h = 2\ncache_read = 0.1`,
			env,
		);
		expect(custom.prices?.input).toBe(1);
	});

	it("rejects an override of a built-in model that drops its long-context prices", () => {
		const base = `${minimal}\n[prices."claude-haiku-5-5"]\ninput = 0.1\noutput = 0.5\ncache_write_5m = 0.125\ncache_write_1h = 0.2\ncache_read = 0.01`;
		expect(errorOf(() => parseConfig(base, env))).toMatch(/^prices\."claude-haiku-5-5": .*long_context/m);
		const full = parseConfig(
			`${base}\n[prices."claude-haiku-5-5".long_context]\nthreshold = 100000\ninput = 0.5\noutput = 2.5\ncache_write_5m = 0.625\ncache_write_1h = 1.0\ncache_read = 0.05`,
			env,
		);
		expect(full.prices?.long_context?.input).toBe(0.5);
	});

	it("rejects an api_url with a query or fragment", () => {
		expect(errorOf(() => parseConfig(`${minimal}\napi_url = "https://api.fluxer.app/v1?x=1"`, env))).toMatch(
			/^api_url: must not contain a query or fragment/m,
		);
		expect(errorOf(() => parseConfig(`${minimal}\napi_url = "https://api.fluxer.app/v1#frag"`, env))).toMatch(
			/^api_url: /m,
		);
		expect(parseConfig(`${minimal}\napi_url = "http://fluxer.local:8080/api"`, env).config.api_url).toBe(
			"http://fluxer.local:8080/api",
		);
	});

	it("has the pricing page's cache-read prices for Sonnet and Opus 5.5", () => {
		expect(DEFAULT_PRICES["claude-sonnet-5-5"]?.cache_read).toBe(0.1);
		expect(DEFAULT_PRICES["claude-opus-5-5"]?.cache_read).toBe(0.2);
	});

	it("reads secrets from files and never echoes them", () => {
		const files: Record<string, string> = {
			"/run/secrets/fluxer": "999.secretpart\n",
			"/run/secrets/key": "sk-file\n",
		};
		const read = (p: string) => {
			const v = files[p];
			if (v === undefined) throw Object.assign(new Error("nope"), { code: "ENOENT" });
			return v;
		};
		const loaded = parseConfig(
			minimal,
			{ FLUXER_BOT_TOKEN_FILE: "/run/secrets/fluxer", ANTHROPIC_API_KEY_FILE: "/run/secrets/key" },
			{ readFile: read },
		);
		expect(loaded.secrets).toEqual({
			fluxerToken: "999.secretpart",
			anthropicApiKey: "sk-file",
			opencodeApiKey: null,
			neuralwattApiKey: null,
			exaApiKey: null,
		});

		const missing = errorOf(() => parseConfig(minimal, {}, { readFile: read }));
		expect(missing).toMatch(/FLUXER_BOT_TOKEN \(or FLUXER_BOT_TOKEN_FILE\) is not set/);
		expect(missing).toMatch(/ANTHROPIC_API_KEY/);
		const both = errorOf(() => parseConfig(minimal, { ...env, ANTHROPIC_API_KEY_FILE: "/x" }, { readFile: read }));
		expect(both).toMatch(/both set/);
		const bad = errorOf(() => parseConfig(minimal, { ...env, FLUXER_BOT_TOKEN: "not-a-token-secretvalue" }));
		expect(bad).toMatch(/doesn't look like/);
		expect(bad).not.toMatch(/secretvalue/);
	});

	it("loads a custom system prompt relative to the config directory", () => {
		const read = (p: string) => {
			if (p === "/etc/clanker/prompt.md") return "Be brief.\n";
			throw Object.assign(new Error("nope"), { code: "ENOENT" });
		};
		const loaded = parseConfig(`${minimal}\n[model]\nsystem_prompt_file = "prompt.md"`, env, {
			readFile: read,
			configDir: "/etc/clanker",
		});
		expect(loaded.basePrompt).toBe("Be brief.");
		expect(loaded.systemPrompt).toBe(
			composeSystemPrompt("Be brief.", DEFAULT_PERSONALITY, { searches: 3, fetches: 3 }),
		);
		expect(
			errorOf(() => parseConfig(`${minimal}\n[model]\nsystem_prompt_file = "x.md"`, env, { readFile: read })),
		).toMatch(/can't be read: ENOENT/);
	});

	it("fingerprint changes with prefix-relevant settings only", () => {
		const a = parseConfig(minimal, env).fingerprint;
		expect(parseConfig(`${minimal}\n[limits]\nuser_daily_usd = 1`, env).fingerprint).toBe(a);
		expect(parseConfig(`${minimal}\n[model]\neffort = "low"`, env).fingerprint).not.toBe(a);
		expect(parseConfig(`${minimal}\n[tools.web_search]\nmax_uses = 2`, env).fingerprint).not.toBe(a);
	});

	it("reports invalid TOML", () => {
		expect(errorOf(() => parseConfig("owner_id = ", env))).toMatch(/isn't valid TOML/);
	});

	it("uses the configured personality, and applyPersonality swaps it and the fingerprint", () => {
		const custom = parseConfig(`${minimal}\n[model]\npersonality = "Be terse."`, env);
		expect(custom.personality).toBe("Be terse.");
		expect(custom.systemPrompt.endsWith("## Personality and style\n\nBe terse.")).toBe(true);
		const loaded = parseConfig(minimal, env);
		const before = loaded.fingerprint;
		applyPersonality(loaded, "Talk like a pirate.");
		expect(loaded.systemPrompt.endsWith("Talk like a pirate.")).toBe(true);
		expect(loaded.fingerprint).not.toBe(before);
		applyPersonality(loaded, null);
		expect(loaded.personality).toBe(DEFAULT_PERSONALITY);
		expect(loaded.fingerprint).toBe(before);
	});
});

describe("pro tier config", () => {
	const PRO = `${minimal}\n[pro]\nenabled = true\n[limits]\nmonthly_usd = 150`;

	it("is off by default", () => {
		const loaded = parseConfig(minimal, env);
		expect(loaded.pro).toBeNull();
		expect(loaded.name).toBe("standard");
	});

	it("defaults to Sonnet 5.5 on high with 10 searches, 5 fetches and 200k requests", () => {
		const loaded = parseConfig(PRO, env);
		const pro = loaded.pro!;
		expect(pro.name).toBe("pro");
		expect(pro.config.model).toMatchObject({ name: "claude-sonnet-5-5", effort: "high", max_tokens: 16_000 });
		expect(pro.config.tools.web_search.max_uses).toBe(10);
		expect(pro.config.tools.web_fetch.max_uses).toBe(5);
		expect(pro.config.context).toMatchObject({ max_chain_tokens: 100_000, max_request_tokens: 200_000 });
		expect(pro.prices).toBe(DEFAULT_PRICES["claude-sonnet-5-5"]);
		// The standard tier is unchanged.
		expect(loaded.config.model.name).toBe("claude-haiku-5-5");
		expect(loaded.config.tools.web_search.max_uses).toBe(3);
	});

	it("tells each tier's model its own web budget", () => {
		const loaded = parseConfig(PRO, env);
		expect(loaded.systemPrompt).toContain("run up to 3 web searches and fetch up to 3 pages");
		expect(loaded.pro!.systemPrompt).toContain("run up to 10 web searches and fetch up to 5 pages");
		expect(loaded.pro!.fingerprint).not.toBe(loaded.fingerprint);
	});

	it("applies a personality change to both tiers", () => {
		const loaded = parseConfig(PRO, env);
		const before = loaded.pro!.fingerprint;
		applyPersonality(loaded, "Talk like a pirate.");
		expect(loaded.systemPrompt.endsWith("Talk like a pirate.")).toBe(true);
		expect(loaded.pro!.systemPrompt.endsWith("Talk like a pirate.")).toBe(true);
		expect(loaded.pro!.fingerprint).not.toBe(before);
	});

	it("checks the pro context budget", () => {
		const text = PRO.replace("enabled = true", "enabled = true\nmax_chain_tokens = 150000");
		expect(errorOf(() => parseConfig(text, env))).toMatch(
			/pro: the worst-case pro request .* over pro.max_request_tokens/,
		);
	});

	it("needs prices for the pro model", () => {
		const text = PRO.replace("enabled = true", 'enabled = true\nmodel = "claude-new"');
		expect(errorOf(() => parseConfig(text, env))).toMatch(/pro.model: no prices known for "claude-new"/);
	});

	it("skips the pro checks while [pro] is off", () => {
		expect(() => parseConfig(`${minimal}\n[pro]\nmax_chain_tokens = 900000`, env)).not.toThrow();
	});
});

describe("toolLimitsSection", () => {
	it("names only the tools that are on, in the right number", () => {
		expect(toolLimitsSection({ searches: 1, fetches: null })).toContain("run up to 1 web search.");
		expect(toolLimitsSection({ searches: null, fetches: 1 })).toContain("fetch up to 1 page.");
		expect(toolLimitsSection({ searches: null, fetches: null })).toBe("");
		expect(composeSystemPrompt("Base.", "Be nice.", { searches: null, fetches: null })).toBe(
			"Base.\n\n## Personality and style\n\nBe nice.",
		);
		expect(toolLimitsSection({ searches: 3, fetches: 3, citeInline: true })).toContain("numbered like [1]");
	});
});

describe("OpenCode Go and Exa provider config", () => {
	const goEnv = { FLUXER_BOT_TOKEN: "1234.abcdef", OPENCODE_API_KEY: "oc_sk_test", EXA_API_KEY: "exa_test" };

	it("accepts OpenCode Go with Exa web tools without ANTHROPIC_API_KEY or [prices]", () => {
		const loaded = parseConfig(
			`${minimal}
[model]
provider = "opencode-go"
name = "deepseek-v4.1-flash"
[tools]
provider = "exa"`,
			goEnv,
		);
		expect(loaded.config.model.provider).toBe("opencode-go");
		expect(loaded.config.model.name).toBe("deepseek-v4.1-flash");
		expect(loaded.config.tools.provider).toBe("exa");
		expect(loaded.prices).toBeNull();
		expect(loaded.secrets).toEqual({
			fluxerToken: "1234.abcdef",
			anthropicApiKey: null,
			opencodeApiKey: "oc_sk_test",
			neuralwattApiKey: null,
			exaApiKey: "exa_test",
		});
		expect(loaded.systemPrompt).toContain("numbered like [1]");
	});

	it("requires model.name and pro.model explicitly for opencode-go", () => {
		expect(
			errorOf(() =>
				parseConfig(
					`${minimal}
[model]
provider = "opencode-go"
[tools]
provider = "exa"`,
					goEnv,
				),
			),
		).toMatch(/^model\.name: set a model ID/m);

		expect(
			errorOf(() =>
				parseConfig(
					`${minimal}
[model]
provider = "opencode-go"
name = "deepseek-v4.1-flash"
[tools]
provider = "exa"
[pro]
enabled = true`,
					goEnv,
				),
			),
		).toMatch(/^pro\.model: set a model ID/m);
	});

	it("rejects Anthropic web tools when OpenCode Go is active, but allows web tools disabled without EXA_API_KEY", () => {
		expect(
			errorOf(() =>
				parseConfig(
					`${minimal}
[model]
provider = "opencode-go"
name = "deepseek-v4.1-flash"`,
					goEnv,
				),
			),
		).toMatch(/tools\.provider: Anthropic web tools only work/);

		const noWeb = parseConfig(
			`${minimal}
[model]
provider = "opencode-go"
name = "deepseek-v4.1-flash"
[tools.web_search]
enabled = false
[tools.web_fetch]
enabled = false`,
			{ FLUXER_BOT_TOKEN: "1234.abcdef", OPENCODE_API_KEY: "oc_sk_test" },
		);
		expect(noWeb.secrets.exaApiKey).toBeNull();
		expect(noWeb.secrets.anthropicApiKey).toBeNull();
	});

	it("supports Anthropic models with Exa web tools and mixed standard/pro providers", () => {
		const anthExa = parseConfig(`${minimal}\n[tools]\nprovider = "exa"`, { ...env, EXA_API_KEY: "exa_test" });
		expect(anthExa.config.model.provider).toBe("anthropic");
		expect(anthExa.config.tools.provider).toBe("exa");
		expect(anthExa.secrets.exaApiKey).toBe("exa_test");
		expect(anthExa.secrets.opencodeApiKey).toBeNull();

		const mixed = parseConfig(
			`${minimal}
[model]
provider = "opencode-go"
name = "deepseek-v4.1-flash"
[tools]
provider = "exa"
[pro]
enabled = true
provider = "anthropic"
model = "claude-sonnet-5-5"`,
			{ ...goEnv, ANTHROPIC_API_KEY: "sk-ant-test" },
		);
		expect(mixed.pro?.config.model.provider).toBe("anthropic");
		expect(mixed.pro?.prices).toBe(DEFAULT_PRICES["claude-sonnet-5-5"]);
		expect(mixed.secrets.anthropicApiKey).toBe("sk-ant-test");
		expect(mixed.secrets.opencodeApiKey).toBe("oc_sk_test");
	});

	it("changes fingerprint when model.provider or tools.provider changes", () => {
		const a = parseConfig(`${minimal}\n[tools]\nprovider = "exa"`, { ...env, EXA_API_KEY: "exa_test" }).fingerprint;
		const b = parseConfig(`${minimal}`, env).fingerprint;
		const c = parseConfig(
			`${minimal}\n[model]\nprovider = "opencode-go"\nname = "claude-haiku-5-5"\n[tools]\nprovider = "exa"`,
			goEnv,
		).fingerprint;
		const d = parseConfig(
			`${minimal}\n[model]\nprovider = "opencode-zen"\nname = "claude-haiku-5-5"\n[tools]\nprovider = "exa"`,
			goEnv,
		).fingerprint;
		const e = parseConfig(
			`${minimal}\n[model]\nprovider = "neuralwatt"\nname = "claude-haiku-5-5"\n[tools]\nprovider = "exa"`,
			{ FLUXER_BOT_TOKEN: "1234.abcdef", NEURALWATT_API_KEY: "nw_test", EXA_API_KEY: "exa_test" },
		).fingerprint;
		expect(a).not.toBe(b);
		expect(a).not.toBe(c);
		expect(c).not.toBe(d);
		expect(d).not.toBe(e);
	});
});

describe("Neuralwatt provider config", () => {
	const nwEnv = { FLUXER_BOT_TOKEN: "1234.abcdef", NEURALWATT_API_KEY: "nw_sk_test", EXA_API_KEY: "exa_test" };

	it("accepts Neuralwatt with Exa web tools without ANTHROPIC_API_KEY or [prices]", () => {
		const loaded = parseConfig(
			`${minimal}
[model]
provider = "neuralwatt"
name = "deepseek-v4.1-flash"
[tools]
provider = "exa"
[pro]
enabled = true
model = "kimi-k3.1-pro"`,
			nwEnv,
		);
		expect(loaded.config.model.provider).toBe("neuralwatt");
		expect(loaded.config.model.name).toBe("deepseek-v4.1-flash");
		expect(loaded.pro?.config.model.provider).toBe("neuralwatt");
		expect(loaded.pro?.config.model.name).toBe("kimi-k3.1-pro");
		expect(loaded.prices).toBeNull();
		expect(loaded.pro?.prices).toBeNull();
		expect(loaded.secrets).toEqual({
			fluxerToken: "1234.abcdef",
			anthropicApiKey: null,
			opencodeApiKey: null,
			neuralwattApiKey: "nw_sk_test",
			exaApiKey: "exa_test",
		});
	});

	it("requires model.name, pro.model, NEURALWATT_API_KEY, and Exa or disabled web tools", () => {
		expect(
			errorOf(() => parseConfig(`${minimal}\n[model]\nprovider = "neuralwatt"\n[tools]\nprovider = "exa"`, nwEnv)),
		).toMatch(/^model\.name: set a model ID when model\.provider is "neuralwatt"/m);

		expect(
			errorOf(() =>
				parseConfig(
					`${minimal}\n[model]\nprovider = "neuralwatt"\nname = "deepseek-v4.1-flash"\n[tools]\nprovider = "exa"\n[pro]\nenabled = true`,
					nwEnv,
				),
			),
		).toMatch(/^pro\.model: set a model ID when the pro tier uses "neuralwatt"/m);

		expect(
			errorOf(() => parseConfig(`${minimal}\n[model]\nprovider = "neuralwatt"\nname = "deepseek-v4.1-flash"`, nwEnv)),
		).toMatch(/tools\.provider: Anthropic web tools only work/);

		expect(
			errorOf(() =>
				parseConfig(
					`${minimal}\n[model]\nprovider = "neuralwatt"\nname = "deepseek-v4.1-flash"\n[tools]\nprovider = "exa"`,
					{
						FLUXER_BOT_TOKEN: "1234.abcdef",
						EXA_API_KEY: "exa_test",
					},
				),
			),
		).toMatch(/NEURALWATT_API_KEY \(or NEURALWATT_API_KEY_FILE\) is not set/);
	});

	it("accepts OpenCode Zen standalone or mixed with Neuralwatt", () => {
		const mixed = parseConfig(
			`${minimal}
[model]
provider = "neuralwatt"
name = "deepseek-v4.1-flash"
[tools]
provider = "exa"
[pro]
enabled = true
provider = "opencode-zen"
model = "deepseek-v4.1-flash-ultra-fast"`,
			{ ...nwEnv, OPENCODE_API_KEY: "oc_sk_zen" },
		);
		expect(mixed.config.model.provider).toBe("neuralwatt");
		expect(mixed.pro?.config.model.provider).toBe("opencode-zen");
		expect(mixed.pro?.config.model.name).toBe("deepseek-v4.1-flash-ultra-fast");
		expect(mixed.pro?.prices).toBeNull();
		expect(mixed.secrets).toEqual({
			fluxerToken: "1234.abcdef",
			anthropicApiKey: null,
			opencodeApiKey: "oc_sk_zen",
			neuralwattApiKey: "nw_sk_test",
			exaApiKey: "exa_test",
		});

		expect(
			errorOf(() =>
				parseConfig(`${minimal}\n[model]\nprovider = "opencode-zen"\nname = "deepseek-v4.1-flash-ultra-fast"`, {
					FLUXER_BOT_TOKEN: "1234.abcdef",
					OPENCODE_API_KEY: "oc_sk_zen",
				}),
			),
		).toMatch(/tools\.provider: Anthropic web tools only work/);

		expect(
			errorOf(() =>
				parseConfig(
					`${minimal}\n[model]\nprovider = "opencode-zen"\nname = "deepseek-v4.1-flash-ultra-fast"\n[tools]\nprovider = "exa"`,
					{ FLUXER_BOT_TOKEN: "1234.abcdef", EXA_API_KEY: "exa_test" },
				),
			),
		).toMatch(/OPENCODE_API_KEY \(or OPENCODE_API_KEY_FILE\) is not set/);
	});
});
