// SPDX-License-Identifier: AGPL-3.0-or-later
import { describe, expect, it } from "vitest";
import { createLogger } from "../src/log.js";

describe("logger", () => {
	it("writes JSON lines at or above the level, with child fields and redaction", () => {
		const lines: string[] = [];
		const log = createLogger({ level: "info", write: (l) => lines.push(l), clock: { now: () => 0 } });
		log.debug("hidden");
		const child = log.child({ guild: "g1" });
		child.info("hello", { user: "u1", token: "secret-value", count: 3n });
		const err = Object.assign(new Error("boom"), { status: 500 });
		log.error("failed", { err });
		expect(lines).toHaveLength(2);
		expect(JSON.parse(lines[0] as string)).toEqual({
			time: "1970-01-01T00:00:00.000Z",
			level: "info",
			msg: "hello",
			guild: "g1",
			user: "u1",
			token: "[redacted]",
			count: "3",
		});
		expect(JSON.parse(lines[1] as string).err).toEqual({ name: "Error", message: "boom", status: 500 });
	});

	it("redacts secret keys recursively and scrubs provider error messages above debug", () => {
		const infoLines: string[] = [];
		const debugLines: string[] = [];
		const infoLog = createLogger({ level: "info", write: (l) => infoLines.push(l), clock: { now: () => 0 } });
		const debugLog = createLogger({ level: "debug", write: (l) => debugLines.push(l), clock: { now: () => 0 } });

		infoLog.info("nested", {
			headers: { "x-api-key": "secret-1", Authorization: "Bearer s2" },
			nested: [{ authToken: "s3", inputTokens: 42, outputTokens: 10 }],
		});
		const providerErr = Object.assign(new Error("prompt echo: TOP_SECRET_TEXT"), {
			name: "ClaudeError",
			provider: "anthropic",
			kind: "invalid_request",
			status: 400,
			requestId: "req_1",
		});
		infoLog.error("provider failed", { err: providerErr });
		debugLog.error("provider failed", { err: providerErr });

		const nested = JSON.parse(infoLines[0] as string);
		expect(nested.headers).toEqual({ "x-api-key": "[redacted]", Authorization: "[redacted]" });
		expect(nested.nested).toEqual([{ authToken: "[redacted]", inputTokens: 42, outputTokens: 10 }]);

		const scrubbed = JSON.parse(infoLines[1] as string);
		expect(scrubbed.err).toEqual({
			name: "ClaudeError",
			provider: "anthropic",
			kind: "invalid_request",
			status: 400,
			requestId: "req_1",
		});
		expect(infoLines.join("\n")).not.toContain("TOP_SECRET_TEXT");
		expect(JSON.parse(debugLines[0] as string).err.message).toBe("prompt echo: TOP_SECRET_TEXT");
	});
});
