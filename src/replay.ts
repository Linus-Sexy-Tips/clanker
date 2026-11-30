// SPDX-License-Identifier: AGPL-3.0-or-later
// In-memory exact-turn cache. For each answered request it keeps the exact messages that
// were sent and the exact assistant content that came back, so a follow-up can send the
// same prefix byte for byte (prompt-cache hits, valid thinking blocks). Never written to disk.

import type { Clock, ContentBlock, MessageParam } from "./types.js";

export interface ReplayEntry {
	/** Config fingerprint (provider, model, effort, system prompt, tools...) the entry was made with. */
	fingerprint: string;
	/** Exactly what was sent, ending with the user turn that was answered. */
	messages: MessageParam[];
	/**
	 * Exactly what came back: one content array per API call. A turn continued after
	 * pause_turn has several pieces, replayed as consecutive assistant messages, as sent.
	 */
	assistant: ContentBlock[][];
	/**
	 * Full turn messages when the turn ran client-side tool calls (assistant tool_use, user
	 * tool_result, assistant answer). When set, replay appends these instead of `assistant`.
	 */
	history?: MessageParam[];
	/** Stable conversation session ID (for providers that route/cache by session header). */
	sessionId?: string;
	/** Size of messages + assistant/history in tokens (from usage), excluding system and tools. */
	tokens: number;
	/** Fluxer messages in the chain up to and including this answer (for context.max_messages). */
	count?: number;
	/** Fluxer message IDs whose content went into this entry (for edit/delete invalidation). */
	sourceIds?: string[];
	/** Non-sliding origin timestamp of the oldest replayed content in this entry. */
	createdAt?: number;
	/** Timestamp when the chain was built; if any sourceId was invalidated since then, set() skips caching. */
	builtAt?: number;
}

interface Slot {
	entry: ReplayEntry;
	ids: string[];
	sourceIds: string[];
	bytes: number;
	createdAt: number;
	lastUsed: number;
}

export interface ReplayOptions {
	ttlMs: number;
	maxBytes: number;
	clock: Clock;
	maxEntries?: number;
	/** Non-sliding lifetime cap; prevents repeated follow-ups from keeping old content alive forever. */
	maxLifetimeMs?: number;
}

const MAX_INVALIDATION_LOG = 1000;

export class ReplayCache {
	private readonly byId = new Map<string, Slot>();
	private readonly bySourceId = new Map<string, Set<Slot>>();
	/** Recent edit/delete timestamps by Fluxer message ID, to reject entries built before an in-flight delete. */
	private readonly invalidatedAt = new Map<string, number>();
	/** Slots in least-recently-used order (Map keeps insertion order; we re-insert on use). */
	private readonly lru = new Map<Slot, true>();
	private totalBytes = 0;
	private readonly maxEntries: number;
	private readonly maxLifetimeMs: number;

	constructor(private readonly opts: ReplayOptions) {
		this.maxEntries = opts.maxEntries ?? 2000;
		this.maxLifetimeMs = opts.maxLifetimeMs ?? opts.ttlMs * 4;
	}

	get size(): number {
		return this.lru.size;
	}

	get bytes(): number {
		return this.totalBytes;
	}

	get enabled(): boolean {
		return this.opts.ttlMs > 0 && this.opts.maxBytes > 0;
	}

	set(botMessageIds: string[], entry: ReplayEntry): void {
		if (!this.enabled || botMessageIds.length === 0) return;
		this.sweep();
		const now = this.opts.clock.now();
		const sourceIds = [...new Set([...botMessageIds, ...(entry.sourceIds ?? [])])];
		if (entry.builtAt !== undefined) {
			for (const id of sourceIds) {
				const inv = this.invalidatedAt.get(id);
				if (inv !== undefined && inv >= entry.builtAt) return;
			}
		}
		const createdAt = entry.createdAt ?? now;
		if (now - createdAt > this.maxLifetimeMs) return;
		// Counts the whole entry, even when its prefix shares objects with an older entry.
		// That overestimates memory, which is the safe direction for a cap.
		const bytes = approxBytes(entry.messages) + approxBytes(entry.history ?? entry.assistant);
		if (bytes > this.opts.maxBytes) return;
		for (const id of botMessageIds) {
			const old = this.byId.get(id);
			if (old) this.drop(old);
		}
		const slot: Slot = { entry, ids: [...botMessageIds], sourceIds, bytes, createdAt, lastUsed: now };
		for (const id of slot.ids) this.byId.set(id, slot);
		for (const id of slot.sourceIds) {
			let set = this.bySourceId.get(id);
			if (!set) {
				set = new Set();
				this.bySourceId.set(id, set);
			}
			set.add(slot);
		}
		this.lru.set(slot, true);
		this.totalBytes += bytes;
		while (this.totalBytes > this.opts.maxBytes || this.lru.size > this.maxEntries) {
			const oldest = this.lru.keys().next().value;
			if (!oldest) break;
			this.drop(oldest);
		}
	}

	/** The live entry for a bot message, if it was made with the same config. */
	get(botMessageId: string, fingerprint: string): ReplayEntry | undefined {
		const slot = this.byId.get(botMessageId);
		if (!slot) return undefined;
		const now = this.opts.clock.now();
		if (now - slot.lastUsed > this.opts.ttlMs || now - slot.createdAt > this.maxLifetimeMs) {
			this.drop(slot);
			return undefined;
		}
		if (slot.entry.fingerprint !== fingerprint) return undefined;
		slot.lastUsed = now;
		this.lru.delete(slot);
		this.lru.set(slot, true);
		return slot.entry;
	}

	/** Forgets the entry behind a bot message (and its other parts). */
	delete(botMessageId: string): void {
		const slot = this.byId.get(botMessageId);
		if (slot) this.drop(slot);
	}

	/** Drops every replay entry that includes any of the edited or deleted Fluxer message IDs. */
	invalidate(messageIds: readonly string[]): void {
		const now = this.opts.clock.now();
		for (const id of messageIds) {
			this.invalidatedAt.delete(id);
			this.invalidatedAt.set(id, now);
			while (this.invalidatedAt.size > MAX_INVALIDATION_LOG) {
				const oldest = this.invalidatedAt.keys().next().value;
				if (oldest === undefined) break;
				this.invalidatedAt.delete(oldest);
			}
			const direct = this.byId.get(id);
			if (direct) this.drop(direct);
			const related = this.bySourceId.get(id);
			if (related) {
				for (const slot of [...related]) this.drop(slot);
			}
		}
	}

	/** Drops expired entries. */
	sweep(): void {
		const now = this.opts.clock.now();
		for (const slot of [...this.lru.keys()]) {
			if (now - slot.lastUsed > this.opts.ttlMs || now - slot.createdAt > this.maxLifetimeMs) {
				this.drop(slot);
			}
		}
	}

	private drop(slot: Slot): void {
		if (!this.lru.delete(slot)) return;
		for (const id of slot.ids) if (this.byId.get(id) === slot) this.byId.delete(id);
		for (const id of slot.sourceIds) {
			const set = this.bySourceId.get(id);
			if (!set) continue;
			set.delete(slot);
			if (set.size === 0) this.bySourceId.delete(id);
		}
		this.totalBytes -= slot.bytes;
	}
}

function approxBytes(value: unknown): number {
	if (value === undefined) return 0;
	try {
		return JSON.stringify(value).length;
	} catch {
		return 0;
	}
}

/** Bounded set of bot message IDs that are notices or command replies, not Claude answers. */
export class NoticeIds {
	private readonly ids = new Set<string>();

	constructor(private readonly max = 10_000) {}

	add(id: string): void {
		this.ids.delete(id);
		this.ids.add(id);
		while (this.ids.size > this.max) {
			const oldest = this.ids.values().next().value;
			if (oldest === undefined) break;
			this.ids.delete(oldest);
		}
	}

	has(id: string): boolean {
		return this.ids.has(id);
	}
}
