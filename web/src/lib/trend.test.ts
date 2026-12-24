import { expect, test } from "vitest";
import { formatCount, loadTrend, rangeText, sparkline } from "./trend";

const H = 3_600_000;
const at = (i: number, value: number | null) => ({ start_ms: i * H, value });
const series = (...values: (number | null)[]) => values.map((v, i) => at(i, v));
const own = (p: ReturnType<typeof series>, format?: (n: number) => string) =>
	sparkline(p, H, 96, 24, "own", format).segments;
const zeroBased = (p: ReturnType<typeof series>) =>
	sparkline(p, H, 96, 24, "zero").segments;

test("fewer than two known points is not a trend", () => {
	for (const p of [
		series(),
		series(null, null),
		series(5),
		series(null, 5, null),
	]) {
		expect(own(p)).toEqual([]);
		expect(zeroBased(p)).toEqual([]);
	}
});

test("a flat level is in the middle; an all-zero flow is at the bottom", () => {
	expect(own(series(3, 3, 3))).toEqual(["2,12 48,12 94,12"]);
	expect(zeroBased(series(0, 0, 0))).toEqual(["2,22 48,22 94,22"]);
	// A constant flow above zero is at the top: its scale starts at 0.
	expect(zeroBased(series(7, 7))).toEqual(["2,2 94,2"]);
});

test("a flow starts at 0 and a level at its lowest value", () => {
	expect(zeroBased(series(5, 10))).toEqual(["2,12 94,2"]);
	expect(own(series(5, 10))).toEqual(["2,22 94,2"]);
});

test("a level whose ends read the same is drawn flat", () => {
	const coarse = (n: number) => `${Math.round(n / 1000)}k`;
	expect(own(series(31_001, 31_200, 31_002), coarse)).toEqual([
		"2,12 48,12 94,12",
	]);
	// A flow keeps its shape.
	expect(
		sparkline(series(31_001, 31_200), H, 96, 24, "zero", coarse).segments[0],
	).not.toBe("2,12 94,12");
});

test("points are placed by time, and a missing hour is a gap", () => {
	const s = own([at(0, 0), at(1, 10), at(3, 0), at(4, 10)]);
	expect(s).toEqual(["2,22 25,2", "71,22 94,2"]);
});

test("a null breaks the line, and a lone point beside a gap is a dot", () => {
	const s = own(series(1, 2, null, 3, null, 4));
	expect(s.length).toBe(3);
	expect(s[1].split(" ").length).toBe(2);
	expect(s[1].split(" ")[0]).toBe(s[1].split(" ")[1]);
});

test("nulls at the ends keep their place in time", () => {
	expect(own(series(null, null, 1, 2, null))).toEqual(["48,22 71,2"]);
});

test("equal or unordered times give no line and never NaN", () => {
	for (const p of [
		[at(1, 1), at(1, 2)],
		[at(2, 1), at(1, 2)],
		[at(0, 1), at(2, 2), at(1, 3)],
		[at(0, 1), { start_ms: Number.NaN, value: 2 }],
		[at(0, 1), { start_ms: Number.POSITIVE_INFINITY, value: 2 }],
	]) {
		expect(own(p)).toEqual([]);
		expect(zeroBased(p)).toEqual([]);
	}
	const odd = own(series(1, Number.NaN, 2, Number.POSITIVE_INFINITY, 3));
	expect(odd.join(" ")).not.toMatch(/NaN|Infinity/);
});

test("the range is the lowest and highest value, or the one value", () => {
	expect(rangeText(series(8779, null, 5), formatCount)).toBe("5 to 8,779");
	expect(rangeText(series(3, 3), formatCount)).toBe("3");
	expect(rangeText(series(1001, 1002), () => "1.0 KiB")).toBe("1.0 KiB");
	expect(rangeText(series(null), formatCount)).toBe("");
});

test("coordinates are rounded to a tenth", () => {
	const s = sparkline(series(1, 2, 4), H, 97, 23, "own").segments[0];
	for (const pair of s.split(" ")) {
		for (const n of pair.split(",")) {
			expect(Math.round(Number(n) * 10) / 10).toBe(Number(n));
		}
	}
});

test("counts get commas by hand", () => {
	expect(formatCount(0)).toBe("0");
	expect(formatCount(999)).toBe("999");
	expect(formatCount(1000)).toBe("1,000");
	expect(formatCount(1234567)).toBe("1,234,567");
});

test("loadTrend gives ok, signed_out or failed and keeps no body text", async () => {
	const answer = (status: number, body: string) => async () =>
		new Response(body, { status });
	const parse = (v: unknown) => (v === 1 ? 1 : null);
	expect(await loadTrend("/x", parse, answer(200, "1"))).toEqual({
		kind: "ok",
		trend: 1,
	});
	expect(await loadTrend("/x", parse, answer(401, "secret"))).toEqual({
		kind: "signed_out",
	});
	for (const f of [
		answer(500, "secret"),
		answer(200, "2"),
		answer(200, "{not json"),
		async () => {
			throw new Error("secret");
		},
	]) {
		expect(await loadTrend("/x", parse, f)).toEqual({ kind: "failed" });
	}
});
