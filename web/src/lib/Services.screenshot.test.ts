import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import { FakeSource, item } from "./fakeSource";
import Services from "./Services.svelte";
import { connectStream } from "./stream";

const T = Date.UTC(2026, 11, 14, 9, 30);

const body = (
	name: string,
	state: string,
	extra: Record<string, unknown> = {},
) => ({
	name,
	contract: true,
	state,
	version: null,
	status: null,
	...extra,
});

const sitem = (
	name: string,
	b: unknown,
	extra: { stale?: boolean; removed?: boolean } = {},
) =>
	item("contract", `service/${name}`, b, {
		topic: "services",
		fetched_at_ms: T,
		...extra,
	});

const status = { ok: true };

const snapshot = {
	items: [
		sitem(
			"kage-recorder",
			body("kage-recorder", "fresh", { version: "v1.4.0", status }),
		),
		sitem(
			"ninja-docs",
			body("ninja-docs", "fresh", { version: "v0.2.0", status }),
			{
				stale: true,
			},
		),
		sitem(
			"ninja-monitor",
			body("ninja-monitor", "down", { version: "v0.9.1", status }),
		),
		sitem("riot-proxy", body("riot-proxy", "unknown")),
		sitem("factory", body("factory", "no_contract", { contract: false })),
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
	const comp = mount(Services, { target: document.body, props: { stream } });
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
const names = () =>
	[...document.querySelectorAll("tbody tr")].map((r) => cells(r)[0]);

test("rows match the stream", async () => {
	await setup();
	const rows = [...document.querySelectorAll("tbody tr")].map(cells);
	expect(rows).toEqual([
		["factory", "no contract yet", "—", "never"],
		["kage-recorder", "fresh", "v1.4.0", "now"],
		["ninja-docs", "stale", "v0.2.0", "2026-12-14 09:30 UTC"],
		["ninja-monitor", "down", "v0.9.1", "2026-12-14 09:30 UTC"],
		["riot-proxy", "not seen yet", "—", "never"],
	]);
});

test("an event updates a row without a remount, and removed drops it", async () => {
	const src = await setup();
	const row = document.querySelectorAll("tbody tr")[1];
	src.emit(
		"services",
		sitem(
			"kage-recorder",
			body("kage-recorder", "down", { version: "v1.5.0", status }),
		),
	);
	await expect.poll(() => row.textContent).toContain("v1.5.0");
	expect(cells(row)[1]).toBe("down");
	expect(document.querySelectorAll("tbody tr")[1]).toBe(row);
	src.emit("services", sitem("kage-recorder", null, { removed: true }));
	await expect.poll(() => names()).not.toContain("kage-recorder");
});

test("a name with markup shows as literal text", async () => {
	const src = await setup();
	src.emit("services", sitem("<b>x</b>", body("<b>x</b>", "fresh")));
	await expect.poll(() => names()).toContain("<b>x</b>");
	expect(document.querySelector("tbody b")).toBeNull();
});

test("the services screen looks right", async () => {
	await setup();
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("services");
});
