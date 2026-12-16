import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import Deploys from "./Deploys.svelte";
import { REFUSAL_TEXT } from "./deploys";
import { FakeSource, item } from "./fakeSource";
import type { CredentialsLike } from "./signin";
import { STEP_UP_TEXT } from "./stepup";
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

const offersOf = (
	version: string,
	staging: string | null,
	prod: string | null,
) => [
	{ environment: "staging", version, refusal: staging },
	{ environment: "prod", version, refusal: prod },
];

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
				offers: offersOf("v1.4.0", "already_live", "already_live"),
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
				offers: offersOf("v2.13.0", null, null),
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

const buf = (...n: number[]) => new Uint8Array(n).buffer;

type Reply = { status: number; body?: unknown } | "network";

const STEP: Reply = { status: 403, body: { error: "step_up_required" } };
const RUN_URL = "https://github.com/o/riot-proxy/actions/runs/7";
const STARTED: Reply = {
	status: 202,
	body: { request_id: "x", run_id: 7, run_url: RUN_URL },
};
const STEP_ROUTES: Record<string, Reply> = {
	"/auth/step-up/start": {
		status: 200,
		body: {
			challenge: "AQI",
			rpId: "h.example",
			userVerification: "required",
			allowCredentials: [],
		},
	},
	"/auth/step-up/finish": { status: 200, body: { ok: true } },
};

// A fake fetcher: the deploy answers come from the list, in order, and the last
// one repeats. Everything is recorded.
function hub(deploys: Reply[], extra: Record<string, Reply> = {}) {
	const calls: { path: string; body: string }[] = [];
	let n = 0;
	const f = async (path: string, init: RequestInit = {}) => {
		calls.push({ path, body: String(init.body ?? "") });
		const r: Reply =
			path === "/api/deploys"
				? (deploys[Math.min(n++, deploys.length - 1)] ?? { status: 500 })
				: (extra[path] ?? STEP_ROUTES[path] ?? { status: 500 });
		if (r === "network") throw new TypeError("down");
		return new Response(r.body === undefined ? null : JSON.stringify(r.body), {
			status: r.status,
		});
	};
	return {
		f,
		calls,
		posts: () =>
			calls
				.filter((c) => c.path === "/api/deploys")
				.map((c) => JSON.parse(c.body) as Record<string, unknown>),
		paths: () => calls.map((c) => c.path),
	};
}

function fakeCreds(cancel = false) {
	const k = { gets: 0 };
	const c = {
		create: async () => null,
		get: async () => {
			k.gets += 1;
			if (cancel) throw new DOMException("x", "NotAllowedError");
			return {
				id: "a",
				rawId: buf(1),
				type: "public-key",
				response: {
					clientDataJSON: buf(1),
					authenticatorData: buf(2),
					signature: buf(3),
					userHandle: null,
				},
			};
		},
	} as unknown as CredentialsLike;
	return { c, k };
}

function makeIds() {
	const used: string[] = [];
	return {
		used,
		newId: () => {
			const id = `request-id-${String(used.length + 1).padStart(10, "0")}`;
			used.push(id);
			return id;
		},
	};
}

type Opts = {
	fetcher?: (path: string, init?: RequestInit) => Promise<Response>;
	credentials?: CredentialsLike;
	newId?: () => string;
	onsignedout?: () => void;
	open?: boolean;
};

async function setup(items: unknown[] = snapshot.items, opts: Opts = {}) {
	await document.fonts.load('400 14px "IBM Plex Sans"');
	await document.fonts.load('500 14px "IBM Plex Sans"');
	await document.fonts.ready;
	const src = new FakeSource();
	const stream = connectStream("/x", () => src);
	const comp = mount(Deploys, {
		target: document.body,
		props: {
			stream,
			fetcher: opts.fetcher ?? hub([]).f,
			credentials: opts.credentials ?? fakeCreds().c,
			newId: opts.newId ?? makeIds().newId,
			onsignedout: opts.onsignedout ?? (() => {}),
		},
	});
	cleanup = () => {
		unmount(comp);
		stream.close();
	};
	if (opts.open !== false) src.emit("open", "");
	src.emit("snapshot", { items });
	await expect
		.poll(() => document.querySelectorAll("tbody tr").length)
		.toBeGreaterThan(0);
	return src;
}

const cells = (r: Element) =>
	[...r.querySelectorAll("td")].map((c) =>
		c.textContent?.replace(/\s+/g, " ").trim(),
	);
const mainRows = () => [...document.querySelectorAll("tr[data-deploy-row]")];
const names = () => mainRows().map((r) => cells(r)[0]);
const txt = (el: Element | null | undefined) =>
	el?.textContent?.replace(/\s+/g, " ").trim() ?? "";

const block = (service: string, env: string) => {
	const r = mainRows().find((x) => cells(x)[0]?.startsWith(service));
	const next = r?.nextElementSibling;
	return next?.matches("[data-deploy-offers]")
		? (next.querySelector(`[data-offer="${env}"]`) ?? null)
		: null;
};
const buttonIn = (el: Element | null | undefined, name: string) =>
	[...(el?.querySelectorAll("button") ?? [])].find(
		(b) => b.textContent?.trim() === name,
	);
const confirmIn = (el: Element | null) =>
	el?.querySelector("[data-confirm]") ?? null;

const RP = (extra: Record<string, unknown> = {}, stale = false) =>
	bitem(
		"riot-proxy",
		body("riot-proxy", {
			latest_release: { tag: "v2.13.0", staging_smoke: "success" },
			staging: { version: "v2.12.0", sha: SHA, smoke: "success" },
			production: { version: "v2.12.0", sha: SHA },
			offers: offersOf("v2.13.0", null, null),
			...extra,
		}),
		{ stale },
	);

const RUN_ID = "request-id-0000000099";
const runItem = (
	state: string,
	extra: Record<string, unknown> = {},
	env = "prod",
	stale = false,
) =>
	item(
		"runs",
		`run/riot-proxy/${env}`,
		{
			service: "riot-proxy",
			env,
			version: "v2.13.0",
			state,
			run_id: 7,
			run_url: RUN_URL,
			request_id: RUN_ID,
			...extra,
		},
		{ topic: "deploys", fetched_at_ms: T, stale },
	);

const setReason = (el: Element | null, v: string) => {
	const input = el?.querySelector("input") as HTMLInputElement;
	input.value = v;
	input.dispatchEvent(new Event("input", { bubbles: true }));
};

test("rows match the stream", async () => {
	await setup();
	const rows = mainRows().map(cells);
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
	const row = mainRows()[5];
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
	expect(mainRows()[5]).toBe(row);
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
	const row = mainRows().find((r) => cells(r)[0] === "twin");
	expect(row?.querySelectorAll("td")[5].querySelectorAll("div").length).toBe(2);
});

test("a button is off with the hub's reason as text; an unknown name shows as itself", async () => {
	await setup([
		RP({ offers: offersOf("v2.13.0", "already_live", "github_refused") }),
	]);
	const s = block("riot-proxy", "staging");
	const p = block("riot-proxy", "prod");
	expect(buttonIn(s, "Deploy to staging")?.disabled).toBe(true);
	expect(txt(s)).toContain(REFUSAL_TEXT.get("already_live"));
	expect(buttonIn(p, "Deploy to production")?.disabled).toBe(true);
	expect(txt(p)).toContain("github_refused");
	expect(buttonIn(p, "Break-glass…")).toBeUndefined();
});

test("the version a button would deploy is shown, and a service with no offers has no buttons", async () => {
	await setup([RP(), bitem("plain", body("plain"))]);
	expect(txt(block("riot-proxy", "staging"))).toContain("v2.13.0");
	expect(block("plain", "staging")).toBeNull();
});

test("a stale row and a stream that is not live turn the buttons off with a reason", async () => {
	await setup([RP({}, true)]);
	expect(
		buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.disabled,
	).toBe(true);
	expect(txt(block("riot-proxy", "staging"))).toContain(
		REFUSAL_TEXT.get("board_stale"),
	);
	cleanup?.();
	document.body.innerHTML = "";
	await setup([RP()], { open: false });
	expect(
		buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.disabled,
	).toBe(true);
	expect(txt(block("riot-proxy", "staging"))).toContain(
		"connection to the hub",
	);
});

test("Deploy to staging sends one request with four keys; a double click sends one", async () => {
	const h = hub([STARTED]);
	const ids = makeIds();
	const src = await setup([RP()], { fetcher: h.f, newId: ids.newId });
	const b = buttonIn(block("riot-proxy", "staging"), "Deploy to staging");
	expect(b?.disabled).toBe(false);
	b?.click();
	b?.click();
	await expect
		.poll(() => txt(block("riot-proxy", "staging")))
		.toContain("Queued");
	expect(h.posts()).toEqual([
		{
			service: "riot-proxy",
			env: "staging",
			version: "v2.13.0",
			request_id: "request-id-0000000001",
		},
	]);
	expect(ids.used.length).toBe(1);
	// The link is the checked run URL.
	const a = block("riot-proxy", "staging")?.querySelector("a");
	expect(a?.getAttribute("href")).toBe(RUN_URL);
	expect(a?.getAttribute("target")).toBe("_blank");
	expect(a?.getAttribute("rel")).toBe("noopener noreferrer");
	expect(
		buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.disabled,
	).toBe(true);
	// The run of this request arrives: the stream item wins from then on.
	src.emit(
		"deploys",
		runItem("deploying", { request_id: "request-id-0000000001" }, "staging"),
	);
	await expect
		.poll(() => txt(block("riot-proxy", "staging")))
		.toContain("v2.13.0: Deploying");
	expect(txt(block("riot-proxy", "staging"))).not.toContain("Queued");
	expect(txt(block("riot-proxy", "staging"))).toContain("A run is under way");
	// A final state never turns the button off.
	src.emit(
		"deploys",
		runItem("live", { request_id: "request-id-0000000001" }, "staging"),
	);
	await expect
		.poll(
			() =>
				buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.disabled,
		)
		.toBe(false);
	expect(txt(block("riot-proxy", "staging"))).toContain("v2.13.0: Live");
	expect(document.querySelector("[style]")).toBeNull();
});

test("production asks first, naming the service and version; Cancel sends nothing and makes no id", async () => {
	const h = hub([STARTED]);
	const ids = makeIds();
	await setup([RP()], { fetcher: h.f, newId: ids.newId });
	buttonIn(block("riot-proxy", "prod"), "Deploy to production")?.click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	expect(txt(confirmIn(block("riot-proxy", "prod")))).toContain(
		"Deploy v2.13.0 of riot-proxy to production?",
	);
	expect(h.calls.length).toBe(0);
	expect(ids.used.length).toBe(0);
	expect(document.querySelector("[style]")).toBeNull();
	buttonIn(confirmIn(block("riot-proxy", "prod")), "Cancel")?.click();
	await expect.poll(() => confirmIn(block("riot-proxy", "prod"))).toBeNull();
	expect(h.calls.length).toBe(0);
	expect(ids.used.length).toBe(0);
});

test("the version sent is the version the panel named, even if the latest release changes", async () => {
	const h = hub([STARTED]);
	const src = await setup([RP()], { fetcher: h.f });
	buttonIn(block("riot-proxy", "prod"), "Deploy to production")?.click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	src.emit(
		"deploys",
		RP({
			latest_release: { tag: "v2.14.0", staging_smoke: "success" },
			offers: offersOf("v2.14.0", null, null),
		}),
	);
	await expect
		.poll(() => txt(block("riot-proxy", "staging")))
		.toContain("v2.14.0");
	expect(txt(confirmIn(block("riot-proxy", "prod")))).toContain("v2.13.0");
	buttonIn(
		confirmIn(block("riot-proxy", "prod")),
		"Deploy to production",
	)?.click();
	await expect.poll(() => h.posts().length).toBe(1);
	expect(h.posts()[0].version).toBe("v2.13.0");
	expect(h.posts()[0].env).toBe("prod");
});

test("a step-up answer runs the passkey check and sends the same request once more", async () => {
	const h = hub([STEP, STARTED]);
	const k = fakeCreds();
	const ids = makeIds();
	await setup([RP()], { fetcher: h.f, credentials: k.c, newId: ids.newId });
	buttonIn(block("riot-proxy", "prod"), "Deploy to production")?.click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	buttonIn(
		confirmIn(block("riot-proxy", "prod")),
		"Deploy to production",
	)?.click();
	await expect.poll(() => txt(block("riot-proxy", "prod"))).toContain("Queued");
	expect(h.paths()).toEqual([
		"/api/deploys",
		"/auth/step-up/start",
		"/auth/step-up/finish",
		"/api/deploys",
	]);
	const posts = h.posts();
	expect(posts[0]).toEqual(posts[1]);
	expect(Object.keys(posts[0]).sort()).toEqual([
		"env",
		"request_id",
		"service",
		"version",
	]);
	expect(ids.used.length).toBe(1);
	expect(k.k.gets).toBe(1);
});

test("a cancelled passkey sends nothing more, and the next click makes a new id", async () => {
	const h = hub([STEP]);
	const k = fakeCreds(true);
	const ids = makeIds();
	await setup([RP()], { fetcher: h.f, credentials: k.c, newId: ids.newId });
	const start = async () => {
		buttonIn(block("riot-proxy", "prod"), "Deploy to production")?.click();
		await expect
			.poll(() => confirmIn(block("riot-proxy", "prod")))
			.not.toBeNull();
		buttonIn(
			confirmIn(block("riot-proxy", "prod")),
			"Deploy to production",
		)?.click();
	};
	await start();
	await expect
		.poll(() => txt(block("riot-proxy", "prod")))
		.toContain("The deploy was not started.");
	expect(h.posts().length).toBe(1);
	expect(h.paths().filter((p) => p.endsWith("/finish")).length).toBe(0);
	expect(txt(block("riot-proxy", "prod"))).not.toContain("Nothing was sent");
	await start();
	await expect.poll(() => h.posts().length).toBe(2);
	expect(h.posts()[1].request_id).not.toBe(h.posts()[0].request_id);
});

test("a second step-up answer stops: two posts, one passkey check", async () => {
	const h = hub([STEP, STEP]);
	const k = fakeCreds();
	await setup([RP()], { fetcher: h.f, credentials: k.c });
	buttonIn(block("riot-proxy", "prod"), "Deploy to production")?.click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	buttonIn(
		confirmIn(block("riot-proxy", "prod")),
		"Deploy to production",
	)?.click();
	await expect
		.poll(() => txt(block("riot-proxy", "prod")))
		.toContain(STEP_UP_TEXT.still_needed);
	expect(h.posts().length).toBe(2);
	expect(k.k.gets).toBe(1);
});

test("no answer offers Try again with the same id and body", async () => {
	const h = hub(["network", STARTED]);
	const ids = makeIds();
	await setup([RP()], { fetcher: h.f, newId: ids.newId });
	buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.click();
	await expect
		.poll(() => buttonIn(block("riot-proxy", "staging"), "Try again"))
		.toBeDefined();
	buttonIn(block("riot-proxy", "staging"), "Try again")?.click();
	await expect
		.poll(() => txt(block("riot-proxy", "staging")))
		.toContain("Queued");
	expect(h.posts().length).toBe(2);
	expect(h.posts()[0]).toEqual(h.posts()[1]);
	expect(ids.used.length).toBe(1);
});

test("dispatch_unknown says to check Actions and offers no retry; the message is not shown", async () => {
	const h = hub([
		{ status: 502, body: { error: "dispatch_unknown", message: "zz-marker" } },
	]);
	await setup([RP()], { fetcher: h.f });
	buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.click();
	await expect
		.poll(() => txt(block("riot-proxy", "staging")))
		.toContain("Check Actions on GitHub before trying again");
	expect(buttonIn(block("riot-proxy", "staging"), "Try again")).toBeUndefined();
	expect(document.body.textContent).not.toContain("zz-marker");
	expect(h.posts().length).toBe(1);
});

test("a 401 calls onsignedout", async () => {
	let n = 0;
	await setup([RP()], {
		fetcher: hub([{ status: 401 }]).f,
		onsignedout: () => {
			n += 1;
		},
	});
	buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.click();
	await expect.poll(() => n).toBe(1);
});

test("a run waiting for approval shows its text and the run's link; another URL gives no link", async () => {
	const src = await setup([RP(), runItem("waiting")]);
	const p = block("riot-proxy", "prod");
	expect(txt(p)).toContain("v2.13.0: Waiting for approval on GitHub");
	const a = p?.querySelector("a");
	expect(a?.getAttribute("href")).toBe(RUN_URL);
	expect(a?.getAttribute("target")).toBe("_blank");
	expect(a?.getAttribute("rel")).toBe("noopener noreferrer");
	expect(buttonIn(p, "Deploy to production")?.disabled).toBe(true);
	for (const run_url of [
		"https://evil.example/o/riot-proxy/actions/runs/7",
		"https://github.com/o/other/actions/runs/7",
		"javascript:alert(1)",
	]) {
		src.emit("deploys", runItem("waiting", { run_url }));
		await expect
			.poll(() => block("riot-proxy", "prod")?.querySelector("a"))
			.toBeNull();
		expect(txt(block("riot-proxy", "prod"))).toContain("Waiting for approval");
	}
});

test("a lost run says to check Actions, has no retry, and an old final run is marked with its version", async () => {
	const src = await setup([RP(), runItem("lost", {}, "prod", true)]);
	const p = block("riot-proxy", "prod");
	expect(txt(p)).toContain(
		"v2.13.0: Lost: the run may have started. Check Actions before trying again. (stale)",
	);
	expect(buttonIn(p, "Try again")).toBeUndefined();
	src.emit("deploys", runItem("odd_state"));
	await expect
		.poll(() => txt(block("riot-proxy", "prod")))
		.toContain("v2.13.0: odd_state");
});

test("break-glass is offered for prod when it has not passed staging, asks for a valid reason and sends it trimmed", async () => {
	const h = hub([STARTED]);
	await setup(
		[RP({ offers: offersOf("v2.13.0", null, "not_passed_staging") })],
		{
			fetcher: h.f,
		},
	);
	expect(
		buttonIn(block("riot-proxy", "staging"), "Break-glass…"),
	).toBeUndefined();
	const p = block("riot-proxy", "prod");
	expect(buttonIn(p, "Deploy to production")?.disabled).toBe(true);
	expect(txt(p)).toContain(REFUSAL_TEXT.get("not_passed_staging"));
	buttonIn(p, "Break-glass…")?.click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	const c = confirmIn(block("riot-proxy", "prod"));
	expect(txt(c)).toContain("skips the rule that the version passed staging");
	expect(txt(c)).toContain("fresh passkey check is still needed");
	expect(txt(c)).toContain("audit log");
	expect(txt(c)).toContain("anyone who can read the repository");
	const go = () =>
		buttonIn(confirmIn(block("riot-proxy", "prod")), "Deploy with break-glass");
	expect(go()?.disabled).toBe(true);
	setReason(c, "too short");
	await expect.poll(() => go()?.disabled).toBe(true);
	setReason(c, "   Incident 1234: fix needed now   ");
	await expect.poll(() => go()?.disabled).toBe(false);
	go()?.click();
	await expect.poll(() => h.posts().length).toBe(1);
	expect(h.posts()[0]).toEqual({
		service: "riot-proxy",
		env: "prod",
		version: "v2.13.0",
		request_id: expect.any(String),
		break_glass_reason: "Incident 1234: fix needed now",
	});
	await expect.poll(() => txt(block("riot-proxy", "prod"))).toContain("Queued");
	expect(document.body.textContent).not.toContain("Incident 1234");
	expect(document.querySelector("input")).toBeNull();
});

test("break-glass is not offered for any other refusal", async () => {
	for (const refusal of [
		"statuses_unknown",
		"under_way",
		"already_live",
		null,
	]) {
		await setup([RP({ offers: offersOf("v2.13.0", null, refusal) })]);
		expect(
			buttonIn(block("riot-proxy", "prod"), "Break-glass…"),
		).toBeUndefined();
		cleanup?.();
		document.body.innerHTML = "";
	}
});

test("a screen that is unmounted prompts and sends nothing more", async () => {
	let release: (r: Response) => void = () => {};
	const calls: string[] = [];
	const f = (path: string) => {
		calls.push(path);
		return new Promise<Response>((res) => {
			release = res;
		});
	};
	const k = fakeCreds();
	await setup([RP()], { fetcher: f, credentials: k.c });
	buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.click();
	await expect.poll(() => calls.length).toBe(1);
	cleanup?.();
	cleanup = undefined;
	release(
		new Response(JSON.stringify({ error: "step_up_required" }), {
			status: 403,
		}),
	);
	await new Promise((r) => setTimeout(r, 50));
	expect(k.k.gets).toBe(0);
	expect(calls).toEqual(["/api/deploys"]);
});

async function shot(name: string) {
	await document.fonts.ready;
	(document.activeElement as HTMLElement | null)?.blur();
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot(name);
}

test("a row that allows a deploy looks right", async () => {
	await setup([RP()]);
	await shot("deploys-allowed");
});

test("a row that refuses with a reason looks right", async () => {
	await setup([
		RP({ offers: offersOf("v2.13.0", "already_live", "statuses_unknown") }),
	]);
	await shot("deploys-refused");
});

test("a run under way looks right", async () => {
	await setup([RP(), runItem("deploying")]);
	await shot("deploys-under-way");
});

test("a run waiting for approval looks right", async () => {
	await setup([RP(), runItem("waiting")]);
	await shot("deploys-waiting");
});

test("a live run looks right", async () => {
	await setup([RP(), runItem("live")]);
	await shot("deploys-live");
});

test("a failed run looks right", async () => {
	await setup([RP(), runItem("failed")]);
	await shot("deploys-failed");
});

test("a rolled back run looks right", async () => {
	await setup([RP(), runItem("rolled_back")]);
	await shot("deploys-rolled-back");
});

test("a lost run looks right", async () => {
	await setup([RP(), runItem("lost")]);
	await shot("deploys-lost");
});

test("break-glass offered, with its panel open, looks right", async () => {
	await setup([
		RP({ offers: offersOf("v2.13.0", null, "not_passed_staging") }),
	]);
	buttonIn(block("riot-proxy", "prod"), "Break-glass…")?.click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	setReason(
		confirmIn(block("riot-proxy", "prod")),
		"Incident 1234: fix needed now",
	);
	await expect
		.poll(
			() =>
				buttonIn(
					confirmIn(block("riot-proxy", "prod")),
					"Deploy with break-glass",
				)?.disabled,
		)
		.toBe(false);
	await shot("deploys-break-glass");
});

test("the deploys screen looks right", async () => {
	await setup();
	await document.fonts.ready;
	await expect
		.element(page.elementLocator(document.body))
		.toMatchScreenshot("deploys");
});

// ---- P2-04: the rollback list ----

const listOf = (env: string, versions: [string, string | null][]) => ({
	environment: env,
	versions: versions.map(([version, refusal]) => ({ version, refusal })),
});

const PROD_LIST: [string, string | null][] = [
	["v2.11.0", null],
	["v2.10.0", "under_way"],
	["v2.9.0", null],
];
const STAGING_LIST: [string, string | null][] = [
	["v2.11.0", null],
	["v2.10.0", null],
];

const RB = (extra: Record<string, unknown> = {}, stale = false) =>
	RP(
		{
			rollback: [listOf("staging", STAGING_LIST), listOf("prod", PROD_LIST)],
			...extra,
		},
		stale,
	);

const rbBlock = (env: string) =>
	block("riot-proxy", env)?.querySelector(`[data-rollback="${env}"]`) ?? null;
const selectOf = (env: string) =>
	rbBlock(env)?.querySelector("select") as HTMLSelectElement;
const rbButton = (env: string) =>
	buttonIn(rbBlock(env), "Deploy selected version") as HTMLButtonElement;
const choose = (env: string, v: string) => {
	const s = selectOf(env);
	s.value = v;
	s.dispatchEvent(new Event("change", { bubbles: true }));
};
const NOTE =
	"This list is the hub's best knowledge of what is still on the host. An older version is uploaded again if it is gone.";

test("the select lists the versions, a refused one with its fixed text, and the note is shown", async () => {
	await setup([RB()]);
	const s = selectOf("prod");
	expect([...s.options].map((o) => o.value)).toEqual([
		"v2.11.0",
		"v2.10.0",
		"v2.9.0",
	]);
	const refused = s.options[1];
	expect(refused.disabled).toBe(true);
	expect(refused.textContent).toContain(REFUSAL_TEXT.get("under_way"));
	expect(s.options[0].disabled).toBe(false);
	// The default is the first version with no refusal.
	expect(s.value).toBe("v2.11.0");
	expect(txt(rbBlock("prod"))).toContain(NOTE);
	expect(txt(rbBlock("staging"))).toContain(NOTE);
	expect(rbButton("prod").disabled).toBe(false);
	expect(document.querySelector("[style]")).toBeNull();
});

test("a row with no list, or an empty one, has no select; a list for an environment with no offer shows nothing", async () => {
	await setup([
		RP(),
		bitem(
			"zed",
			body("zed", {
				offers: [{ environment: "prod", version: null, refusal: "version" }],
				rollback: [listOf("staging", STAGING_LIST), listOf("prod", [])],
			}),
		),
	]);
	expect(document.querySelectorAll("select").length).toBe(0);
	expect(document.querySelector("[data-rollback]")).toBeNull();
});

test("when every version is refused the first is shown and the button is off with its text", async () => {
	await setup([RB({ rollback: [listOf("prod", [["v2.10.0", "under_way"]])] })]);
	expect(selectOf("prod").value).toBe("v2.10.0");
	expect(rbButton("prod").disabled).toBe(true);
	expect(txt(rbBlock("prod"))).toContain(REFUSAL_TEXT.get("under_way"));
});

test("the panel names the service, the version and the environment, and says it replaces the live version", async () => {
	const h = hub([STARTED]);
	const ids = makeIds();
	await setup([RB()], { fetcher: h.f, newId: ids.newId });
	choose("prod", "v2.9.0");
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	const panel = txt(confirmIn(block("riot-proxy", "prod")));
	expect(panel).toContain("Deploy v2.9.0 of riot-proxy to production?");
	expect(panel).toContain("replaces the live version (v2.12.0)");
	expect(h.calls.length).toBe(0);
	expect(ids.used.length).toBe(0);
	// Staging gets a panel too: it does not send at the click.
	choose("staging", "v2.10.0");
	rbButton("staging").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "staging")))
		.not.toBeNull();
	const staging = txt(confirmIn(block("riot-proxy", "staging")));
	expect(staging).toContain("Deploy v2.10.0 of riot-proxy to staging?");
	expect(staging).toContain("replaces the live version (v2.12.0) in staging");
	expect(
		buttonIn(confirmIn(block("riot-proxy", "staging")), "Deploy to staging"),
	).toBeTruthy();
	expect(h.calls.length).toBe(0);
	expect(document.querySelector("[style]")).toBeNull();
	// Cancel sends nothing.
	buttonIn(confirmIn(block("riot-proxy", "staging")), "Cancel")?.click();
	await expect.poll(() => confirmIn(block("riot-proxy", "staging"))).toBeNull();
	expect(h.calls.length).toBe(0);
});

test("confirming sends one request with the chosen version, four keys and one request id", async () => {
	const h = hub([STARTED]);
	const ids = makeIds();
	await setup([RB()], { fetcher: h.f, newId: ids.newId });
	choose("prod", "v2.9.0");
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	const go = buttonIn(
		confirmIn(block("riot-proxy", "prod")),
		"Deploy to production",
	);
	go?.click();
	go?.click();
	await expect.poll(() => txt(block("riot-proxy", "prod"))).toContain("Queued");
	expect(h.posts()).toEqual([
		{
			service: "riot-proxy",
			env: "prod",
			version: "v2.9.0",
			request_id: "request-id-0000000001",
		},
	]);
	expect(ids.used.length).toBe(1);
	expect(document.querySelector("[style]")).toBeNull();
});

test("a step-up answer uses the existing path: the same body is sent once more", async () => {
	const h = hub([STEP, STARTED]);
	const k = fakeCreds();
	await setup([RB()], { fetcher: h.f, credentials: k.c });
	choose("prod", "v2.9.0");
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	buttonIn(
		confirmIn(block("riot-proxy", "prod")),
		"Deploy to production",
	)?.click();
	await expect.poll(() => h.posts().length).toBe(2);
	expect(h.posts()[1]).toEqual(h.posts()[0]);
	expect(h.posts()[0].version).toBe("v2.9.0");
	expect(k.k.gets).toBe(1);
});

test("a version with a refusal never opens a panel and is never sent", async () => {
	const h = hub([STARTED]);
	await setup([RB()], { fetcher: h.f });
	choose("prod", "v2.10.0");
	expect(selectOf("prod").value).toBe("v2.10.0");
	await expect.poll(() => rbButton("prod").disabled).toBe(true);
	expect(txt(rbBlock("prod"))).toContain(REFUSAL_TEXT.get("under_way"));
	rbButton("prod").click();
	await new Promise((r) => setTimeout(r, 30));
	expect(confirmIn(block("riot-proxy", "prod"))).toBeNull();
	expect(h.calls.length).toBe(0);
});

test("the attempt keeps the version named by the panel when the list changes before the confirm", async () => {
	const h = hub([STARTED]);
	const src = await setup([RB()], { fetcher: h.f });
	choose("prod", "v2.9.0");
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	src.emit("deploys", RB({ rollback: [listOf("prod", [["v2.8.0", null]])] }));
	await expect.poll(() => selectOf("prod").value).toBe("v2.8.0");
	expect(txt(confirmIn(block("riot-proxy", "prod")))).toContain("v2.9.0");
	buttonIn(
		confirmIn(block("riot-proxy", "prod")),
		"Deploy to production",
	)?.click();
	await expect.poll(() => h.posts().length).toBe(1);
	expect(h.posts()[0].version).toBe("v2.9.0");
});

test("a chosen version that leaves the list: the select and the panel agree on the default", async () => {
	const h = hub([STARTED]);
	const src = await setup([RB()], { fetcher: h.f });
	choose("prod", "v2.9.0");
	src.emit(
		"deploys",
		RB({
			rollback: [
				listOf("prod", [
					["v2.8.0", "under_way"],
					["v2.7.0", null],
				]),
			],
		}),
	);
	await expect.poll(() => selectOf("prod").value).toBe("v2.7.0");
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	expect(txt(confirmIn(block("riot-proxy", "prod")))).toContain(
		"Deploy v2.7.0 of riot-proxy to production?",
	);
	buttonIn(
		confirmIn(block("riot-proxy", "prod")),
		"Deploy to production",
	)?.click();
	await expect.poll(() => h.posts().length).toBe(1);
	expect(h.posts()[0].version).toBe("v2.7.0");
});

test("the button is off while the row is stale, the stream is not live, or a run is under way", async () => {
	await setup([RB({}, true)]);
	expect(rbButton("prod").disabled).toBe(true);
	expect(txt(rbBlock("prod"))).toContain(REFUSAL_TEXT.get("board_stale"));
	cleanup?.();
	document.body.innerHTML = "";
	await setup([RB()], { open: false });
	expect(rbButton("prod").disabled).toBe(true);
	expect(txt(rbBlock("prod"))).toContain("Waiting for the connection");
	cleanup?.();
	document.body.innerHTML = "";
	await setup([RB(), runItem("deploying")]);
	expect(rbButton("prod").disabled).toBe(true);
	expect(txt(rbBlock("prod"))).toContain("A run is under way");
	expect(rbButton("staging").disabled).toBe(false);
});

test("a rollback panel shuts the deploy button, and an open deploy panel shuts the rollback button", async () => {
	const h = hub([STARTED]);
	await setup([RB()], { fetcher: h.f });
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	const deploy = buttonIn(block("riot-proxy", "prod"), "Deploy to production");
	expect(deploy?.disabled).toBe(true);
	expect(txt(block("riot-proxy", "prod"))).toContain(
		"A deploy request is open for this environment.",
	);
	expect(rbButton("prod").disabled).toBe(true);
	buttonIn(confirmIn(block("riot-proxy", "prod")), "Cancel")?.click();
	await expect.poll(() => confirmIn(block("riot-proxy", "prod"))).toBeNull();
	// The other way round.
	buttonIn(block("riot-proxy", "prod"), "Deploy to production")?.click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	expect(rbButton("prod").disabled).toBe(true);
	expect(txt(rbBlock("prod"))).toContain(
		"A deploy request is open for this environment.",
	);
	expect(h.calls.length).toBe(0);
});

test("a screen that is unmounted after a rollback click sends nothing", async () => {
	const h = hub([STARTED]);
	await setup([RB()], { fetcher: h.f });
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	cleanup?.();
	cleanup = undefined;
	await new Promise((r) => setTimeout(r, 30));
	expect(h.calls.length).toBe(0);
});

test("the rollback list with its panel open looks right", async () => {
	await setup([RB()]);
	choose("prod", "v2.9.0");
	rbButton("prod").click();
	await expect
		.poll(() => confirmIn(block("riot-proxy", "prod")))
		.not.toBeNull();
	expect(document.querySelector("[style]")).toBeNull();
	await shot("deploys-rollback");
});
