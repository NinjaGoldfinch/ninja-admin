import { afterEach, describe, expect, test, vi } from "vitest";
import type { SessionResult } from "./auth";
import { FakeSource, item } from "./fakeSource";
import { connectStream, RETRY_DELAYS_MS } from "./stream";

function setup() {
	const src = new FakeSource();
	let opened = 0;
	const stream = connectStream("/api/stream", () => {
		opened += 1;
		return src;
	});
	return { src, stream, opened: () => opened };
}

describe("connectStream", () => {
	test("a snapshot fills the items", () => {
		const { src, stream } = setup();
		src.emit("snapshot", {
			items: [item("github", "a", 1), item("github", "b", 2)],
		});
		expect(stream.current().items.size).toBe(2);
		expect(stream.item("github", "a")?.body).toBe(1);
	});

	test("a second snapshot replaces everything", () => {
		const { src, stream } = setup();
		src.emit("snapshot", {
			items: [item("github", "a", 1), item("github", "b", 2)],
		});
		src.emit("snapshot", { items: [item("github", "b", 3)] });
		expect(stream.item("github", "a")).toBeUndefined();
		expect(stream.item("github", "b")?.body).toBe(3);
	});

	test("a topic event updates one item and a stale change shows", () => {
		const { src, stream } = setup();
		src.emit("snapshot", {
			items: [item("github", "a", 1), item("github", "b", 2)],
		});
		src.emit("repos", item("github", "a", 9, { stale: true }));
		expect(stream.item("github", "a")?.body).toBe(9);
		expect(stream.item("github", "a")?.stale).toBe(true);
		expect(stream.item("github", "b")?.body).toBe(2);
	});

	test("a traffic event updates items", () => {
		const { src, stream } = setup();
		src.emit(
			"traffic",
			item("cloudflare", "zones", { zones: [] }, { topic: "traffic" }),
		);
		expect(stream.item("cloudflare", "zones")?.topic).toBe("traffic");
		src.emit(
			"traffic",
			item("cloudflare", "zones", null, { topic: "traffic", removed: true }),
		);
		expect(stream.item("cloudflare", "zones")).toBeUndefined();
	});

	test("removed deletes the item, and a null body is kept", () => {
		const { src, stream } = setup();
		src.emit("repos", item("github", "a", null));
		expect(stream.item("github", "a")?.body).toBeNull();
		src.emit("repos", item("github", "a", null, { removed: true }));
		expect(stream.item("github", "a")).toBeUndefined();
	});

	test("bad JSON and badly shaped items are ignored", () => {
		const { src, stream } = setup();
		src.emit("repos", "{not json");
		src.emit("repos", { source: "github" });
		src.emit("snapshot", "nope");
		src.emit("snapshot", { items: [{ nope: 1 }, item("github", "a", 1)] });
		expect(stream.current().items.size).toBe(1);
	});

	test("it never reconnects by itself", () => {
		const { src, stream, opened } = setup();
		src.emit("error", "");
		expect(stream.current().status).toBe("connecting");
		src.emit("open", "");
		expect(stream.current().status).toBe("live");
		expect(opened()).toBe(1);
	});

	test("error with a closed source gives closed", () => {
		const { src, stream } = setup();
		src.readyState = 2;
		src.emit("error", "");
		expect(stream.current().status).toBe("closed");
	});

	test("subscribers are told and can unsubscribe", () => {
		const { src, stream } = setup();
		const seen: number[] = [];
		const off = stream.subscribe((s) => seen.push(s.items.size));
		src.emit("repos", item("github", "a", 1));
		off();
		src.emit("repos", item("github", "b", 1));
		expect(seen).toEqual([0, 1]);
	});

	test("close closes the source", () => {
		const { src, stream } = setup();
		stream.close();
		expect(src.closed).toBe(true);
	});
});

describe("connectStream with a session check", () => {
	function withCheck(result: () => Promise<"ok" | "signed_out" | "unknown">) {
		const src = new FakeSource();
		let opened = 0;
		let checks = 0;
		const stream = connectStream(
			"/api/stream",
			() => {
				opened += 1;
				return src;
			},
			() => {
				checks += 1;
				return result();
			},
		);
		return { src, stream, opened: () => opened, checks: () => checks };
	}
	const settle = () => new Promise((r) => setTimeout(r, 0));

	test("signed_out closes the source, sets the status and opens nothing more", async () => {
		const { src, stream, opened, checks } = withCheck(async () => "signed_out");
		src.emit("error", "");
		await settle();
		expect(src.closed).toBe(true);
		expect(stream.current().status).toBe("signed_out");
		expect(opened()).toBe(1);
		src.emit("error", "");
		await settle();
		expect(checks()).toBe(1);
		expect(opened()).toBe(1);
	});

	test("a burst of errors runs one check", async () => {
		let release: (v: "ok") => void = () => {};
		const { src, checks } = withCheck(
			() => new Promise((r) => (release = r as (v: "ok") => void)),
		);
		src.emit("error", "");
		src.emit("error", "");
		src.emit("error", "");
		expect(checks()).toBe(1);
		release("ok");
		await settle();
		src.emit("error", "");
		expect(checks()).toBe(2);
	});

	test.each(["ok", "unknown"] as const)("%s changes nothing", async (r) => {
		const { src, stream } = withCheck(async () => r);
		src.emit("error", "");
		await settle();
		expect(src.closed).toBe(false);
		expect(stream.current().status).toBe("connecting");
	});

	test("a rejected check counts as unknown", async () => {
		const { src, stream } = withCheck(() => Promise.reject(new Error("x")));
		src.emit("error", "");
		await settle();
		expect(src.closed).toBe(false);
		expect(stream.current().status).toBe("connecting");
	});

	test("close before the check settles leaves the status alone", async () => {
		let release: (v: "signed_out") => void = () => {};
		const { src, stream } = withCheck(
			() => new Promise((r) => (release = r as (v: "signed_out") => void)),
		);
		src.emit("error", "");
		stream.close();
		release("signed_out");
		await settle();
		expect(stream.current().status).not.toBe("signed_out");
	});

	test("an error dropped while a check runs is checked again once the source is closed", async () => {
		const answers: ((v: "unknown" | "signed_out") => void)[] = [];
		const { src, stream, checks } = withCheck(
			() => new Promise((r) => answers.push(r)),
		);
		src.emit("error", "");
		src.readyState = 2;
		src.emit("error", "");
		expect(checks()).toBe(1);
		answers[0]("unknown");
		await settle();
		expect(checks()).toBe(2);
		answers[1]("signed_out");
		await settle();
		expect(stream.current().status).toBe("signed_out");
		expect(src.closed).toBe(true);
	});

	test("a dropped error with the source still open runs no extra check", async () => {
		const answers: ((v: "unknown") => void)[] = [];
		const { src, checks } = withCheck(
			() => new Promise((r) => answers.push(r as (v: "unknown") => void)),
		);
		src.emit("error", "");
		src.emit("error", "");
		answers[0]("unknown");
		await settle();
		expect(checks()).toBe(1);
	});

	test("with no check an error does nothing more", () => {
		const { src, stream } = setup();
		src.emit("error", "");
		expect(stream.current().status).toBe("connecting");
	});
});

describe("reopening a closed source", () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	function reopening(answer: () => SessionResult = () => "unknown") {
		vi.useFakeTimers();
		const sources: FakeSource[] = [];
		let checks = 0;
		const stream = connectStream(
			"/api/stream",
			() => {
				const s = new FakeSource();
				sources.push(s);
				return s;
			},
			async () => {
				checks += 1;
				return answer();
			},
		);
		// The browser gave up on the newest source.
		const fail = async () => {
			const s = sources[sources.length - 1];
			s.readyState = 2;
			s.emit("error", "");
			await vi.advanceTimersByTimeAsync(0);
		};
		return { sources, stream, fail, checks: () => checks };
	}

	test("closed and unknown shows connecting and reopens after 2 s", async () => {
		const { sources, stream, fail } = reopening();
		await fail();
		expect(stream.current().status).toBe("connecting");
		await vi.advanceTimersByTimeAsync(1999);
		expect(sources).toHaveLength(1);
		await vi.advanceTimersByTimeAsync(1);
		expect(sources).toHaveLength(2);
	});

	test("repeated failures wait 2, 4, 8, 16, 30 and 30 s", async () => {
		const { sources, fail } = reopening();
		expect(RETRY_DELAYS_MS).toEqual([2000, 4000, 8000, 16000, 30000]);
		let n = 1;
		for (const delay of [2000, 4000, 8000, 16000, 30000, 30000]) {
			await fail();
			await vi.advanceTimersByTimeAsync(delay - 1);
			expect(sources).toHaveLength(n);
			await vi.advanceTimersByTimeAsync(1);
			n += 1;
			expect(sources).toHaveLength(n);
		}
	});

	test("a good open resets the wait to 2 s", async () => {
		const { sources, fail } = reopening();
		await fail();
		await vi.advanceTimersByTimeAsync(2000);
		await fail();
		await vi.advanceTimersByTimeAsync(4000);
		expect(sources).toHaveLength(3);
		sources[2].emit("open", "");
		await fail();
		await vi.advanceTimersByTimeAsync(2000);
		expect(sources).toHaveLength(4);
	});

	test("every reopen runs a fresh check", async () => {
		const { sources, fail, checks } = reopening();
		await fail();
		expect(checks()).toBe(1);
		await vi.advanceTimersByTimeAsync(2000);
		await fail();
		expect(checks()).toBe(2);
		expect(sources).toHaveLength(2);
	});

	test("signed_out on a retry stops for good with no timer left", async () => {
		let answer: SessionResult = "unknown";
		const { sources, stream, fail } = reopening(() => answer);
		await fail();
		await vi.advanceTimersByTimeAsync(2000);
		answer = "signed_out";
		await fail();
		expect(stream.current().status).toBe("signed_out");
		expect(sources[1].closed).toBe(true);
		expect(vi.getTimerCount()).toBe(0);
		await vi.advanceTimersByTimeAsync(120000);
		expect(sources).toHaveLength(2);
	});

	test("close during a wait opens nothing more and leaves no timer", async () => {
		const { sources, stream, fail } = reopening();
		await fail();
		expect(vi.getTimerCount()).toBe(1);
		stream.close();
		expect(vi.getTimerCount()).toBe(0);
		await vi.advanceTimersByTimeAsync(120000);
		expect(sources).toHaveLength(1);
	});

	test("events from an old source are ignored", async () => {
		const { sources, stream, fail } = reopening();
		await fail();
		await vi.advanceTimersByTimeAsync(2000);
		sources[1].emit("open", "");
		expect(stream.current().status).toBe("live");
		sources[0].emit("error", "");
		sources[0].emit("repos", item("github", "old", 1));
		await vi.advanceTimersByTimeAsync(0);
		expect(stream.current().status).toBe("live");
		expect(stream.item("github", "old")).toBeUndefined();
	});

	test("closed and ok also reopens", async () => {
		const { sources, fail } = reopening(() => "ok");
		await fail();
		await vi.advanceTimersByTimeAsync(2000);
		expect(sources).toHaveLength(2);
	});

	test("with no check function a closed source stays closed", async () => {
		vi.useFakeTimers();
		const sources: FakeSource[] = [];
		const stream = connectStream("/api/stream", () => {
			const s = new FakeSource();
			sources.push(s);
			return s;
		});
		sources[0].readyState = 2;
		sources[0].emit("error", "");
		expect(stream.current().status).toBe("closed");
		expect(vi.getTimerCount()).toBe(0);
		await vi.advanceTimersByTimeAsync(120000);
		expect(sources).toHaveLength(1);
	});

	test("a closed source never shows closed while it retries", async () => {
		const { sources, stream, fail } = reopening();
		const seen: string[] = [];
		stream.subscribe((st) => seen.push(st.status));
		await fail();
		await vi.advanceTimersByTimeAsync(2000);
		await fail();
		await vi.advanceTimersByTimeAsync(4000);
		sources[2].emit("open", "");
		expect(sources).toHaveLength(3);
		expect(seen).not.toContain("closed");
		expect(seen[seen.length - 1]).toBe("live");
	});

	test("the old source is closed before the new one opens", async () => {
		vi.useFakeTimers();
		const sources: FakeSource[] = [];
		let oldClosedAtOpen: boolean | undefined;
		connectStream(
			"/api/stream",
			() => {
				if (sources.length === 1) oldClosedAtOpen = sources[0].closed;
				const s = new FakeSource();
				sources.push(s);
				return s;
			},
			async () => "unknown",
		);
		sources[0].readyState = 2;
		sources[0].emit("error", "");
		await vi.advanceTimersByTimeAsync(2000);
		expect(sources).toHaveLength(2);
		expect(oldClosedAtOpen).toBe(true);
		expect(sources[0].closed).toBe(true);
		expect(sources[1].closed).toBe(false);
	});

	test("two errors on a closed source in one tick leave one timer", async () => {
		const { sources } = reopening();
		sources[0].readyState = 2;
		sources[0].emit("error", "");
		sources[0].emit("error", "");
		await vi.advanceTimersByTimeAsync(0);
		await vi.advanceTimersByTimeAsync(0);
		expect(vi.getTimerCount()).toBe(1);
		await vi.advanceTimersByTimeAsync(2000);
		expect(sources).toHaveLength(2);
	});

	test("a source the browser is still retrying is left alone", async () => {
		const { sources, stream, checks } = reopening();
		sources[0].emit("error", "");
		await vi.advanceTimersByTimeAsync(0);
		expect(checks()).toBe(1);
		expect(stream.current().status).toBe("connecting");
		expect(vi.getTimerCount()).toBe(0);
	});

	test("an always-unknown check is no tight loop", async () => {
		const { sources, fail } = reopening();
		for (let t = 0; t < 120000; t += 1000) {
			await fail();
			await vi.advanceTimersByTimeAsync(1000);
		}
		expect(sources.length).toBeLessThanOrEqual(8);
	});
});
