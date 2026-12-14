import type { EventSourceLike } from "./stream";

// A hand-written EventSource for tests: records listeners and lets the test
// emit events.
export class FakeSource implements EventSourceLike {
	readyState = 0;
	closed = false;
	private listeners = new Map<string, ((e: { data: string }) => void)[]>();
	addEventListener(type: string, fn: (e: { data: string }) => void): void {
		this.listeners.set(type, [...(this.listeners.get(type) ?? []), fn]);
	}
	close(): void {
		this.closed = true;
		this.readyState = 2;
	}
	emit(type: string, data: unknown): void {
		const raw = typeof data === "string" ? data : JSON.stringify(data);
		for (const fn of this.listeners.get(type) ?? []) fn({ data: raw });
	}
}

export function item(
	source: string,
	key: string,
	body: unknown,
	extra: {
		stale?: boolean;
		removed?: boolean;
		topic?: string;
		fetched_at_ms?: number;
	} = {},
) {
	return {
		topic: extra.topic ?? "repos",
		source,
		key,
		body,
		fetched_at_ms: extra.fetched_at_ms ?? 1,
		stale: extra.stale ?? false,
		removed: extra.removed ?? false,
	};
}
