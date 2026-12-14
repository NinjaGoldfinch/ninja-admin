import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import Deploys from "./Deploys.svelte";
import { FakeSource, item } from "./fakeSource";
import { connectStream } from "./stream";

const T = Date.UTC(2026, 11, 14, 9, 30);

const SHA = "0123456789abcdef0123456789abcdef01234567";

const body = (service: string, extra: Record<string, unknown> = {}) => ({
	service,
	repo: `o/${service}`,
	latest_release: null,
	staging: null,
	production: null,
	in_progress: [],
	contract_version: null,
	behind: false,
	mismatch: false,
	...extra,
});

const live = (version: string, smoke: string | null = null) => ({
	staging: { version, sha: SHA, smoke },
	production: { version, sha: SHA },
});

const bitem = (
	service: string,
	b: unknown,
	extra: { stale?: boolean; removed?: boolean } = {},
) =>
	item("board", `deploys/${service}`, b, {
		topic: "deploys",
		fetched_at_ms: T,
		...extra,
	});

const snapshot = {
	items: [
		// Up to date.
		bitem(
			"kage-recorder",
			body("kage-recorder", {
				latest_release: { tag: "v1.4.0", staging_smoke: "success" },
				...live("v1.4.0", "success"),
				contract_version: "1.4.0",
			}),
		),
		// Behind: production runs an older release.
		bitem(
			"riot-proxy",
			body("riot-proxy", {
				latest_release: { tag: "v2.13.0", staging_smoke: "success" },
				staging: { version: "v2.13.0", sha: SHA, smoke: "success" },
				production: { version: "v2.12.0", sha: SHA },
				behind: true,
			}),
		),
		// Mismatch: the contract reports another version.
		bitem(
			"ninja-docs",
			body("ninja-docs", {
				latest_release: { tag: "v0.2.0", staging_smoke: "success" },
				...live("v0.2.0", "success"),
				contract_version: "v0.1.9",
				mismatch: true,
			}),
		),
		// No contract yet, and a run in progress.
		bitem(
			"ninja-monitor",
			body("ninja-monitor", {
				latest_release: { tag: "v0.9.1", staging_smoke: "pending" },
				staging: { version: "v0.9.1", sha: SHA, smoke: "pending" },
				production: { version: "v0.9.0", sha: SHA },
				in_progress: [
					{ environment: "prod", version: "v0.9.1", state: "in_progress" },
				],
			}),
		),
		// Unknown: nothing collected yet.
		bitem("factory", body("factory")),
		// Stale: its marks are muted.
		bitem(
			"ninja-deploy",
			body("ninja-deploy", {
				latest_release: { tag: "v0.3.0", staging_smoke: "failure" },
				staging: { version: "v0.3.0", sha: SHA, smoke: "failure" },
				production: { version: "v0.2.0", sha: SHA },
				behind: true,
			}),
			{ stale: true },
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
	const comp = mount(Deploys, { target: document.body, props: { stream } });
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
		["factory", "—", "—", "—", "—", "—", "—"],
		["kage-recorder", "v1.4.0", "v1.4.0", "passed", "v1.4.0", "—", "—"],
		[
			"ninja-deploy (stale)",
			"v0.3.0",
			"v0.3.0",
			"failed",
			"v0.2.0",
			"—",
			"behind",
		],
		[
			"ninja-docs",
			"v0.2.0",
			"v0.2.0",
			"passed",
			"v0.2.0",
			"—",
			"mismatch (reports v0.1.9)",
		],
		[
			"ninja-monitor",
			"v0.9.1",
			"v0.9.1",
			"pending",
			"v0.9.0",
			"prod v0.9.1 (in progress)",
			"—",
		],
		["riot-proxy", "v2.13.0", "v2.13.0", "passed", "v2.12.0", "—", "behind"],
	]);
});

test("an event updates a row without a remount, and removed drops it", async () => {
	const src = await setup();
	const row = document.querySelectorAll("tbody tr")[5];
	src.emit(
		"deploys",
		bitem(
			"riot-proxy",
			body("riot-proxy", {
				latest_release: { tag: "v2.13.0", staging_smoke: "success" },
				...live("v2.13.0", "success"),
			}),
		),
	);
	await expect.poll(() => cells(row)[4]).toBe("v2.13.0");
	expect(cells(row)[6]).toBe("—");
	expect(document.querySelectorAll("tbody tr")[5]).toBe(row);
	src.emit("deploys", bitem("riot-proxy", null, { removed: true }));
	await expect.poll(() => names()).not.toContain("riot-proxy");
});

test("a name with markup shows as literal text", async () => {
	const src = await setup();
	src.emit("deploys", bitem("<b>x</b>", body("<b>x</b>")));
	await expect.poll(() => names()).toContain("<b>x</b>");
	expect(document.querySelector("tbody b")).toBeNull();
});

test("two identical runs on one row both render", async () => {
	const src = await setup();
	const run = { environment: "prod", version: "v1.0.0", state: "in_progress" };
	src.emit("deploys", bitem("twin", body("twin", { in_progress: [run, run] })));
	await expect.poll(() => names()).toContain("twin");
	const row = [...document.querySelectorAll("tbody tr")].find(
		(r) => cells(r)[0] === "twin",
	);
	expect(row?.querySelectorAll("td")[5].querySelectorAll("div").length).toBe(2);
});

test("the screen has no button, input or form", async () => {
	await setup();
	expect(document.querySelector("button, input, form, select")).toBeNull();
});

test("the deploys screen looks right", async () => {
	await setup();
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("deploys");
});
