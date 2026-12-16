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
	expect(v.rows.map((r) => r.name)).toEqual(["ab120000…", "cd340000…"]);
	expect(v.rows[0].zone).toBe(ZA);
	expect(v.rows[1]).toMatchObject({
		requests: "12,345",
		bytes: "5.0 MiB",
		statuses: "1xx 0, 2xx 12,000, 3xx 200, 4xx 100, 5xx 45",
	});
	expect(v.rows[0].statuses).toBe("1xx 0, 2xx 1, 3xx 0, 4xx 0, 5xx 0, other 3");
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
	expect(r.dayLine).toEqual([100, 120]);
	expect(r.hourLine).toEqual([4, 5]);
	// A full newest day stays.
	const full = trendOf([{ zone: ZA, day: [q(START, 9, 24)], hour: [] }]);
	expect(trafficView(snap([zone(ZA)]), full).rows[0].dayLine).toEqual([9]);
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
