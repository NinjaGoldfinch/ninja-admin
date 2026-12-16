import { expect, test } from "vitest";
import { item } from "./fakeSource";
import {
	captionOf,
	parseSnapshot,
	parseStorageTrend,
	STORAGE_TEXT,
	storageView,
} from "./storage";

const H = 3_600_000;
const START = Date.UTC(2026, 11, 16, 8);

const bucket = (name: string, over: Record<string, unknown> = {}) => ({
	bucket: name,
	bytes: 5_242_880,
	objects: 1200,
	operations: {
		GetObject: 900,
		PutObject: 50,
		ListObjects: 40,
		HeadObject: 10,
	},
	operations_total: 1000,
	download_bytes: 2048,
	upload_bytes: 1_048_576,
	...over,
});

const snap = (buckets: unknown[], stale = false) =>
	item(
		"cloudflare",
		"r2",
		{ provider: "r2", start_ms: START, end_ms: START + H, buckets },
		{ topic: "storage", stale },
	);

const pt = (start_ms: number, over: Record<string, unknown> = {}) => ({
	start_ms,
	hours: 1,
	bytes: 100,
	objects: 10,
	operations_total: 5,
	download_bytes: 0,
	upload_bytes: 0,
	...over,
});

const trendOf = (buckets: unknown[], truncated = false) =>
	parseStorageTrend({ days: 30, hours: 48, truncated, buckets });

test("a bucket shows size, objects, operations with the top three, and egress", () => {
	const v = storageView(snap([bucket("alpha")]), null);
	expect(v.rows).toHaveLength(1);
	expect(v.rows[0]).toMatchObject({
		bucket: "alpha",
		size: "5.0 MiB",
		objects: "1,200",
		operations: "1,000 (GetObject 900, PutObject 50, ListObjects 40)",
		egress: "down 2.0 KiB, up 1.0 MiB",
	});
	expect(v.caption).toBe("Hour 08:00–09:00 UTC, 2026-12-16");
	expect(v.stale).toBe(false);
});

test("ties among action types go by name", () => {
	const b = bucket("a", {
		operations: { B: 5, A: 5, C: 5, D: 5 },
		operations_total: 20,
	});
	expect(storageView(snap([b]), null).rows[0].operations).toBe(
		"20 (A 5, B 5, C 5)",
	);
});

test("a stale item shows on the view", () => {
	expect(storageView(snap([bucket("a")], true), null).stale).toBe(true);
});

test("no size and no trend shows 'no size yet', never 0", () => {
	const b = bucket("quiet", { bytes: null, objects: null });
	const r = storageView(snap([b]), null).rows[0];
	expect(r.size).toBe(STORAGE_TEXT.noSize);
	expect(r.objects).toBe("—");
	// A trend with no size for it says the same.
	const t = trendOf([
		{
			bucket: "quiet",
			day: [pt(START, { bytes: null, objects: null })],
			hour: [],
		},
	]);
	expect(storageView(snap([b]), t).rows[0].size).toBe("no size yet");
});

test("a null size takes the newest known size from the hours, then the days", () => {
	const b = bucket("a", { bytes: null, objects: null });
	const hours = trendOf([
		{
			bucket: "a",
			day: [pt(START - 24 * H, { bytes: 1024 })],
			hour: [
				pt(START - 5 * H, { bytes: 2048, objects: 7 }),
				pt(START - 3 * H, { bytes: 4096, objects: 9 }),
				pt(START, { bytes: null, objects: null }),
			],
		},
	]);
	const r = storageView(snap([b]), hours).rows[0];
	expect(r.size).toBe("4.0 KiB (last known 2026-12-16 05:00 UTC)");
	expect(r.objects).toBe("9 (last known 2026-12-16 05:00 UTC)");
	const days = trendOf([
		{
			bucket: "a",
			day: [pt(Date.UTC(2026, 11, 14), { bytes: 1024, objects: 3 })],
			hour: [pt(START, { bytes: null, objects: null })],
		},
	]);
	const d = storageView(snap([b]), days).rows[0];
	expect(d.size).toBe("1.0 KiB (last known 2026-12-14 UTC)");
	expect(d.objects).toBe("3 (last known 2026-12-14 UTC)");
});

test("a bucket only in the trend is a quiet row, sorted by name", () => {
	const t = trendOf([
		{
			bucket: "quiet",
			day: [pt(START, { bytes: 2048 })],
			hour: [pt(START, { bytes: 2048 })],
		},
	]);
	const v = storageView(snap([bucket("zeta")]), t);
	expect(v.rows.map((r) => r.bucket)).toEqual(["quiet", "zeta"]);
	const q = v.rows[0];
	expect(q.operations).toBe("—");
	expect(q.egress).toBe("—");
	expect(q.size).toBe("2.0 KiB (last known 2026-12-16 08:00 UTC)");
});

test("the day line keeps the partial newest day: a size is a level", () => {
	const t = trendOf([
		{
			bucket: "a",
			day: [
				pt(START - 24 * H, { hours: 24, bytes: 10 }),
				pt(START, { hours: 3, bytes: 12 }),
			],
			hour: [pt(START, { operations_total: 8 })],
		},
	]);
	const r = storageView(snap([bucket("a")]), t).rows[0];
	expect(r.sizeLine).toEqual([10, 12]);
	expect(r.operationsLine).toEqual([8]);
});

test("truncated shows on the view", () => {
	expect(storageView(snap([]), trendOf([], true)).truncated).toBe(true);
	expect(storageView(snap([]), trendOf([], false)).truncated).toBe(false);
	expect(storageView(snap([]), null).truncated).toBe(false);
});

test("an off-shape body or trend is refused", () => {
	expect(parseSnapshot({ buckets: "x" })).toBeNull();
	expect(
		parseSnapshot({
			start_ms: 1,
			end_ms: 2,
			buckets: [bucket("a", { bytes: -1 })],
		}),
	).toBeNull();
	expect(
		parseSnapshot({
			start_ms: 1,
			end_ms: 2,
			buckets: [bucket("a", { operations: { X: "1" } })],
		}),
	).toBeNull();
	expect(
		storageView(item("cloudflare", "r2", "nope", { topic: "storage" }), null)
			.unreadable,
	).toBe(true);
	expect(
		parseStorageTrend({
			truncated: false,
			buckets: [{ bucket: "a", day: [{}], hour: [] }],
		}),
	).toBeNull();
	expect(parseStorageTrend({ truncated: 1, buckets: [] })).toBeNull();
	expect(parseStorageTrend(null)).toBeNull();
});

test("the caption is built by hand in UTC", () => {
	const s = parseSnapshot({
		start_ms: Date.UTC(2026, 11, 16, 23),
		end_ms: Date.UTC(2026, 11, 17),
		buckets: [],
	});
	expect(s && captionOf(s)).toBe("Hour 23:00–00:00 UTC, 2026-12-16");
});
