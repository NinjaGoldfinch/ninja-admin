// The client for GET /api/stream. Framework-free, so any screen can reuse it.
// The hub sends named events: `snapshot`, then one event per topic. The
// browser's EventSource reconnects with Last-Event-ID by itself, so this
// module never opens a second connection of its own. The one exception to
// "keeps going" is a session that ended: the browser's EventSource does not
// retry after a 401, so on an error an optional session check runs, and if it
// says "signed_out" the source is closed and the status becomes "signed_out".
// There is no timer and no loop here.

import type { SessionResult } from "./auth";

export type StreamItem = {
	topic: string;
	source: string;
	key: string;
	body: unknown;
	fetched_at_ms: number;
	stale: boolean;
	removed: boolean;
};

export type EventSourceLike = {
	addEventListener(type: string, fn: (e: { data: string }) => void): void;
	close(): void;
	readonly readyState: number;
};

export const TOPICS = ["repos", "services", "deploys", "hosts", "storage"];

export type StreamStatus = "connecting" | "live" | "closed" | "signed_out";

export type StreamState = {
	status: StreamStatus;
	items: ReadonlyMap<string, StreamItem>;
};

export type Stream = {
	subscribe(run: (state: StreamState) => void): () => void;
	current(): StreamState;
	item(source: string, key: string): StreamItem | undefined;
	close(): void;
};

export const itemId = (source: string, key: string): string =>
	JSON.stringify([source, key]);

function asItem(v: unknown): StreamItem | null {
	if (typeof v !== "object" || v === null) return null;
	const o = v as Record<string, unknown>;
	if (
		typeof o.topic !== "string" ||
		typeof o.source !== "string" ||
		typeof o.key !== "string" ||
		typeof o.fetched_at_ms !== "number" ||
		typeof o.stale !== "boolean" ||
		typeof o.removed !== "boolean"
	) {
		return null;
	}
	return {
		topic: o.topic,
		source: o.source,
		key: o.key,
		body: o.body,
		fetched_at_ms: o.fetched_at_ms,
		stale: o.stale,
		removed: o.removed,
	};
}

function parse(data: string): unknown {
	try {
		return JSON.parse(data);
	} catch {
		return undefined;
	}
}

export function connectStream(
	url = "/api/stream",
	open: (u: string) => EventSourceLike = (u) => new EventSource(u),
	check?: () => Promise<SessionResult>,
): Stream {
	const source = open(url);
	let state: StreamState = { status: "connecting", items: new Map() };
	const subscribers = new Set<(s: StreamState) => void>();
	let done = false;
	let inFlight = false;
	// An error that arrived while a check was running. If the check then does
	// not end the session and the source is closed, that error was the last
	// one the browser will send, so one more check runs. Bounded by events.
	let dropped = false;

	const runCheck = (fn: () => Promise<SessionResult>) => {
		inFlight = true;
		dropped = false;
		fn()
			.catch((): SessionResult => "unknown")
			.then((result) => {
				inFlight = false;
				if (done) return;
				if (result === "signed_out") {
					done = true;
					source.close();
					set({ ...state, status: "signed_out" });
				} else if (dropped && source.readyState === 2) {
					runCheck(fn);
				}
			});
	};

	const set = (next: StreamState) => {
		state = next;
		for (const run of [...subscribers]) run(state);
	};

	source.addEventListener("open", () => {
		set({ ...state, status: "live" });
	});
	source.addEventListener("error", () => {
		set({
			...state,
			status: source.readyState === 2 ? "closed" : "connecting",
		});
		if (!check || done) return;
		if (inFlight) {
			dropped = true;
			return;
		}
		runCheck(check);
	});
	source.addEventListener("snapshot", (e) => {
		const body = parse(e.data);
		if (typeof body !== "object" || body === null) return;
		const list = (body as { items?: unknown }).items;
		if (!Array.isArray(list)) return;
		const items = new Map<string, StreamItem>();
		for (const raw of list) {
			const it = asItem(raw);
			if (it && !it.removed) items.set(itemId(it.source, it.key), it);
		}
		set({ ...state, items });
	});
	for (const topic of TOPICS) {
		source.addEventListener(topic, (e) => {
			const it = asItem(parse(e.data));
			if (!it) return;
			const items = new Map(state.items);
			if (it.removed) items.delete(itemId(it.source, it.key));
			else items.set(itemId(it.source, it.key), it);
			set({ ...state, items });
		});
	}

	return {
		subscribe(run) {
			subscribers.add(run);
			run(state);
			return () => {
				subscribers.delete(run);
			};
		},
		current: () => state,
		item: (s, k) => state.items.get(itemId(s, k)),
		close() {
			done = true;
			source.close();
		},
	};
}
