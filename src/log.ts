// SPDX-License-Identifier: AGPL-3.0-or-later
// Structured JSON-lines logging to stdout. Message text is only logged at debug level,
// and that's the caller's job; this module just redacts obvious secret fields.

import type { Clock, LogFields, Logger, LogLevel } from "./types.js";

const ORDER: Record<LogLevel, number> = { debug: 10, info: 20, warn: 30, error: 40 };
/** Normalized key names (lowercased, hyphens/underscores removed) whose values are always redacted. */
const REDACT = new Set([
	"token",
	"bottoken",
	"authtoken",
	"accesstoken",
	"refreshtoken",
	"apikey",
	"xapikey",
	"authorization",
	"proxyauthorization",
	"password",
	"passwd",
	"secret",
	"clientsecret",
	"cookie",
	"setcookie",
]);
/** Provider errors whose raw messages may echo user/model text and are therefore kept at debug only. */
const SCRUB_ERROR_MESSAGE = new Set(["ClaudeError", "ExaError"]);

function isSecretKey(key: string): boolean {
	return REDACT.has(key.toLowerCase().replace(/[-_]/g, ""));
}

export interface LoggerOptions {
	level: LogLevel;
	write?: (line: string) => void;
	clock?: Clock;
	base?: LogFields;
}

export function createLogger(opts: LoggerOptions): Logger {
	const write = opts.write ?? ((line: string) => process.stdout.write(`${line}\n`));
	const clock = opts.clock ?? { now: () => Date.now() };
	return make(opts.level, write, clock, opts.base ?? {});
}

function make(level: LogLevel, write: (line: string) => void, clock: Clock, base: LogFields): Logger {
	const emit = (lvl: LogLevel, msg: string, fields?: LogFields) => {
		if (ORDER[lvl] < ORDER[level]) return;
		const seen = new WeakSet<object>();
		const record: LogFields = { time: new Date(clock.now()).toISOString(), level: lvl, msg };
		for (const [k, v] of Object.entries(base)) record[k] = clean(k, v, level, seen);
		if (fields) for (const [k, v] of Object.entries(fields)) record[k] = clean(k, v, level, seen);
		let line: string;
		try {
			line = JSON.stringify(record);
		} catch {
			line = JSON.stringify({ time: record.time, level: lvl, msg, note: "unserializable fields" });
		}
		write(line);
	};
	return {
		level,
		debug: (m, f) => emit("debug", m, f),
		info: (m, f) => emit("info", m, f),
		warn: (m, f) => emit("warn", m, f),
		error: (m, f) => emit("error", m, f),
		child: (fields) => make(level, write, clock, { ...base, ...fields }),
	};
}

function clean(key: string, value: unknown, level: LogLevel, seen: WeakSet<object>): unknown {
	if (isSecretKey(key)) return "[redacted]";
	if (value instanceof Error) {
		const e = value as Error & {
			status?: unknown;
			code?: unknown;
			kind?: unknown;
			requestId?: unknown;
			provider?: unknown;
		};
		const out: LogFields = { name: e.name };
		if (level === "debug" || !SCRUB_ERROR_MESSAGE.has(e.name)) out.message = e.message;
		if (e.provider !== undefined) out.provider = e.provider;
		if (e.kind !== undefined) out.kind = e.kind;
		if (e.status !== undefined) out.status = e.status;
		if (e.code !== undefined) out.code = e.code;
		if (e.requestId !== undefined) out.requestId = e.requestId;
		if (level === "debug" && e.stack) out.stack = e.stack;
		return out;
	}
	if (typeof value === "bigint") return value.toString();
	if (Array.isArray(value)) {
		if (seen.has(value)) return "[circular]";
		seen.add(value);
		return value.map((item) => clean("", item, level, seen));
	}
	if (typeof value === "object" && value !== null) {
		if (seen.has(value)) return "[circular]";
		seen.add(value);
		const out: LogFields = {};
		for (const [k, v] of Object.entries(value)) out[k] = clean(k, v, level, seen);
		return out;
	}
	return value;
}
