import { flushSync, mount, unmount } from "svelte";
import { afterEach, expect, test, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import "../styles";
import App from "../App.svelte";
import { SIGN_OUT_FAILED } from "./auth";
import { FakeSource } from "./fakeSource";
import SignIn from "./SignIn.svelte";
import { type CredentialsLike, PROBLEM_TEXT, SCREEN_TEXT } from "./signin";

let cleanup: (() => void) | undefined;
afterEach(() => {
	cleanup?.();
	cleanup = undefined;
	document.body.innerHTML = "";
	vi.restoreAllMocks();
});

const buf = (...n: number[]) => new Uint8Array(n).buffer;

type Hub = {
	state: { status: number; body?: unknown };
	session: number;
	signout: number;
	finish: { status: number; body?: unknown };
	calls: string[];
	bodies: string[];
};

function newHub(over: Partial<Hub> = {}): Hub {
	return {
		state: { status: 200, body: { first_run: false, setup_code_set: false } },
		session: 401,
		signout: 200,
		finish: { status: 200, body: { ok: true } },
		calls: [],
		bodies: [],
		...over,
	};
}

function fetcherFor(h: Hub) {
	return async (path: string, init: RequestInit = {}) => {
		h.calls.push(path);
		h.bodies.push(String(init.body ?? ""));
		const json = (status: number, body: unknown = {}) =>
			new Response(JSON.stringify(body), { status });
		switch (path) {
			case "/auth/state":
				return json(h.state.status, h.state.body);
			case "/api/session":
				return json(h.session, { signed_in: true });
			case "/api/sign-out":
				return json(h.signout, { ok: true });
			case "/auth/register/start":
				return json(200, {
					rp: { id: "h.example", name: "ninja-admin" },
					user: { id: "AQID", name: "owner", displayName: "owner" },
					challenge: "AQI",
					pubKeyCredParams: [{ type: "public-key", alg: -7 }],
					excludeCredentials: [],
				});
			case "/auth/login/start":
				return json(200, {
					challenge: "AQI",
					rpId: "h.example",
					userVerification: "required",
					allowCredentials: [],
				});
			case "/auth/register/finish":
			case "/auth/login/finish":
				return json(h.finish.status, h.finish.body);
			default:
				return json(500);
		}
	};
}

const fakeCreds = (): CredentialsLike =>
	({
		create: async () => ({
			id: "a",
			rawId: buf(1),
			type: "public-key",
			response: { clientDataJSON: buf(1), attestationObject: buf(2) },
		}),
		get: async () => ({
			id: "a",
			rawId: buf(1),
			type: "public-key",
			response: {
				clientDataJSON: buf(1),
				authenticatorData: buf(2),
				signature: buf(3),
				userHandle: null,
			},
		}),
	}) as unknown as CredentialsLike;

async function fonts() {
	await document.fonts.load('400 14px "IBM Plex Sans"');
	await document.fonts.load('500 14px "IBM Plex Sans"');
	await document.fonts.ready;
}

async function mountSignIn(
	h: Hub,
	extra: { usable?: boolean; onsignedin?: () => void } = {},
) {
	await fonts();
	const comp = mount(SignIn, {
		target: document.body,
		props: {
			credentials: fakeCreds(),
			fetcher: fetcherFor(h),
			usable: extra.usable ?? true,
			onsignedin: extra.onsignedin ?? (() => {}),
		},
	});
	cleanup = () => unmount(comp);
}

const text = () => document.body.textContent?.replace(/\s+/g, " ") ?? "";
const button = (name: string) =>
	[...document.querySelectorAll("button")].find(
		(b) => b.textContent?.trim() === name,
	);

test("not configured", async () => {
	await mountSignIn(newHub({ state: { status: 404 } }));
	await expect.poll(text).toContain(SCREEN_TEXT.not_configured);
	expect(document.querySelector("button")).toBeNull();
});

test("this browser cannot use passkeys", async () => {
	await mountSignIn(newHub(), { usable: false });
	await expect.poll(text).toContain(SCREEN_TEXT.unsupported);
	expect(document.querySelector("button")).toBeNull();
});

test("first run with no setup code names the variable and has no button", async () => {
	await mountSignIn(
		newHub({
			state: { status: 200, body: { first_run: true, setup_code_set: false } },
		}),
	);
	await expect.poll(text).toContain("NINJA_ADMIN_HUB_SETUP_CODE_SHA256");
	expect(text()).toContain(SCREEN_TEXT.no_setup_code);
	expect(document.querySelector("button")).toBeNull();
	expect(document.querySelector("input")).toBeNull();
});

test("a state answer that cannot be reached offers a retry", async () => {
	await mountSignIn(newHub({ state: { status: 503 } }));
	await expect.poll(text).toContain(SCREEN_TEXT.unreachable);
	expect(button("Try again")).toBeDefined();
});

const firstRun = () =>
	newHub({
		state: { status: 200, body: { first_run: true, setup_code_set: true } },
	});

test("registering is followed by a sign-in, and the code stays out of sight", async () => {
	const h = firstRun();
	const signedIn = vi.fn();
	await mountSignIn(h, { onsignedin: signedIn });
	await expect.poll(() => document.querySelector("input")).not.toBeNull();
	const input = document.querySelector("input") as HTMLInputElement;
	expect(input.type).toBe("password");
	expect(input.autocomplete).toBe("off");
	expect(input.hasAttribute("name")).toBe(false);
	expect(document.querySelector("form")).toBeNull();
	const href = location.href;
	await page.getByLabelText("Setup code").fill("S3CRET-CODE");
	await userEvent.keyboard("{Enter}");
	await expect.poll(() => signedIn.mock.calls.length).toBe(1);
	expect(h.calls).toEqual([
		"/auth/state",
		"/auth/register/start",
		"/auth/register/finish",
		"/auth/login/start",
		"/auth/login/finish",
	]);
	expect(location.href).toBe(href);
	expect(location.href).not.toContain("S3CRET");
	expect(document.querySelector("input")).toBeNull();
	expect(text()).not.toContain("S3CRET");
	expect(localStorage.length).toBe(0);
	expect(sessionStorage.length).toBe(0);
	for (const [i, b] of h.bodies.entries()) {
		expect(b.includes("S3CRET-CODE")).toBe(
			h.calls[i].startsWith("/auth/register"),
		);
	}
});

test("a failed registration clears the code and keeps the setup screen", async () => {
	const h = firstRun();
	h.finish = { status: 403 };
	await mountSignIn(h);
	await expect.poll(() => document.querySelector("input")).not.toBeNull();
	await page.getByLabelText("Setup code").fill("S3CRET-CODE");
	await button("Register passkey")?.click();
	await expect.poll(text).toContain(PROBLEM_TEXT.refused);
	const input = document.querySelector("input") as HTMLInputElement;
	expect(input.value).toBe("");
	expect(button("Register passkey")).toBeDefined();
});

test("a 429 shows its fixed text", async () => {
	const h = newHub();
	h.finish = { status: 429 };
	await mountSignIn(h);
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	button("Sign in with passkey")?.click();
	await expect.poll(text).toContain(PROBLEM_TEXT.limited);
});

test("a hostile body is never shown", async () => {
	const h = newHub();
	h.finish = { status: 403, body: "<b>pwned</b>" };
	await mountSignIn(h);
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	button("Sign in with passkey")?.click();
	await expect.poll(text).toContain(PROBLEM_TEXT.refused);
	expect(document.querySelector("b")).toBeNull();
	expect(text()).not.toContain("pwned");
});

function mountApp(h: Hub) {
	const sources: FakeSource[] = [];
	const comp = mount(App, {
		target: document.body,
		props: {
			fetcher: fetcherFor(h),
			credentials: fakeCreds(),
			open: () => {
				const s = new FakeSource();
				sources.push(s);
				return s;
			},
		},
	});
	cleanup = () => unmount(comp);
	return sources;
}

test("app: signed out shows sign-in and opens no stream", async () => {
	const sources = mountApp(newHub({ session: 401 }));
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	expect(sources).toHaveLength(0);
});

test("app: a session that ends mid-stream goes to sign-in, and a sign-in opens a new stream", async () => {
	const h = newHub({ session: 200 });
	const sources = mountApp(h);
	await expect.poll(() => sources.length).toBe(1);
	h.session = 401;
	sources[0].emit("error", "");
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	expect(sources[0].closed).toBe(true);
	expect(sources).toHaveLength(1);
	h.session = 200;
	button("Sign in with passkey")?.click();
	await expect.poll(() => sources.length).toBe(2);
	expect(document.querySelector("nav")).not.toBeNull();
});

test("app: an unreachable hub shows a line and one retry opens at most one stream", async () => {
	const h = newHub({ session: 503 });
	const sources = mountApp(h);
	await expect.poll(text).toContain("Cannot reach the hub.");
	expect(sources).toHaveLength(0);
	h.session = 200;
	const retry = button("Try again") as HTMLButtonElement;
	retry.click();
	retry.click();
	await expect.poll(() => sources.length).toBeGreaterThan(0);
	await new Promise((r) => setTimeout(r, 50));
	expect(sources).toHaveLength(1);
});

test("app: sign out closes the stream and shows sign-in", async () => {
	const h = newHub({ session: 200 });
	const sources = mountApp(h);
	await expect.poll(() => button("Sign out")).toBeDefined();
	button("Sign out")?.click();
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	expect(sources[0].closed).toBe(true);
	expect(sources).toHaveLength(1);
	expect(h.calls).toContain("/api/sign-out");
});

test("app: two clicks on Sign out send one sign-out", async () => {
	const h = newHub({ session: 200 });
	mountApp(h);
	await expect.poll(() => button("Sign out")).toBeDefined();
	const b = button("Sign out") as HTMLButtonElement;
	b.click();
	b.click();
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	expect(h.calls.filter((c) => c === "/api/sign-out")).toHaveLength(1);
});

test("app: a failed reconnect keeps the screen", async () => {
	const h = newHub({ session: 200 });
	const sources = mountApp(h);
	await expect
		.poll(() => sources.length === 1 && document.querySelector("nav") !== null)
		.toBe(true);
	h.session = 502;
	sources[0].readyState = 2;
	sources[0].emit("error", "");
	flushSync();
	expect(text()).not.toContain("The stream has closed");
	await expect
		.poll(() => h.calls.filter((c) => c === "/api/session").length)
		.toBe(2);
	await new Promise((r) => setTimeout(r, 0));
	expect(document.querySelector("nav")).not.toBeNull();
	for (const gone of [
		"Sign in with passkey",
		"Cannot reach the hub.",
		"The stream has closed",
	]) {
		expect(text()).not.toContain(gone);
	}
	expect(sources).toHaveLength(1);
});

test("app: a failed sign out shows fixed text and checks the session again", async () => {
	const h = newHub({ session: 200, signout: 503 });
	const sources = mountApp(h);
	await expect.poll(() => button("Sign out")).toBeDefined();
	button("Sign out")?.click();
	await expect.poll(text).toContain(SIGN_OUT_FAILED);
	expect(document.querySelector("nav")).not.toBeNull();
	expect(sources[0].closed).toBe(false);
	const i = h.calls.indexOf("/api/sign-out");
	expect(i).toBeGreaterThan(-1);
	expect(h.calls[i + 1]).toBe("/api/session");
});

test("app: a failed sign out with a gone session shows sign-in", async () => {
	const h = newHub({ session: 200, signout: 503 });
	mountApp(h);
	await expect.poll(() => button("Sign out")).toBeDefined();
	h.session = 401;
	button("Sign out")?.click();
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
});

test("the sign-in screen looks right", async () => {
	await mountSignIn(newHub());
	await expect.poll(() => button("Sign in with passkey")).toBeDefined();
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("signin");
});
