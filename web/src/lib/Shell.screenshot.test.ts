import { mount, unmount } from "svelte";
import { expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import { SIGN_OUT_FAILED } from "./auth";
import { SECTIONS } from "./nav";
import Shell from "./Shell.svelte";

test("the shell renders with the bundled font and seven section links", async () => {
	await document.fonts.load('400 14px "IBM Plex Sans"');
	await document.fonts.load('500 14px "IBM Plex Sans"');
	await document.fonts.ready;
	mount(Shell, {
		target: document.body,
		props: {
			current: "repositories",
			onsignout: async () => true,
		},
	});
	await document.fonts.ready;
	expect(document.fonts.check('400 14px "IBM Plex Sans"')).toBe(true);
	expect(document.fonts.check('500 14px "IBM Plex Sans"')).toBe(true);

	const links = [...document.querySelectorAll('nav[aria-label="Sections"] a')];
	expect(links.map((a) => a.textContent?.trim())).toEqual(
		SECTIONS.map((s) => s.label),
	);
	expect(links.map((a) => a.getAttribute("href"))).toEqual(
		SECTIONS.map((s) => `#/${s.id}`),
	);
	expect(links.map((a) => a.getAttribute("aria-current"))).toEqual([
		"page",
		null,
		null,
		null,
		null,
		null,
		null,
	]);
	// No label wraps or runs past the bar at 960 px.
	for (const a of links) {
		expect(a.getClientRects().length).toBe(1);
		expect(a.scrollWidth).toBeLessThanOrEqual(a.clientWidth + 1);
	}
	const bar = document.querySelector('nav[aria-label="Sections"]');
	expect(bar?.scrollWidth ?? 0).toBeLessThanOrEqual(
		(bar?.clientWidth ?? 0) + 1,
	);

	const header = document.querySelector("header");
	expect(
		[...(header?.querySelectorAll("button") ?? [])].map((b) =>
			b.textContent?.trim(),
		),
	).toEqual(["Sign out"]);

	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("shell");
});

test("a failed sign out shows the fixed text and enables the button again", async () => {
	document.body.innerHTML = "";
	const comp = mount(Shell, {
		target: document.body,
		props: { current: "repositories", onsignout: async () => false },
	});
	const button = document.querySelector("header button") as HTMLButtonElement;
	button.click();
	await expect
		.poll(() => document.querySelector('[role="alert"]')?.textContent)
		.toBe(SIGN_OUT_FAILED);
	expect(button.disabled).toBe(false);
	unmount(comp);
});

test("a rejecting sign out shows the fixed text and enables the button again", async () => {
	document.body.innerHTML = "";
	const comp = mount(Shell, {
		target: document.body,
		props: {
			current: "repositories",
			onsignout: () => Promise.reject(new Error("x")),
		},
	});
	const button = document.querySelector("header button") as HTMLButtonElement;
	button.click();
	await expect
		.poll(() => document.querySelector('[role="alert"]')?.textContent)
		.toBe(SIGN_OUT_FAILED);
	expect(button.disabled).toBe(false);
	unmount(comp);
	document.body.innerHTML = "";
});

test("the failure text is gone after the next click", async () => {
	document.body.innerHTML = "";
	let calls = 0;
	let resolve: (ok: boolean) => void = () => {};
	const comp = mount(Shell, {
		target: document.body,
		props: {
			current: "repositories",
			onsignout: () => {
				calls += 1;
				if (calls === 1) return Promise.reject(new Error("x"));
				return new Promise<boolean>((r) => {
					resolve = r;
				});
			},
		},
	});
	const button = document.querySelector("header button") as HTMLButtonElement;
	button.click();
	await expect
		.poll(() => document.querySelector('[role="alert"]')?.textContent)
		.toBe(SIGN_OUT_FAILED);
	button.click();
	await expect.poll(() => document.querySelector('[role="alert"]')).toBeNull();
	resolve(true);
	unmount(comp);
	document.body.innerHTML = "";
});
