import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import { FakeSource, item } from "./fakeSource";
import Repositories from "./Repositories.svelte";
import { connectStream } from "./stream";

const repo = (name: string, extra: Record<string, unknown> = {}) => ({
	full_name: `owner/${name}`,
	name,
	visibility: "public",
	archived: false,
	default_branch: "main",
	pushed_at: "2026-05-02T09:30:00Z",
	...extra,
});

const snapshot = {
	items: [
		item("github", "repos", [
			repo("ninja-admin", { visibility: "private" }),
			repo("ninja-deploy"),
			repo("kage-recorder"),
			repo("riot-proxy", { visibility: "private", pushed_at: null }),
			repo("old-site", { archived: true, pushed_at: "2023-11-20T18:05:00Z" }),
			repo("scratch", {
				archived: true,
				visibility: "private",
				pushed_at: "2022-01-09T07:00:00Z",
			}),
		]),
		item("github", "ci/owner/ninja-admin", "passing"),
		item("github", "pulls/owner/ninja-admin", [{}, {}, {}]),
		item("github", "release/owner/ninja-admin", { tag: "v0.3.0" }),
		item("github", "ci/owner/ninja-deploy", "failing", { stale: true }),
		item("github", "pulls/owner/ninja-deploy", []),
		item("github", "release/owner/ninja-deploy", { tag: "v1.0.2" }),
		item("github", "ci/owner/kage-recorder", "pending"),
		item("github", "pulls/owner/kage-recorder", [{}]),
		item("github", "release/owner/kage-recorder", null),
		item("github", "ci/owner/riot-proxy", "none"),
		item("github", "pulls/owner/riot-proxy", []),
		item("github", "release/owner/riot-proxy", null),
		item("github", "ci/owner/old-site", "passing"),
		item("github", "pulls/owner/old-site", []),
		item("github", "release/owner/old-site", { tag: "v2.0" }),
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
	const comp = mount(Repositories, {
		target: document.body,
		props: { stream },
	});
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

const names = () =>
	[...document.querySelectorAll("tbody tr")].map((r) =>
		r.querySelector("td")?.textContent?.replace(/\s+/g, " ").trim(),
	);
const checkbox = () =>
	document.querySelector<HTMLInputElement>("#show-archived");

test("rows match the stream and archived ones wait for the filter", async () => {
	await setup();
	expect(names()).toEqual([
		"kage-recorder",
		"ninja-admin",
		"ninja-deploy stale",
		"riot-proxy",
	]);
	const admin = [...document.querySelectorAll("tbody tr")][1];
	expect(
		[...admin.querySelectorAll("td")].map((c) =>
			c.textContent?.replace(/\s+/g, " ").trim(),
		),
	).toEqual([
		"ninja-admin",
		"private",
		"no",
		"passing",
		"3",
		"v0.3.0",
		"2026-05-02 09:30 UTC",
	]);
	expect(document.body.textContent).toContain("2 archived repositories hidden");
	checkbox()?.click();
	await expect.poll(() => names().length).toBe(6);
});

test("changes update the DOM without a remount, and removed drops the row", async () => {
	const src = await setup();
	const row = document.querySelectorAll("tbody tr")[0];
	src.emit("repos", item("github", "ci/owner/kage-recorder", "passing"));
	src.emit(
		"repos",
		item("github", "pulls/owner/kage-recorder", [{}, {}, {}, {}, {}]),
	);
	await expect.poll(() => row.textContent).toContain("passing");
	expect(row.textContent).toContain("5");
	expect(document.querySelectorAll("tbody tr")[0]).toBe(row);
	src.emit("snapshot", { items: [...snapshot.items] });
	src.emit("repos", item("github", "repos", [repo("ninja-admin")]));
	await expect.poll(() => names()).toEqual(["ninja-admin"]);
});

test("a name with markup shows as literal text", async () => {
	const src = await setup();
	src.emit("repos", item("github", "repos", [repo("<b>x</b>")]));
	await expect.poll(() => names()).toEqual(["<b>x</b>"]);
	expect(document.querySelector("tbody b")).toBeNull();
});

test("the repositories screen looks right", async () => {
	await setup();
	checkbox()?.click();
	await expect.poll(() => names().length).toBe(6);
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("repositories");
});
