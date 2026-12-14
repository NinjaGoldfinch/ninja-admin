import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import { FakeSource, item } from "./fakeSource";
import Hosts from "./Hosts.svelte";
import { connectStream } from "./stream";

const T = Date.UTC(2026, 11, 14, 9, 30);
const GIB = 1024 ** 3;

const sample = (cpu: number, services: unknown[] = []) => ({
	timestamp_ms: T,
	cpu_percent: cpu,
	cores: 4,
	mem_total: 8 * GIB,
	mem_used: 3 * GIB,
	mem_available: 5 * GIB,
	disks: [
		{ mount: "/", total_bytes: 80 * GIB, used_percent: 35 },
		{ mount: "/data", total_bytes: 500 * GIB, used_percent: 81.4 },
	],
	services,
});

const svc = (name: string, running: boolean) => ({
	name,
	unit: `${name}.service`,
	running,
	cpu_percent: running ? 2.5 : null,
	mem_current_bytes: running ? 100 * 1024 * 1024 : null,
	disk_bytes: running ? 2 * GIB : null,
});

const body = (name: string, extra: Record<string, unknown> = {}) => ({
	name,
	status: "reporting",
	last_seen_ms: T,
	silent_since_ms: null,
	agent: null,
	stats_state: "ok",
	fresh: true,
	sample: null,
	firing: [],
	services: [],
	...extra,
});

const hitem = (
	name: string,
	b: unknown,
	extra: { stale?: boolean; removed?: boolean } = {},
) =>
	item("ingest", `host/${name}`, b, {
		topic: "hosts",
		fetched_at_ms: T,
		...extra,
	});

const snapshot = {
	items: [
		hitem(
			"ngf-prod-syd1",
			body("ngf-prod-syd1", {
				sample: sample(12.5, [svc("riot-proxy", true), svc("cron", false)]),
				firing: [{ rule: "disk-high", scope: "/data", metric: "disk" }],
			}),
		),
		hitem(
			"ngf-staging-syd1",
			body("ngf-staging-syd1", {
				status: "silent",
				last_seen_ms: Date.UTC(2026, 11, 13, 22, 5),
				silent_since_ms: Date.UTC(2026, 11, 13, 22, 10),
				fresh: true,
				stats_state: "ok",
				sample: sample(3.1),
			}),
		),
		hitem(
			"ngf-spare-syd1",
			body("ngf-spare-syd1", {
				status: "unknown",
				last_seen_ms: null,
				stats_state: "no_samples",
			}),
		),
	],
};

let cleanup: (() => void) | undefined;
afterEach(() => {
	cleanup?.();
	cleanup = undefined;
	document.body.innerHTML = "";
});

async function setup() {
	await document.fonts.load('400 14px "IBM Plex Sans"');
	await document.fonts.load('500 14px "IBM Plex Sans"');
	await document.fonts.ready;
	const src = new FakeSource();
	const stream = connectStream("/x", () => src);
	const comp = mount(Hosts, { target: document.body, props: { stream } });
	cleanup = () => {
		unmount(comp);
		stream.close();
	};
	src.emit("open", "");
	src.emit("snapshot", snapshot);
	await expect
		.poll(() => document.querySelectorAll("tbody tr").length)
		.toBeGreaterThan(0);
	return src;
}

const cells = (r: Element) =>
	[...r.querySelectorAll("td")].map((c) =>
		c.textContent?.replace(/\s+/g, " ").trim(),
	);
const hostNames = () =>
	[...document.querySelectorAll("tr[data-host]")].map((r) => cells(r)[0]);

test("rows match the stream: CPU, RAM and disk per host and per service", async () => {
	await setup();
	const rows = [...document.querySelectorAll("tbody tr")].map(cells);
	expect(rows).toEqual([
		[
			"ngf-prod-syd1",
			"reporting",
			"now",
			"12.5%",
			"3.0 GiB / 8.0 GiB",
			"/ 35% of 80.0 GiB/data 81% of 500.0 GiB",
			"1 firing",
		],
		["riot-proxy", "running", "", "2.5%", "100.0 MiB", "2.0 GiB", ""],
		["cron", "down", "", "—", "—", "—", ""],
		["ngf-spare-syd1", "no samples yet", "never", "—", "—", "—", "none"],
		[
			"ngf-staging-syd1",
			"silent",
			"2026-12-13 22:05 UTC",
			"3.1%",
			"3.0 GiB / 8.0 GiB",
			"/ 35% of 80.0 GiB/data 81% of 500.0 GiB",
			"none",
		],
	]);
});

test("an event updates a row without a remount, and removed drops it", async () => {
	const src = await setup();
	const row = document.querySelectorAll("tr[data-host]")[0];
	src.emit(
		"hosts",
		hitem(
			"ngf-prod-syd1",
			body("ngf-prod-syd1", { sample: sample(44.4), fresh: false }),
		),
	);
	await expect.poll(() => row.textContent).toContain("44.4%");
	expect(cells(row)[1]).toBe("reporting (stale)");
	expect(document.querySelectorAll("tr[data-host]")[0]).toBe(row);
	src.emit("hosts", hitem("ngf-prod-syd1", null, { removed: true }));
	await expect.poll(() => hostNames()).not.toContain("ngf-prod-syd1");
});

test("a repeated mount and a repeated service name render without error", async () => {
	const src = await setup();
	const disk = { mount: "/", total_bytes: 80 * GIB, used_percent: 35 };
	src.emit(
		"hosts",
		hitem(
			"dup",
			body("dup", {
				sample: {
					...sample(1),
					disks: [disk, disk],
					services: [svc("twin", true), svc("twin", false)],
				},
			}),
		),
	);
	await expect.poll(() => hostNames()).toContain("dup");
	const rows = [...document.querySelectorAll("tbody tr")].map(cells);
	const at = rows.findIndex((r) => r[0] === "dup");
	expect(rows[at][5]).toBe("/ 35% of 80.0 GiB/ 35% of 80.0 GiB");
	expect(rows[at + 1][0]).toBe("twin");
	expect(rows[at + 2][0]).toBe("twin");
	expect(rows[at + 1][1]).toBe("running");
	expect(rows[at + 2][1]).toBe("down");
});

test("a name with markup shows as literal text", async () => {
	const src = await setup();
	src.emit("hosts", hitem("<b>x</b>", body("<b>x</b>")));
	await expect.poll(() => hostNames()).toContain("<b>x</b>");
	expect(document.querySelector("tbody b")).toBeNull();
});

test("the hosts screen looks right", async () => {
	await setup();
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("hosts");
});
