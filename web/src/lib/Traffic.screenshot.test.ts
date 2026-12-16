import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import { FakeSource, item } from "./fakeSource";
import { connectStream } from "./stream";
import Traffic from "./Traffic.svelte";
import { TRAFFIC_TEXT } from "./traffic";

const H = 3_600_000;
const D = 24 * H;
const MIB = 1024 ** 2;
const START = Date.UTC(2026, 11, 16, 8);
const DAY0 = Date.UTC(2026, 11, 16);
const ZA = `ab12${"0".repeat(28)}`;
const ZB = `cd34${"1".repeat(28)}`;

const zone = (id: string, over: Record<string, unknown> = {}) => ({
	zone: id,
	requests: 12345,
	bytes: 40 * MIB,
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

const snapItem = (zones: unknown[], stale = false) =>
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
	bytes: requests * 1000,
	"1xx": 0,
	"2xx": requests,
	"3xx": 0,
	"4xx": 0,
	"5xx": 0,
	other: 0,
});

const days = (base: number) =>
	Array.from({ length: 30 }, (_, i) =>
		q(
			DAY0 - (29 - i) * D,
			(base + i * 40 + (i % 7) * 25) * 10,
			i === 29 ? 8 : 24,
		),
	);
const hours = (base: number) =>
	Array.from({ length: 48 }, (_, i) =>
		q(START - (47 - i) * H, base + ((i * 11) % 29) * 3 + i),
	);

const TREND = {
	days: 30,
	hours: 48,
	zones: [
		{ zone: ZA, day: days(100), hour: hours(300) },
		{ zone: ZB, day: [], hour: [] },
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

const ZONES = [
	zone(ZA),
	zone(ZB, {
		requests: 7,
		statuses: { "1xx": 0, "2xx": 4, "3xx": 0, "4xx": 1, "5xx": 0, other: 2 },
	}),
];

async function setup(
	h: Hub,
	zones: unknown[] = ZONES,
	opts: { stale?: boolean; onsignedout?: () => void } = {},
) {
	await document.fonts.load('400 14px "IBM Plex Sans"');
	await document.fonts.load('500 14px "IBM Plex Sans"');
	await document.fonts.ready;
	const src = new FakeSource();
	const stream = connectStream("/x", () => src);
	const comp = mount(Traffic, {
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
	src.emit("snapshot", { items: [snapItem(zones, opts.stale)] });
	await expect
		.poll(() => document.querySelectorAll("tr[data-zone]").length)
		.toBeGreaterThan(0);
	return src;
}

const cells = (r: Element) =>
	[...r.querySelectorAll("td")].map((c) =>
		c.textContent?.replace(/\s+/g, " ").trim(),
	);
const rowsText = () =>
	[...document.querySelectorAll("tr[data-zone]")].map(cells);
const text = () => document.body.textContent ?? "";

test("rows show requests, bytes and the status classes, zones by the start of their id", async () => {
	const h = newHub();
	await setup(h);
	await expect.poll(() => document.querySelectorAll("svg").length).toBe(2);
	expect(h.paths).toEqual(["/api/traffic/trend"]);
	expect(rowsText()).toEqual([
		[
			"ab120000…",
			"12,345",
			"",
			"",
			"40.0 MiB",
			"1xx 0, 2xx 12,000, 3xx 200, 4xx 100, 5xx 45",
		],
		[
			"cd341111…",
			"7",
			"no trend yet",
			"no trend yet",
			"40.0 MiB",
			"1xx 0, 2xx 4, 3xx 0, 4xx 1, 5xx 0, other 2",
		],
	]);
	const first = document.querySelector("tr[data-zone] td") as HTMLElement;
	expect(first.getAttribute("title")).toBe(ZA);
	expect(text()).toContain(TRAFFIC_TEXT.zoneNote);
	expect(document.querySelectorAll("[style]").length).toBe(0);
});

test("a stale item is marked in the caption", async () => {
	await setup(newHub(), ZONES, { stale: true });
	const caption = document.querySelector("[data-caption]") as HTMLElement;
	expect(caption.textContent?.trim()).toBe(
		"Hour 08:00–09:00 UTC, 2026-12-16 (stale)",
	);
	expect(caption.className).toContain("text-warn");
});

test("a failed trend shows a fixed line and the table still shows", async () => {
	await setup(newHub({ status: 500 }));
	await expect.poll(text).toContain(TRAFFIC_TEXT.trendFailed);
	expect(text()).not.toContain("secret-body");
	expect(rowsText()).toHaveLength(2);
});

test("a 401 on the trend calls onsignedout", async () => {
	let n = 0;
	await setup(newHub({ status: 401 }), ZONES, { onsignedout: () => n++ });
	await expect.poll(() => n).toBe(1);
});

test("a new snapshot hour reads the trend again", async () => {
	const h = newHub();
	const src = await setup(h);
	await expect.poll(() => h.paths.length).toBe(1);
	src.emit("traffic", {
		...snapItem(ZONES),
		body: { start_ms: START + H, end_ms: START + 2 * H, zones: ZONES },
	});
	await expect.poll(() => h.paths.length).toBe(2);
});

test("the traffic screen looks right", async () => {
	await setup(newHub(), ZONES, { stale: true });
	await expect.poll(() => document.querySelectorAll("svg").length).toBe(2);
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("traffic");
});
