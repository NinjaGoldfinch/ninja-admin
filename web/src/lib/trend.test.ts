import { expect, test } from "vitest";
import { formatCount, hasPoints, loadTrend, sparkline } from "./trend";

test("an empty series, or one of nulls, draws nothing", () => {
	expect(sparkline([], 96, 24).segments).toEqual([]);
	expect(sparkline([null, null], 96, 24).segments).toEqual([]);
	expect(hasPoints([])).toBe(false);
	expect(hasPoints([null, 0])).toBe(true);
});

test("one point and a flat series are drawn at mid-height", () => {
	expect(sparkline([5], 96, 24).segments).toEqual(["2,12 94,12"]);
	expect(sparkline([3, 3, 3], 96, 24).segments).toEqual(["2,12 48,12 94,12"]);
});

test("a rising series goes from the bottom to the top", () => {
	expect(sparkline([0, 10], 96, 24).segments).toEqual(["2,22 94,2"]);
});

test("a null breaks the line into segments, and a lone point is a dot", () => {
	const s = sparkline([1, 2, null, 3, null, 4], 100, 20).segments;
	expect(s.length).toBe(3);
	expect(s[1].split(" ").length).toBe(2);
	expect(s[1].split(" ")[0]).toBe(s[1].split(" ")[1]);
});

test("coordinates are rounded to a tenth", () => {
	const s = sparkline([1, 2, 4], 97, 23).segments[0];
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
