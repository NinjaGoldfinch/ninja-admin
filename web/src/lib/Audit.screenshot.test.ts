import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import App from "../App.svelte";
import Audit from "./Audit.svelte";
import { AUDIT_TEXT } from "./audit";
import { FakeSource } from "./fakeSource";

const T = Date.UTC(2026, 11, 14, 9, 30, 5);

const row = (id: number, over: Record<string, unknown> = {}) => ({
	id,
	at_ms: T - (20 - id) * 60_000,
	who: 3,
	route: "/auth/login/finish",
	action: "login.finish",
	outcome: "allowed",
	reason: null,
	status: 200,
	summary: { passkey: 3 },
	...over,
});

const FIRST = {
	items: [
		row(20, {
			outcome: "unfinished",
			status: null,
			route: "/api/sign-out-everywhere",
			action: "sign_out_everywhere",
			summary: { sessions: 2 },
		}),
		row(19, {
			who: null,
			outcome: "refused",
			reason: "no_session",
			status: 401,
			route: "/auth/register/start",
			action: "register.start",
			summary: { check: "setup code" },
		}),
		row(18, {
			who: null,
			route: "/auth/register/finish",
			action: "register.finish",
			summary: { authority: "first_run" },
		}),
		row(17, { route: "/api/sign-out", action: "sign_out", summary: {} }),
	],
	next_before: 17,
};
const OLDER = {
	items: [row(16), row(15, { route: "/api/sign-out", action: "sign_out" })],
	next_before: null,
};

type Hub = {
	paths: string[];
	status: number;
	first: unknown;
	older: unknown;
	gate?: Promise<void>;
};
const newHub = (over: Partial<Hub> = {}): Hub => ({
	paths: [],
	status: 200,
	first: FIRST,
	older: OLDER,
	...over,
});
const fetcherFor = (h: Hub) => async (path: string) => {
	h.paths.push(path);
	if (path.startsWith("/api/session"))
		return new Response("{}", { status: 200 });
	const isOlder = path.includes("before=");
	if (isOlder && h.gate) await h.gate;
	if (h.status !== 200)
		return new Response("secret-body", { status: h.status });
	const body = isOlder ? h.older : h.first;
	return new Response(typeof body === "string" ? body : JSON.stringify(body), {
		status: 200,
	});
};

let cleanup: (() => void) | undefined;
afterEach(() => {
	cleanup?.();
	cleanup = undefined;
	document.body.innerHTML = "";
	location.hash = "";
});

const cells = (r: Element) =>
	[...r.querySelectorAll("td")].map((c) =>
		c.textContent?.replace(/\s+/g, " ").trim(),
	);
const rowsText = () =>
	[...document.querySelectorAll("tr[data-audit]")].map(cells);
const button = (name: string) =>
	[...document.querySelectorAll("button")].find(
		(b) => b.textContent?.trim() === name,
	);
const text = () => document.body.textContent ?? "";

async function setup(h: Hub, onsignedout = () => {}) {
	await document.fonts.load('400 14px "IBM Plex Sans"');
	await document.fonts.load('500 14px "IBM Plex Sans"');
	await document.fonts.ready;
	const comp = mount(Audit, {
		target: document.body,
		props: { fetcher: fetcherFor(h), onsignedout },
	});
	cleanup = () => unmount(comp);
}

test("rows show newest first with their text", async () => {
	const h = newHub();
	await setup(h);
	await expect.poll(() => rowsText().length).toBe(4);
	expect(h.paths).toEqual(["/api/audit"]);
	const rows = rowsText();
	expect(rows[0].slice(1)).toEqual([
		"passkey 3",
		"sign_out_everywhere /api/sign-out-everywhere",
		"unfinished",
		"—",
		"—",
		"sessions: 2",
	]);
	expect(rows[1].slice(1)).toEqual([
		"no session",
		"register.start /auth/register/start",
		"refused",
		"no_session",
		"401",
		"check: setup code",
	]);
	expect(rows[3][6]).toBe("—");
	expect(rows[0][0]).toBe("2026-12-14 09:30:05");
	const outcome = (i: number) =>
		document.querySelectorAll("tr[data-audit]")[i].querySelectorAll("td")[3];
	expect(outcome(0).className).toContain("text-warn");
	expect(outcome(1).className).toContain("text-loss");
	expect(outcome(2).className).toContain("text-ok");
	expect(text()).toContain("Time (local)");
});

test("Load older appends the rows and disappears at the end", async () => {
	const h = newHub();
	await setup(h);
	await expect.poll(() => button("Load older")).toBeDefined();
	button("Load older")?.click();
	await expect.poll(() => rowsText().length).toBe(6);
	expect(h.paths).toEqual(["/api/audit", "/api/audit?before=17"]);
	expect(rowsText().map((r) => r[2]?.split(" ")[0])).toEqual([
		"sign_out_everywhere",
		"register.start",
		"register.finish",
		"sign_out",
		"login.finish",
		"sign_out",
	]);
	expect(button("Load older")).toBeUndefined();
});

test("Refresh asks for the first page again and replaces the rows", async () => {
	const h = newHub();
	await setup(h);
	await expect.poll(() => rowsText().length).toBe(4);
	h.first = { items: [row(21)], next_before: null };
	button("Refresh")?.click();
	await expect.poll(() => rowsText().length).toBe(1);
	expect(h.paths).toEqual(["/api/audit", "/api/audit"]);
	expect(button("Load older")).toBeUndefined();
});

test("a Refresh that lands during Load older wins; the late page is dropped", async () => {
	let release: () => void = () => {};
	const h = newHub({ gate: new Promise<void>((r) => (release = r)) });
	await setup(h);
	await expect.poll(() => button("Load older")).toBeDefined();
	const older = button("Load older") as HTMLButtonElement;
	older.click();
	await expect.poll(() => older.disabled).toBe(true);
	h.first = { items: [row(30)], next_before: null };
	button("Refresh")?.click();
	await expect.poll(() => rowsText().length).toBe(1);
	release();
	await new Promise((r) => setTimeout(r, 50));
	expect(rowsText().length).toBe(1);
	expect(button("Load older")).toBeUndefined();
});

test("a Refresh during Load older keeps Load older disabled until the old page settles", async () => {
	let release: () => void = () => {};
	const h = newHub({ gate: new Promise<void>((r) => (release = r)) });
	await setup(h);
	await expect.poll(() => button("Load older")).toBeDefined();
	button("Load older")?.click();
	await expect.poll(() => h.paths.length).toBe(2);
	h.first = { items: [row(30)], next_before: 30 };
	button("Refresh")?.click();
	await expect.poll(() => rowsText().length).toBe(1);
	const older = button("Load older") as HTMLButtonElement;
	expect(older).toBeDefined();
	expect(older.disabled).toBe(true);
	older.click();
	expect(h.paths).toEqual(["/api/audit", "/api/audit?before=17", "/api/audit"]);
	release();
	await expect
		.poll(() => (button("Load older") as HTMLButtonElement).disabled)
		.toBe(false);
	expect(rowsText().length).toBe(1);
	h.gate = undefined;
	button("Load older")?.click();
	await expect.poll(() => h.paths.at(-1)).toBe("/api/audit?before=30");
});

test("an empty page shows the empty text", async () => {
	await setup(newHub({ first: { items: [], next_before: null } }));
	await expect.poll(text).toContain(AUDIT_TEXT.empty);
	expect(document.querySelector("table")).toBeNull();
});

test("a bad answer shows the fixed text and nothing from the body", async () => {
	for (const over of [{ status: 500 }, { first: "<b>secret-body</b>" }]) {
		await setup(newHub(over));
		await expect.poll(text).toContain(AUDIT_TEXT.failed);
		expect(text()).not.toContain("secret-body");
		cleanup?.();
		document.body.innerHTML = "";
	}
	cleanup = undefined;
});

test("markup in a value shows as literal text", async () => {
	const first = { items: [row(5, { action: "<b>x</b>" })], next_before: null };
	await setup(newHub({ first }));
	await expect.poll(() => rowsText().length).toBe(1);
	expect(rowsText()[0][2]).toContain("<b>x</b>");
	expect(document.querySelector("tbody b")).toBeNull();
});

test("a 401 on the first page, on Load older and on Refresh calls onsignedout", async () => {
	let n = 0;
	await setup(newHub({ status: 401 }), () => n++);
	await expect.poll(() => n).toBe(1);
	cleanup?.();
	document.body.innerHTML = "";

	n = 0;
	const h = newHub();
	await setup(h, () => n++);
	await expect.poll(() => button("Load older")).toBeDefined();
	h.status = 401;
	button("Load older")?.click();
	await expect.poll(() => n).toBe(1);
	button("Refresh")?.click();
	await expect.poll(() => n).toBe(2);
});

test("app: a 401 from the audit screen closes the stream and shows sign-in", async () => {
	location.hash = "#/audit";
	const sources: FakeSource[] = [];
	const comp = mount(App, {
		target: document.body,
		props: {
			fetcher: async (path: string) =>
				path.startsWith("/auth/state")
					? new Response(
							JSON.stringify({ first_run: false, setup_code_set: true }),
						)
					: new Response("{}", {
							status: path.startsWith("/api/audit") ? 401 : 200,
						}),
			credentials: {} as never,
			open: () => {
				const s = new FakeSource();
				sources.push(s);
				return s;
			},
		},
	});
	cleanup = () => unmount(comp);
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	expect(sources).toHaveLength(1);
	expect(sources[0].closed).toBe(true);
});

const LONG = {
	items: [
		row(21, {
			route: "/api/deploys",
			action: "deploy",
			outcome: "refused",
			reason: "github_refused",
			status: 503,
			summary: {
				service: "riot-proxy",
				env: "prod",
				version: "v2.13.0",
				gate: "break_glass",
				reason: "x".repeat(200),
				step: "token",
			},
		}),
		...FIRST.items,
	],
	next_before: 17,
};

test("a long summary wraps inside its cell and the table does not scroll sideways", async () => {
	await setup(newHub({ first: LONG }));
	await expect.poll(() => rowsText().length).toBe(5);
	const box = document.querySelector(".overflow-x-auto") as HTMLElement;
	expect(box.scrollWidth).toBeLessThanOrEqual(box.clientWidth);
	expect(rowsText()[0][6]).toContain("x".repeat(200));
	expect(rowsText()[0][4]).toBe("github_refused");
});

test("a row with an unreadable summary shows (unreadable) and the other rows still show", async () => {
	await setup(
		newHub({
			first: {
				items: [
					row(21, { summary: { a: { b: 1 } } }),
					row(20, { summary: { __proto__x: 1 } }),
				],
				next_before: null,
			},
		}),
	);
	await expect.poll(() => rowsText().length).toBe(2);
	expect(rowsText()[0][6]).toBe("(unreadable)");
	expect(rowsText()[1][6]).toBe("__proto__x: 1");
});

test("the audit screen looks right", async () => {
	await setup(newHub({ first: LONG }));
	await expect.poll(() => rowsText().length).toBe(5);
	await expect
		.element(page.getByRole("button", { name: "Load older" }))
		.toBeVisible();
	await document.fonts.ready;
	await expect(document.body).toMatchScreenshot("audit");
});
