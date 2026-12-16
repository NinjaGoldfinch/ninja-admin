import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import { FakeSource, item } from "./fakeSource";
import Storage from "./Storage.svelte";
import { STORAGE_TEXT } from "./storage";
import { connectStream } from "./stream";

const H = 3_600_000;
const D = 24 * H;
const MIB = 1024 ** 2;
const START = Date.UTC(2026, 11, 16, 8);
const DAY0 = Date.UTC(2026, 11, 16);

const bucket = (name: string, over: Record<string, unknown> = {}) => ({
	bucket: name,
	bytes: 512 * MIB,
	objects: 1200,
	operations: {
		GetObject: 900,
		PutObject: 50,
		ListObjects: 40,
		HeadObject: 10,
	},
	operations_total: 1000,
	download_bytes: 3 * MIB,
	upload_bytes: 20 * MIB,
	...over,
});

const body = (buckets: unknown[]) => ({
	provider: "r2",
	start_ms: START,
	end_ms: START + H,
	buckets,
});

const snapItem = (buckets: unknown[], stale = false) =>
	item("cloudflare", "r2", body(buckets), { topic: "storage", stale });

const point = (start_ms: number, over: Record<string, unknown> = {}) => ({
	start_ms,
	hours: 1,
	bytes: 100 * MIB,
	objects: 10,
	operations_total: 5,
	download_bytes: 0,
	upload_bytes: 0,
	...over,
});

// A series that rises and has one gap: deterministic, no clock.
const days = (base: number) =>
	Array.from({ length: 30 }, (_, i) =>
		point(DAY0 - (29 - i) * D, {
			hours: i === 29 ? 8 : 24,
			bytes: (base + i * 3 + (i % 5)) * MIB,
		}),
	);
const hours = (base: number) =>
	Array.from({ length: 48 }, (_, i) =>
		point(START - (47 - i) * H, {
			operations_total: base + ((i * 7) % 23) + i,
		}),
	);

const TREND = {
	days: 30,
	hours: 48,
	truncated: false,
	buckets: [
		{ bucket: "assets-prod", day: days(300), hour: hours(900) },
		{
			bucket: "backups",
			day: days(40).map((p) => ({ ...p, bytes: null, objects: null })),
			hour: hours(0).map((p) => ({ ...p, bytes: null, objects: null })),
		},
		{
			bucket: "logs-archive",
			day: [point(DAY0 - D, { hours: 24, bytes: 7 * MIB, objects: 77 })],
			hour: [point(START - 3 * H, { bytes: 8 * MIB, objects: 80 })],
		},
		{ bucket: "media-quiet", day: days(80), hour: [] },
	],
};

type Hub = { paths: string[]; status: number; trend: unknown };
const newHub = (over: Partial<Hub> = {}): Hub => ({
	paths: [],
	status: 200,
	trend: TREND,
	...over,
});
const fetcherFor = (h: Hub) => async (path: string) => {
	h.paths.push(path);
	if (h.status !== 200)
		return new Response("secret-body", { status: h.status });
	return new Response(JSON.stringify(h.trend), { status: 200 });
};

let cleanup: (() => void) | undefined;
afterEach(() => {
	cleanup?.();
	cleanup = undefined;
	document.body.innerHTML = "";
});

async function setup(
	h: Hub,
	buckets: unknown[],
	opts: { stale?: boolean; onsignedout?: () => void } = {},
) {
	await document.fonts.load('400 14px "IBM Plex Sans"');
	await document.fonts.load('500 14px "IBM Plex Sans"');
	await document.fonts.ready;
	const src = new FakeSource();
	const stream = connectStream("/x", () => src);
	const comp = mount(Storage, {
		target: document.body,
		props: {
			stream,
			fetcher: fetcherFor(h),
			onsignedout: opts.onsignedout ?? (() => {}),
		},
	});
	cleanup = () => {
		unmount(comp);
		stream.close();
	};
	src.emit("open", "");
	src.emit("snapshot", { items: [snapItem(buckets, opts.stale)] });
	await expect
		.poll(() => document.querySelectorAll("tr[data-bucket]").length)
		.toBeGreaterThan(0);
	return src;
}

const cells = (r: Element) =>
	[...r.querySelectorAll("td")].map((c) =>
		c.textContent?.replace(/\s+/g, " ").trim(),
	);
const rowsText = () =>
	[...document.querySelectorAll("tr[data-bucket]")].map(cells);
const text = () => document.body.textContent ?? "";

const BUCKETS = [
	bucket("assets-prod"),
	bucket("backups", { bytes: null, objects: null }),
	bucket("logs-archive", {
		bytes: null,
		objects: null,
		operations: {},
		operations_total: 0,
	}),
];

test("rows show size, objects, operations and egress; no size shows 'no size yet'", async () => {
	const h = newHub();
	await setup(h, BUCKETS);
	await expect.poll(() => rowsText().length).toBe(4);
	await expect
		.poll(() => document.querySelectorAll("svg").length)
		.toBeGreaterThan(0);
	expect(h.paths).toEqual(["/api/storage/trend"]);
	const rows = rowsText();
	expect(rows[0]).toEqual([
		"assets-prod",
		"512.0 MiB",
		"",
		"1,200",
		"1,000 (GetObject 900, PutObject 50, ListObjects 40)",
		"",
		"down 3.0 MiB, up 20.0 MiB",
	]);
	// No size known at all: never 0.
	expect(rows[1].slice(1, 4)).toEqual(["no size yet", "no trend yet", "—"]);
	// Last known size, from the newest hour with one.
	expect(rows[2][1]).toBe("8.0 MiB (last known 2026-12-16 05:00 UTC)");
	expect(rows[2][3]).toBe("80 (last known 2026-12-16 05:00 UTC)");
	// Only in the trend: quiet this hour.
	expect(rows[3][0]).toBe("media-quiet");
	expect(rows[3][4]).toBe("—");
	expect(rows[3][6]).toBe("—");
	expect(rows[3][5]).toBe("no trend yet");
	expect(document.querySelectorAll("[style]").length).toBe(0);
});

test("a stale item is marked in the caption", async () => {
	await setup(newHub(), BUCKETS, { stale: true });
	const caption = document.querySelector("[data-caption]") as HTMLElement;
	expect(caption.textContent?.trim()).toBe(
		"Hour 08:00–09:00 UTC, 2026-12-16 (stale)",
	);
	expect(caption.className).toContain("text-warn");
});

test("a fresh item has no stale mark", async () => {
	await setup(newHub(), BUCKETS);
	const caption = document.querySelector("[data-caption]") as HTMLElement;
	expect(caption.textContent).not.toContain("stale");
});

test("a failed trend shows a fixed line and the table still shows", async () => {
	await setup(newHub({ status: 500 }), BUCKETS);
	await expect.poll(text).toContain(STORAGE_TEXT.trendFailed);
	expect(text()).not.toContain("secret-body");
	expect(rowsText()[1][1]).toBe("no size yet");
});

test("a 401 on the trend calls onsignedout", async () => {
	let n = 0;
	await setup(newHub({ status: 401 }), BUCKETS, { onsignedout: () => n++ });
	await expect.poll(() => n).toBe(1);
});

test("a bucket name with markup shows as literal text", async () => {
	await setup(newHub(), [bucket("<b>x</b>")]);
	await expect.poll(() => rowsText().map((r) => r[0])).toContain("<b>x</b>");
	expect(document.querySelector("tbody b")).toBeNull();
});

test("a truncated trend shows the fixed line", async () => {
	await setup(newHub({ trend: { ...TREND, truncated: true } }), BUCKETS);
	await expect.poll(text).toContain(STORAGE_TEXT.truncated);
});

test("a new snapshot hour reads the trend again", async () => {
	const h = newHub();
	const src = await setup(h, BUCKETS);
	await expect.poll(() => h.paths.length).toBe(1);
	src.emit("storage", {
		...snapItem(BUCKETS),
		body: { ...body(BUCKETS), start_ms: START + H, end_ms: START + 2 * H },
	});
	await expect.poll(() => h.paths.length).toBe(2);
});

test("the storage screen looks right", async () => {
	await setup(newHub(), BUCKETS, { stale: true });
	await expect.poll(() => document.querySelectorAll("svg").length).toBe(6);
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("storage");
});
