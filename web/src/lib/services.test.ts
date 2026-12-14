import { describe, expect, test } from "vitest";
import { FakeSource, item } from "./fakeSource";
import { formatUtc } from "./repos";
import { serviceRows } from "./services";
import { connectStream } from "./stream";

const svc = (
	name: string,
	state: string,
	extra: Record<string, unknown> = {},
) => ({ name, contract: true, state, version: null, status: null, ...extra });

const sitem = (
	name: string,
	body: unknown,
	extra: { stale?: boolean; fetched_at_ms?: number } = {},
) => item("contract", `service/${name}`, body, { topic: "services", ...extra });

function rowsOf(list: ReturnType<typeof item>[]) {
	const src = new FakeSource();
	const s = connectStream("/x", () => src);
	src.emit("snapshot", { items: list });
	return serviceRows(s.current().items);
}

const T = Date.UTC(2026, 11, 14, 9, 30);

describe("serviceRows", () => {
	test("a service with no contract is listed as 'no contract yet', even when stale", () => {
		for (const stale of [false, true]) {
			const [r] = rowsOf([
				sitem("a", svc("a", "no_contract", { contract: false }), { stale }),
			]);
			expect(r.stateText).toBe("no contract yet");
			expect(r.version).toBeNull();
			expect(r.lastSeen).toBe("never");
		}
	});

	test("one row per service, sorted by name", () => {
		const rows = rowsOf([
			sitem("b", svc("b", "fresh")),
			sitem("a", svc("a", "down")),
			sitem("c", svc("c", "unknown")),
		]);
		expect(rows.map((r) => r.name)).toEqual(["a", "b", "c"]);
	});

	test("state texts", () => {
		const text = (state: string) =>
			rowsOf([sitem("a", svc("a", state))])[0].stateText;
		expect(text("fresh")).toBe("fresh");
		expect(text("stale")).toBe("stale");
		expect(text("down")).toBe("down");
		expect(text("unknown")).toBe("not seen yet");
		expect(text("booting")).toBe("booting");
	});

	test("the stream's stale flag turns only fresh into stale", () => {
		const text = (state: string) =>
			rowsOf([sitem("a", svc("a", state), { stale: true })])[0].stateText;
		expect(text("fresh")).toBe("stale");
		expect(text("down")).toBe("down");
		expect(text("unknown")).toBe("not seen yet");
	});

	test("last seen and version", () => {
		const status = { version: "1" };
		const rows = rowsOf([
			sitem("a", svc("a", "fresh", { status, version: "1.0" }), {
				fetched_at_ms: T,
			}),
			sitem("b", svc("b", "stale", { status }), { fetched_at_ms: T }),
			sitem("c", svc("c", "down", { status }), { fetched_at_ms: T }),
			sitem("d", svc("d", "down")),
			sitem("e", svc("e", "fresh", { status }), {
				stale: true,
				fetched_at_ms: T,
			}),
		]);
		expect(rows.map((r) => r.lastSeen)).toEqual([
			"now",
			"2026-12-14 09:30 UTC",
			"2026-12-14 09:30 UTC",
			"never",
			"2026-12-14 09:30 UTC",
		]);
		expect(rows.map((r) => r.version)).toEqual(["1.0", null, null, null, null]);
	});

	test("other topics, sources and keys give no row", () => {
		const b = svc("a", "fresh");
		expect(
			rowsOf([
				item("contract", "service/a", b),
				item("github", "service/a", b, { topic: "services" }),
				item("contract", "manifest/x", b, { topic: "services" }),
			]),
		).toEqual([]);
	});

	test("malformed bodies give no row and no throw", () => {
		for (const body of [
			null,
			3,
			"junk",
			[],
			{ state: "fresh" },
			{ name: "x", state: 7 },
		]) {
			expect(rowsOf([sitem("x", body)])).toEqual([]);
		}
	});
});

describe("formatUtc", () => {
	test("is absolute UTC", () => {
		expect(formatUtc(new Date(T))).toBe("2026-12-14 09:30 UTC");
	});
});
