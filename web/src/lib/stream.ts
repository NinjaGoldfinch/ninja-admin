// The client for GET /api/stream. Framework-free, so any screen can reuse it.
// The hub sends named events: `snapshot`, then one event per topic. While the
// browser's EventSource is still trying (readyState 0) it reconnects with
// Last-Event-ID by itself and this module does nothing. Two cases need more:
// - A session that ended: the browser does not retry after a 401, so on an
//   error an optional session check runs, and "signed_out" closes the source
//   for good and sets the status "signed_out".
// - A source the browser gave up on (readyState 2), for example after a 502 or
//   503 from a proxy while the hub restarts. If the check does not say
//   "signed_out", a new source is opened after a delay of 2, 4, 8, 16, then 30
//   seconds, reset by a good open. Every new source's own error runs a fresh
//   check. At most one timer is pending, close() cancels it, and the delay
//   only grows, so this is never a tight loop. The status stays "connecting"
//   through the check, the wait and the new source, until `open` or
//   "signed_out". With no check function the status is "closed" and nothing is
//   reopened.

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

export const TOPICS = [
	"repos",
	"services",
	"deploys",
	"hosts",
	"storage",
	"traffic",
];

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

export const RETRY_DELAYS_MS = [2000, 4000, 8000, 16000, 30000];

export function connectStream(
	url = "/api/stream",
	open: (u: string) => EventSourceLike = (u) => new EventSource(u),
	check?: () => Promise<SessionResult>,
): Stream {
	let source = open(url);
	let state: StreamState = { status: "connecting", items: new Map() };
	const subscribers = new Set<(s: StreamState) => void>();
	let done = false;
	let inFlight = false;
	// An error that arrived while a check was running. If the check then does
	// not end the session and the source is closed, that error was the last
	// one the browser will send, so one more check runs. Bounded by events.
	let dropped = false;
	let attempt = 0;
	let timer: ReturnType<typeof setTimeout> | undefined;

	const set = (next: StreamState) => {
		state = next;
		for (const run of [...subscribers]) run(state);
	};

	const schedule = () => {
		if (timer !== undefined) return;
		set({ ...state, status: "connecting" });
		const delay =
			RETRY_DELAYS_MS[Math.min(attempt, RETRY_DELAYS_MS.length - 1)];
		attempt += 1;
		timer = setTimeout(() => {
			timer = undefined;
			if (done) return;
			source.close();
			source = open(url);
			attach(source);
		}, delay);
	};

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
				} else if (source.readyState === 2) {
					schedule();
				}
			});
	};

	const attach = (src: EventSourceLike) => {
		src.addEventListener("open", () => {
			if (src !== source) return;
			attempt = 0;
			set({ ...state, status: "live" });
		});
		src.addEventListener("error", () => {
			if (src !== source || done) return;
			set({
				...state,
				status: src.readyState === 2 && !check ? "closed" : "connecting",
			});
			if (!check) return;
			if (inFlight) {
				dropped = true;
				return;
			}
			runCheck(check);
		});
		src.addEventListener("snapshot", (e) => {
			if (src !== source) return;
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
			src.addEventListener(topic, (e) => {
				if (src !== source) return;
				const it = asItem(parse(e.data));
				if (!it) return;
				const items = new Map(state.items);
				if (it.removed) items.delete(itemId(it.source, it.key));
				else items.set(itemId(it.source, it.key), it);
				set({ ...state, items });
			});
		}
	};

	attach(source);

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
			if (timer !== undefined) clearTimeout(timer);
			timer = undefined;
			source.close();
		},
	};
}
