import { expect, test } from "vitest";
import { item } from "./fakeSource";
import {
	completeDays,
	parseSnapshot,
	parseTrafficTrend,
	shortZone,
	trafficView,
} from "./traffic";

const H = 3_600_000;
const START = Date.UTC(2026, 11, 16, 8);
const ZA = `ab12${"0".repeat(28)}`;
const ZB = `cd34${"0".repeat(28)}`;

const zone = (id: string, over: Record<string, unknown> = {}) => ({
	zone: id,
	requests: 12345,
	bytes: 5_242_880,
	statuses: {
		"1xx": 0,
		"2xx": 12000,
		"3xx": 200,
		"4xx": 100,
		"5xx": 45,
		other: 0,
	},
	...over,
});

const snap = (zones: unknown[], stale = false) =>
	item(
		"cloudflare",
		"zones",
		{ start_ms: START, end_ms: START + H, zones },
		{ topic: "traffic", stale },
	);

const q = (start_ms: number, requests: number, hours = 1) => ({
	start_ms,
	hours,
	requests,
	bytes: requests * 10,
	"1xx": 0,
	"2xx": requests,
	"3xx": 0,
	"4xx": 0,
	"5xx": 0,
	other: 0,
});

const trendOf = (zones: unknown[]) =>
	parseTrafficTrend({ days: 30, hours: 48, zones });

test("a zone shows by the start of its id, with requests, bytes and classes", () => {
	const v = trafficView(
		snap([
			zone(ZB),
			zone(ZA, {
				statuses: {
					"1xx": 0,
					"2xx": 1,
					"3xx": 0,
					"4xx": 0,
					"5xx": 0,
					other: 3,
				},
			}),
		]),
		null,
	);
	expect(v.rows.map((r) => r.label)).toEqual(["ab120000…", "cd340000…"]);
	expect(v.unnamed).toBe(true);
	expect(v.rows[0].zone).toBe(ZA);
	expect(v.rows[1]).toMatchObject({
		requests: "12,345",
		bytes: "5.0 MiB",
		c2xx: "12,000",
		c3xx: "200",
		c4xx: "100",
		c5xx: "45",
		has5xx: true,
		extra: "",
	});
	expect(v.rows[0]).toMatchObject({
		c2xx: "1",
		c5xx: "0",
		has5xx: false,
		extra: "other 3",
	});
	expect(v.caption).toBe("Hour 08:00–09:00 UTC, 2026-12-16");
	expect(shortZone(ZA)).toBe("ab120000…");
});

test("a stale item shows on the view", () => {
	expect(trafficView(snap([zone(ZA)], true), null).stale).toBe(true);
	expect(trafficView(snap([zone(ZA)]), null).stale).toBe(false);
});

test("the day line leaves out a newest day of fewer than 24 hours; the hour line keeps all", () => {
	const day = [
		q(START - 48 * H, 100, 24),
		q(START - 24 * H, 120, 24),
		q(START, 30, 9),
	];
	const t = trendOf([{ zone: ZA, day, hour: [q(START - H, 4), q(START, 5)] }]);
	const r = trafficView(snap([zone(ZA)]), t).rows[0];
	expect(r.dayLine.map((p) => p.value)).toEqual([100, 120]);
	expect(r.hourLine).toEqual([
		{ start_ms: START - H, value: 4 },
		{ start_ms: START, value: 5 },
	]);
	// A full newest day stays.
	const full = trendOf([{ zone: ZA, day: [q(START, 9, 24)], hour: [] }]);
	expect(trafficView(snap([zone(ZA)]), full).rows[0].dayLine).toEqual([
		{ start_ms: START, value: 9 },
	]);
	expect(completeDays([])).toEqual([]);
});

test("a failed trend leaves the rows with empty lines", () => {
	const r = trafficView(snap([zone(ZA)]), null).rows[0];
	expect(r.dayLine).toEqual([]);
	expect(r.hourLine).toEqual([]);
});

test("an off-shape body or trend is refused", () => {
	expect(
		parseSnapshot({
			start_ms: 1,
			end_ms: 2,
			zones: [zone(ZA, { requests: -1 })],
		}),
	).toBeNull();
	expect(
		parseSnapshot({
			start_ms: 1,
			end_ms: 2,
			zones: [zone(ZA, { statuses: {} })],
		}),
	).toBeNull();
	expect(
		trafficView(item("cloudflare", "zones", 5, { topic: "traffic" }), null)
			.unreadable,
	).toBe(true);
	expect(
		parseTrafficTrend({
			zones: [{ zone: ZA, day: [{ start_ms: 1 }], hour: [] }],
		}),
	).toBeNull();
	expect(parseTrafficTrend({ zones: "x" })).toBeNull();
});

test("a name is shown, and a missing or null one falls back to the id", () => {
	const v = trafficView(
		snap([
			zone(ZA),
			zone(ZB, { name: "example.com" }),
			zone(`ef56${"0".repeat(28)}`, { name: null }),
		]),
		null,
	);
	expect(v.rows.map((r) => r.label)).toEqual([
		"ab120000…",
		"ef560000…",
		"example.com",
	]);
	expect(v.rows[2].zone).toBe(ZB);
	expect(v.unnamed).toBe(true);
});

test("rows sort by the shown name, then the id; no note when all are named", () => {
	const v = trafficView(
		snap([
			zone(ZA, { name: "www.example.com" }),
			zone(ZB, { name: "api.example.com" }),
		]),
		null,
	);
	expect(v.rows.map((r) => r.zone)).toEqual([ZB, ZA]);
	expect(v.unnamed).toBe(false);
	const same = trafficView(
		snap([
			zone(ZB, { name: "example.com" }),
			zone(ZA, { name: "example.com" }),
		]),
		null,
	);
	expect(same.rows.map((r) => r.zone)).toEqual([ZA, ZB]);
});

test("a name of the wrong shape makes the body off-shape", () => {
	for (const name of [5, "", {}, [], false]) {
		expect(
			parseSnapshot({
				start_ms: 1,
				end_ms: 2,
				zones: [zone(ZA, { name })],
			}),
		).toBeNull();
	}
});

test("1xx and other show only when above 0", () => {
	const statuses = {
		"1xx": 2,
		"2xx": 0,
		"3xx": 0,
		"4xx": 0,
		"5xx": 0,
		other: 1234,
	};
	expect(trafficView(snap([zone(ZA, { statuses })]), null).rows[0].extra).toBe(
		"1xx 2, other 1,234",
	);
});
