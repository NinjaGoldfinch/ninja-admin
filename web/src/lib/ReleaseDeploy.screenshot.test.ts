import { mount, unmount } from "svelte";
import { afterEach, describe, expect, test } from "vitest";
import { page } from "vitest/browser";
import App from "../App.svelte";
import "../styles";
import { REFUSAL_TEXT } from "./deploys";
import { FakeSource, item } from "./fakeSource";
import ReleaseDeploy from "./ReleaseDeploy.svelte";
import {
	ALPHA_STEP_UP_TEXT,
	ALPHA_WAITING_TEXT,
	alphaReasonText,
	BRANCH_REFUSED_RULESET_TEXT,
	BUMP_CHECKS_TEXT,
	BUMP_STATE_TEXT,
	BUMP_STEP_UP_TEXT,
	BUMP_WAITING_TEXT,
	builtOtherText,
	bumpBranchLeftText,
	bumpConfirmText,
	bumpReasonText,
	HEAD_CHANGED_TEXT,
	NOT_ALPHA_TEXT,
	NOTES_REFUSED_TEXT,
	PRERELEASE_STATE_TEXT,
	PUBLISHED_AGAIN_TEXT,
	previewReasonText,
	REF_REFUSED_RULESET_TEXT,
	RELEASE_STEP_UP_TEXT,
	releaseReasonText,
	SIGNING_NOT_SET_TEXT,
	TOO_MANY_TEXT,
} from "./releases";
import type { CredentialsLike } from "./signin";
import { STEP_UP_TEXT } from "./stepup";
import { connectStream } from "./stream";

describe("the deploys cases", () => {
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
	afterEach(async () => {
		await page.viewport(960, 540);
		cleanup?.();
		cleanup = undefined;
		document.body.innerHTML = "";
		location.hash = "";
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
		const previews: string[] = [];
		let n = 0;
		const f = async (path: string, init: RequestInit = {}) => {
			// The page reads each service's preview: none has release rules here.
			if (path.startsWith("/api/releases?")) {
				previews.push(path);
				return new Response(JSON.stringify({ error: "no_release" }), {
					status: 422,
				});
			}
			calls.push({ path, body: String(init.body ?? "") });
			const r: Reply =
				path === "/api/deploys"
					? (deploys[Math.min(n++, deploys.length - 1)] ?? { status: 500 })
					: (extra[path] ?? STEP_ROUTES[path] ?? { status: 500 });
			if (r === "network") throw new TypeError("down");
			return new Response(
				r.body === undefined ? null : JSON.stringify(r.body),
				{
					status: r.status,
				},
			);
		};
		return {
			f,
			calls,
			previews: () => previews,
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
		// The service in the address. The default is riot-proxy.
		service?: string;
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
		location.hash = `#/ship/${opts.service ?? "riot-proxy"}`;
		const host = document.createElement("div");
		host.className = "p-4";
		document.body.append(host);
		const comp = mount(ReleaseDeploy, {
			target: host,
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
			.poll(() => document.querySelectorAll("[data-ship-entry]").length)
			.toBeGreaterThan(0);
		return src;
	}

	const txt = (el: Element | null | undefined) =>
		el?.textContent?.replace(/\s+/g, " ").trim() ?? "";
	const entryOf = (s: string) =>
		document.querySelector(`[data-ship-entry="${s}"]`);
	const part = (s: string, p: string) =>
		txt(entryOf(s)?.querySelector(`[data-entry-${p}]`));
	const entryNames = () =>
		[...document.querySelectorAll("[data-ship-entry]")].map((e) =>
			e.getAttribute("data-ship-entry"),
		);
	const goTo = async (service: string) => {
		location.hash = `#/ship/${service}`;
		await expect
			.poll(() => txt(document.querySelector("[data-detail-name]")))
			.toBe(service);
	};

	// The environment block of a service, when that service is the chosen one.
	const block = (service: string, env: string) =>
		document.querySelector(
			`[data-environments="${service}"] [data-offer="${env}"]`,
		);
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

	test("the list matches the stream", async () => {
		await setup();
		expect(entryNames()).toEqual([
			"factory",
			"kage-recorder",
			"ninja-deploy",
			"ninja-docs",
			"ninja-monitor",
			"riot-proxy",
		]);
		expect(part("ninja-deploy", "name")).toBe("ninja-deploy (stale)");
		expect(part("kage-recorder", "name")).toBe("kage-recorder");
		expect(part("factory", "versions")).toBe("Staging —, production —");
		expect(part("kage-recorder", "versions")).toBe(
			"Staging v1.4.0, production v1.4.0",
		);
		expect(part("ninja-deploy", "versions")).toBe(
			"Staging v0.3.0, production v0.2.0",
		);
		expect(part("riot-proxy", "versions")).toBe(
			"Staging v2.13.0, production v2.12.0",
		);
		expect(part("riot-proxy", "marks")).toBe("behind");
		expect(part("ninja-docs", "marks")).toBe("mismatch (reports v0.1.9)");
		expect(
			entryOf("kage-recorder")?.querySelector("[data-entry-marks]"),
		).toBeNull();
		expect(entryOf("factory")?.querySelector("[data-entry-marks]")).toBeNull();
	});

	test("the detail shows the latest release, the run in progress, the marks and the live versions", async () => {
		await setup();
		await goTo("ninja-monitor");
		const env = document.querySelector('[data-environments="ninja-monitor"]');
		expect(txt(env?.querySelector("[data-env-latest]"))).toBe(
			"Latest release: v0.9.1",
		);
		expect(txt(env?.querySelector("[data-env-progress]"))).toBe(
			"In progress: prod v0.9.1 (in progress)",
		);
		expect(txt(env?.querySelector("[data-env-marks]"))).toBe("Marks: —");
		await goTo("riot-proxy");
		const live = document.querySelector('[data-environments="riot-proxy"]');
		expect(txt(live?.querySelector('[data-offer="staging"] [data-live]'))).toBe(
			"Staging is on v2.13.0, smoke passed",
		);
		expect(txt(live?.querySelector('[data-offer="prod"] [data-live]'))).toBe(
			"Production is on v2.12.0",
		);
	});

	test("an event updates an entry without a remount, and removed drops it", async () => {
		const src = await setup();
		const el = entryOf("riot-proxy");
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
		await expect
			.poll(() => part("riot-proxy", "versions"))
			.toBe("Staging v2.13.0, production v2.13.0");
		expect(entryOf("riot-proxy")).toBe(el);
		expect(
			entryOf("riot-proxy")?.querySelector("[data-entry-marks]"),
		).toBeNull();
		src.emit("deploys", bitem("riot-proxy", null, { removed: true }));
		await expect.poll(() => entryNames()).not.toContain("riot-proxy");
	});

	test("a name with markup shows as literal text", async () => {
		const src = await setup();
		src.emit("deploys", bitem("<b>x</b>", body("<b>x</b>")));
		await expect.poll(() => entryNames()).toContain("<b>x</b>");
		expect(document.querySelector("nav b")).toBeNull();
	});

	test("two identical runs on one service both render", async () => {
		const src = await setup();
		const run = {
			environment: "prod",
			version: "v1.0.0",
			state: "in_progress",
		};
		src.emit(
			"deploys",
			bitem("twin", body("twin", { in_progress: [run, run] })),
		);
		await expect.poll(() => entryNames()).toContain("twin");
		await goTo("twin");
		expect(
			document.querySelectorAll("[data-env-progress] span.text-text").length,
		).toBe(2);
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
		await goTo("plain");
		expect(block("plain", "staging")).toBeNull();
		expect(txt(document.querySelector("[data-no-environments]"))).toBe(
			"No environments: this service is released only.",
		);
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
					buttonIn(block("riot-proxy", "staging"), "Deploy to staging")
						?.disabled,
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
		await expect
			.poll(() => txt(block("riot-proxy", "prod")))
			.toContain("Queued");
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
			{
				status: 502,
				body: { error: "dispatch_unknown", message: "zz-marker" },
			},
		]);
		await setup([RP()], { fetcher: h.f });
		buttonIn(block("riot-proxy", "staging"), "Deploy to staging")?.click();
		await expect
			.poll(() => txt(block("riot-proxy", "staging")))
			.toContain("Check Actions on GitHub before trying again");
		expect(
			buttonIn(block("riot-proxy", "staging"), "Try again"),
		).toBeUndefined();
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
			expect(txt(block("riot-proxy", "prod"))).toContain(
				"Waiting for approval",
			);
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
			buttonIn(
				confirmIn(block("riot-proxy", "prod")),
				"Deploy with break-glass",
			);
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
		await expect
			.poll(() => txt(block("riot-proxy", "prod")))
			.toContain("Queued");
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
			// The previews answer at once and are not counted.
			if (path.startsWith("/api/releases?")) {
				return Promise.resolve(
					new Response(JSON.stringify({ error: "no_release" }), {
						status: 422,
					}),
				);
			}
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

	async function shot(name: string, height = 900) {
		await page.viewport(960, height);
		await document.fonts.ready;
		(document.activeElement as HTMLElement | null)?.blur();
		await expect
			.element(page.elementLocator(document.body))
			.toMatchScreenshot(name);
	}

	test("a row that allows a deploy looks right", async () => {
		await setup([RP()]);
		await shot("ship-deploys-allowed");
	});

	test("a row that refuses with a reason looks right", async () => {
		await setup([
			RP({ offers: offersOf("v2.13.0", "already_live", "statuses_unknown") }),
		]);
		await shot("ship-deploys-refused");
	});

	test("a run under way looks right", async () => {
		await setup([RP(), runItem("deploying")]);
		await shot("ship-deploys-under-way");
	});

	test("a run waiting for approval looks right", async () => {
		await setup([RP(), runItem("waiting")]);
		await shot("ship-deploys-waiting");
	});

	test("a live run looks right", async () => {
		await setup([RP(), runItem("live")]);
		await shot("ship-deploys-live");
	});

	test("a failed run looks right", async () => {
		await setup([RP(), runItem("failed")]);
		await shot("ship-deploys-failed");
	});

	test("a rolled back run looks right", async () => {
		await setup([RP(), runItem("rolled_back")]);
		await shot("ship-deploys-rolled-back");
	});

	test("a lost run looks right", async () => {
		await setup([RP(), runItem("lost")]);
		await shot("ship-deploys-lost");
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
		await shot("ship-deploys-break-glass");
	});

	test("the deploys screen looks right", async () => {
		await setup();
		await shot("ship-deploys", 700);
	});

	test("a deploy run in the stream shows deploying in the list and no preview is a deploy call", async () => {
		const h = hub([]);
		await setup([RP(), runItem("deploying")], { fetcher: h.f });
		await expect
			.poll(() =>
				txt(entryOf("riot-proxy")?.querySelector("[data-entry-deploying]")),
			)
			.toBe("deploying");
		expect(h.calls.length).toBe(0);
		expect(h.previews().length).toBeGreaterThan(0);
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
		await setup([
			RB({ rollback: [listOf("prod", [["v2.10.0", "under_way"]])] }),
		]);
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
		await expect
			.poll(() => confirmIn(block("riot-proxy", "staging")))
			.toBeNull();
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
		await expect
			.poll(() => txt(block("riot-proxy", "prod")))
			.toContain("Queued");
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
		const deploy = buttonIn(
			block("riot-proxy", "prod"),
			"Deploy to production",
		);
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
		await shot("ship-deploys-rollback");
	});
});

describe("the releases cases and the page", () => {
	const T = Date.UTC(2026, 11, 14, 9, 30);
	const COMMIT = "0123456789abcdef0123456789abcdef01234567";
	const OTHER = "fedcba9876543210fedcba9876543210fedcba98";

	const board = (
		service: string,
		extra: Record<string, unknown> = {},
		stale = false,
	) =>
		item(
			"board",
			`deploys/${service}`,
			{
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
			},
			{ topic: "deploys", fetched_at_ms: T, stale },
		);

	const ALLOWED = [
		{ version: "v0.4.1", outcome: "allowed", file_matches: true },
		{ version: "v0.5.0", outcome: "version_mismatch", file_matches: false },
		{ version: "v1.0.0", outcome: "version_mismatch", file_matches: false },
	];

	// The preview's alpha object: kage-recorder's shape, with an alpha on another
	// commit than the head.
	const PRE = (extra: Record<string, unknown> = {}) => ({
		configured: true,
		workflow: "ci.yml",
		branch: "main",
		declared: "0.4.1",
		outcome: "allowed",
		message: "an alpha may be asked for",
		newest: { tag: "v0.4.1-alpha.2", commit: OTHER },
		latest_request: null,
		...extra,
	});

	const PRE_REQ = (state: string, extra: Record<string, unknown> = {}) => ({
		request_id: "request-id-0000000001",
		commit: COMMIT,
		run_commit: null,
		version: "0.4.1",
		state,
		run_id: 777,
		tag: null,
		republished: false,
		...extra,
	});

	const pv = (service: string, extra: Record<string, unknown> = {}) => ({
		service,
		repo: `o/${service}`,
		signing_set: true,
		default_branch: "main",
		commit: COMMIT,
		latest_stable: "v0.4.0",
		commits: [
			{ sha: "a1b2c3d", title: "Add the release page" },
			{ sha: "b2c3d4e", title: "Fix the audit filter" },
			{ sha: "c3d4e5f", title: "Update the docs" },
		],
		commits_total: 3,
		commits_cut: false,
		checks: { not_green: [], not_green_cut: false },
		version_file: {
			path: "Cargo.toml",
			kind: "cargo",
			value: "0.4.1",
			value_cut: false,
			refusal: null,
		},
		proposals: { patch: "v0.4.1", minor: "v0.5.0", major: "v1.0.0" },
		results: ALLOWED,
		latest_request: null,
		prerelease: PRE(),
		...extra,
	});

	const lastRequest = (state: string, notes = "pending", tag = "v0.4.1") => ({
		request_id: "request-id-0000000001",
		tag,
		state,
		notes_state: notes,
	});

	let cleanup: (() => void) | undefined;
	afterEach(async () => {
		await page.viewport(960, 540);
		cleanup?.();
		cleanup = undefined;
		document.body.innerHTML = "";
		location.hash = "";
	});

	const buf = (...n: number[]) => new Uint8Array(n).buffer;

	type Reply =
		| { status: number; body?: unknown }
		| "network"
		// An answer held back until the test lets it go.
		| (() => Promise<Reply>);

	const STEP: Reply = { status: 403, body: { error: "step_up_required" } };
	const TAGGED = (extra: Record<string, unknown> = {}): Reply => ({
		status: 201,
		body: {
			request_id: "x",
			service: "ninja-admin",
			tag: "v0.4.1",
			commit: COMMIT,
			state: "tagged",
			tag_url: "https://evil.example/tag",
			...extra,
		},
	});
	const ok = (b: unknown): Reply => ({ status: 200, body: b });
	const NO_RELEASE: Reply = { status: 422, body: { error: "no_release" } };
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

	// A fake hub. The answers for each service's preview and for the post come
	// from lists, in order, and the last one repeats. Everything is recorded.
	function hub(
		previews: Record<string, Reply[]>,
		posts: Reply[] = [{ status: 500 }],
		alphaPosts: Reply[] = [{ status: 500 }],
		bumpPostList: Reply[] = [{ status: 500 }],
	) {
		const calls: { path: string; body: string }[] = [];
		const seen: Record<string, number> = {};
		let n = 0;
		let na = 0;
		let nb = 0;
		const f = async (path: string, init: RequestInit = {}) => {
			calls.push({ path, body: String(init.body ?? "") });
			let r: Reply = { status: 500 };
			const serviceOf = () =>
				new URLSearchParams(path.slice(path.indexOf("?") + 1)).get("service") ??
				"";
			if (path === "/api/releases") {
				r = posts[Math.min(n++, posts.length - 1)] ?? { status: 500 };
			} else if (path === "/api/releases/prerelease") {
				r = alphaPosts[Math.min(na++, alphaPosts.length - 1)] ?? {
					status: 500,
				};
			} else if (path === "/api/releases/bump") {
				r = bumpPostList[Math.min(nb++, bumpPostList.length - 1)] ?? {
					status: 500,
				};
			} else if (path.startsWith("/api/releases?service=")) {
				const s = serviceOf();
				const list = previews[s] ?? [NO_RELEASE];
				const i = seen[s] ?? 0;
				seen[s] = i + 1;
				r = list[Math.min(i, list.length - 1)] ?? { status: 500 };
			} else {
				r = STEP_ROUTES[path] ?? { status: 500 };
			}
			while (typeof r === "function") r = await r();
			if (r === "network") throw new TypeError("down");
			return new Response(
				r.body === undefined ? null : JSON.stringify(r.body),
				{
					status: r.status,
				},
			);
		};
		return {
			f,
			calls,
			posts: () => calls.filter((c) => c.path === "/api/releases"),
			alphaPosts: () =>
				calls.filter((c) => c.path === "/api/releases/prerelease"),
			bumpPosts: () => calls.filter((c) => c.path === "/api/releases/bump"),
			gets: (s?: string) =>
				calls.filter(
					(c) =>
						c.path.startsWith("/api/releases?") &&
						(s === undefined ||
							new URLSearchParams(c.path.split("?")[1]).get("service") === s),
				).length,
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
		// The service in the address: "" for none. The default is ninja-admin.
		service?: string;
		items?: unknown[];
		services?: string[];
		credentials?: CredentialsLike;
		newId?: () => string;
		onsignedout?: () => void;
		open?: boolean;
		followMs?: number;
		alphaFollowMs?: number;
		bumpFollowMs?: number;
		ready?: boolean;
		now?: () => Date;
	};

	async function setup(
		f: (p: string, i?: RequestInit) => Promise<Response>,
		opts: Opts = {},
	) {
		await document.fonts.load('400 14px "IBM Plex Sans"');
		await document.fonts.load('500 14px "IBM Plex Sans"');
		await document.fonts.ready;
		const src = new FakeSource();
		const stream = connectStream("/x", () => src);
		const host = document.createElement("div");
		host.className = "p-4";
		document.body.append(host);
		const chosenService = opts.service ?? "ninja-admin";
		location.hash = chosenService === "" ? "#/ship" : `#/ship/${chosenService}`;
		const comp = mount(ReleaseDeploy, {
			target: host,
			props: {
				stream,
				fetcher: f,
				credentials: opts.credentials ?? fakeCreds().c,
				newId: opts.newId ?? makeIds().newId,
				onsignedout: opts.onsignedout ?? (() => {}),
				followMs: opts.followMs ?? 60000,
				alphaFollowMs: opts.alphaFollowMs ?? 60000,
				bumpFollowMs: opts.bumpFollowMs ?? 60000,
				...(opts.now ? { now: opts.now } : {}),
			},
		});
		let gone = false;
		const stop = () => {
			if (gone) return;
			gone = true;
			unmount(comp);
			stream.close();
		};
		cleanup = stop;
		if (opts.open !== false) src.emit("open", "");
		src.emit("snapshot", {
			items:
				opts.items ??
				(opts.services ?? ["ninja-admin", "kage-recorder"]).map((s) =>
					board(s),
				),
		});
		if (opts.ready !== false) {
			await expect
				.poll(() => document.querySelector("[data-head]"))
				.not.toBeNull();
		}
		return { src, stop };
	}

	const card = (s = "ninja-admin") =>
		document.querySelector(`[data-release="${s}"]`);
	const txt = (el: Element | null | undefined) =>
		el?.textContent?.replace(/\s+/g, " ").trim() ?? "";
	const button = (el: Element | null | undefined, name: string) =>
		[...(el?.querySelectorAll("button") ?? [])].find(
			(b) => b.textContent?.trim() === name,
		);
	const part = (name: string) =>
		card()?.querySelector<HTMLElement>(`[data-part="${name}"]`) ?? null;
	// The stable button, never the one inside the confirmation.
	const release = () =>
		[...(part("stable")?.querySelectorAll("button") ?? [])].find(
			(b) =>
				b.textContent?.trim().startsWith("Publish stable ") &&
				b.closest("[data-confirm]") === null,
		);
	const stableConfirm = () =>
		card()?.querySelector<HTMLElement>("[data-confirm-stable]") ?? null;
	const confirmStable = () =>
		[...(stableConfirm()?.querySelectorAll("button") ?? [])]
			.find((b) => b.textContent?.trim().startsWith("Publish stable "))
			?.click();
	const confirmEl = () => card()?.querySelector("[data-confirm]") ?? null;
	const attempt = () => txt(card()?.querySelector("[data-attempt]"));

	function type(text: string) {
		const ta = card()?.querySelector("textarea") as HTMLTextAreaElement;
		ta.value = text;
		ta.dispatchEvent(new Event("input", { bubbles: true }));
	}

	async function openConfirm() {
		release()?.click();
		await expect.poll(confirmEl).not.toBeNull();
	}

	async function confirmRelease() {
		await openConfirm();
		confirmStable();
	}

	async function shot(name: string, height = 760, width = 960) {
		// The whole card, with the button and what follows it.
		await page.viewport(width, height + 400);
		await document.fonts.ready;
		(document.activeElement as HTMLElement | null)?.blur();
		await expect
			.element(page.elementLocator(document.body))
			.toMatchScreenshot(name);
	}

	const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

	test("a release that is allowed looks right", async () => {
		const h = hub({
			"ninja-admin": [ok(pv("ninja-admin"))],
			"kage-recorder": [NO_RELEASE],
		});
		await setup(h.f);
		await expect
			.poll(() => txt(document.body))
			.toContain("Not released from the panel");
		expect(txt(card())).toContain("No failed or pending checks");
		expect(txt(card())).toContain("a1b2c3d Add the release page");
		expect(txt(card())).toContain("Cargo.toml (cargo): 0.4.1");
		expect(
			txt(card("ninja-admin")?.querySelector("[data-choice=patch]")),
		).toContain("Allowed");
		expect(release()?.disabled).toBe(false);
		type("Adds the release page.\nFixes the audit filter.");
		await shot("ship-releases-allowed");
	});

	test("a release refused for red checks looks right", async () => {
		const refused = ALLOWED.map((r) => ({ ...r, outcome: "checks_failed" }));
		const h = hub({
			"ninja-admin": [
				ok(
					pv("ninja-admin", {
						checks: {
							not_green: [
								{ name: "check", kind: "check_run", state: "failed" },
								{ name: "ci/build", kind: "status", state: "pending" },
							],
							not_green_cut: false,
						},
						results: refused,
					}),
				),
			],
			"kage-recorder": [NO_RELEASE],
		});
		await setup(h.f);
		await expect
			.poll(() => txt(document.body))
			.toContain("Not released from the panel");
		const t = txt(card());
		expect(t).toContain("check (check run): failed");
		expect(t).toContain("ci/build (status): pending");
		expect(t).toContain(releaseReasonText("checks_failed"));
		expect(release()?.disabled).toBe(true);
		expect(txt(card()?.querySelector("[data-reason]"))).toBe(
			releaseReasonText("checks_failed"),
		);
		await shot("ship-releases-refused");
	});

	test("a tag that was created looks right", async () => {
		const h = hub(
			{
				"ninja-admin": [
					ok(pv("ninja-admin")),
					ok(
						pv("ninja-admin", {
							latest_stable: "v0.4.1",
							latest_request: lastRequest("tagged"),
							proposals: { patch: "v0.4.2", minor: "v0.5.0", major: "v1.0.0" },
							// The file still says 0.4.1, so the hub's answer is a mismatch.
							results: ["v0.4.2", "v0.5.0", "v1.0.0"].map((version) => ({
								version,
								outcome: "version_mismatch",
								file_matches: false,
							})),
						}),
					),
				],
				"kage-recorder": [NO_RELEASE],
			},
			[STEP, TAGGED()],
		);
		const ids = makeIds();
		await setup(h.f, { newId: ids.newId });
		type("Adds the release page.");
		await confirmRelease();
		await expect
			.poll(() => txt(card()))
			.toContain("Notes: The notes will be added");
		expect(attempt()).toContain("v0.4.1: tag created on GitHub");
		// The notes went with the tag, so the box is empty for the next release.
		expect(
			card()?.querySelector<HTMLTextAreaElement>("textarea")?.value ?? "",
		).toBe("");
		const a = card()?.querySelector("[data-attempt] a") as HTMLAnchorElement;
		expect(a.href).toBe("https://github.com/o/ninja-admin/releases/tag/v0.4.1");
		await shot("ship-releases-tagged");
	});

	test("without a signing key the page says so and offers no stable button", async () => {
		const h = hub({
			"ninja-admin": [ok(pv("ninja-admin", { signing_set: false }))],
		});
		await setup(h.f, { services: ["ninja-admin"] });
		expect(txt(card())).toContain(SIGNING_NOT_SET_TEXT);
		expect(txt(card())).toContain("Releases from the panel");
		expect(release()).toBeUndefined();
		expect(card()?.querySelector("input[type=radio]")).toBeNull();
	});

	test("a service with no release table shows its line in the list and its text in the detail", async () => {
		const h = hub({
			"ninja-admin": [ok(pv("ninja-admin"))],
			"kage-recorder": [NO_RELEASE],
		});
		await setup(h.f);
		await expect.poll(() => card("kage-recorder")).toBeNull();
		await expect
			.poll(() =>
				txt(
					document
						.querySelector('[data-ship-entry="kage-recorder"]')
						?.querySelector("[data-entry-status]"),
				),
			)
			.toBe("Not released from the panel.");
		expect(document.querySelector("[data-hidden]")).toBeNull();
		// One preview each, one at a time.
		expect(h.gets("ninja-admin")).toBe(1);
		expect(h.gets("kage-recorder")).toBe(1);
	});

	test("the post carries the preview's exact commit and the cleaned notes", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [TAGGED()]);
		const ids = makeIds();
		await setup(h.f, { services: ["ninja-admin"], newId: ids.newId });
		type("line one\r\nline two  \n\n");
		await openConfirm();
		expect(txt(confirmEl())).toContain(
			`Publish stable v0.4.1 of ninja-admin at commit ${COMMIT}?`,
		);
		expect(
			confirmEl()?.querySelector("[data-confirm-notes]")?.textContent,
		).toBe("line one\nline two");
		confirmStable();
		await expect.poll(() => h.posts().length).toBe(1);
		expect(JSON.parse(h.posts()[0]?.body ?? "")).toEqual({
			service: "ninja-admin",
			version: "v0.4.1",
			commit: COMMIT,
			request_id: "request-id-0000000001",
			notes: "line one\nline two",
		});
		expect(h.posts()[0]?.body).not.toContain("\\r");
	});

	test("no notes means no notes key, and another choice sends that version", async () => {
		const results = [
			{ version: "v0.4.1", outcome: "allowed", file_matches: true },
			{ version: "v0.5.0", outcome: "allowed", file_matches: true },
			{ version: "v1.0.0", outcome: "allowed", file_matches: true },
		];
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin", { results }))] }, [
			TAGGED(),
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		const minor = card()?.querySelector("[data-choice=minor] input");
		(minor as HTMLInputElement).click();
		await confirmRelease();
		await expect.poll(() => h.posts().length).toBe(1);
		const body = JSON.parse(h.posts()[0]?.body ?? "");
		expect(body.version).toBe("v0.5.0");
		expect(Object.keys(body).sort()).toEqual([
			"commit",
			"request_id",
			"service",
			"version",
		]);
	});

	test("a step-up answer runs one passkey check and sends the same text again", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [STEP, TAGGED()]);
		const k = fakeCreds();
		const ids = makeIds();
		await setup(h.f, {
			services: ["ninja-admin"],
			credentials: k.c,
			newId: ids.newId,
		});
		type("n");
		await confirmRelease();
		await expect.poll(attempt).toContain("tag created on GitHub");
		expect(
			h.paths().filter((p) => p !== "/api/releases?service=ninja-admin"),
		).toEqual([
			"/api/releases",
			"/auth/step-up/start",
			"/auth/step-up/finish",
			"/api/releases",
		]);
		const posts = h.posts();
		expect(posts[0]?.body).toBe(posts[1]?.body);
		expect(ids.used.length).toBe(1);
		expect(k.k.gets).toBe(1);
	});

	test("a cancelled passkey ends the attempt, and the next click makes a new id", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [STEP]);
		const k = fakeCreds(true);
		const ids = makeIds();
		await setup(h.f, {
			services: ["ninja-admin"],
			credentials: k.c,
			newId: ids.newId,
		});
		await confirmRelease();
		await expect.poll(attempt).toBe(RELEASE_STEP_UP_TEXT.cancelled);
		expect(h.posts().length).toBe(1);
		// The attempt ended, so the preview was read again.
		await expect.poll(() => h.gets("ninja-admin")).toBe(2);
		await confirmRelease();
		await expect.poll(() => ids.used.length).toBe(2);
		expect(ids.used[0]).not.toBe(ids.used[1]);
	});

	test("no answer then Try again sends the same id and the same text", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [
			"network",
			TAGGED(),
		]);
		const ids = makeIds();
		await setup(h.f, { services: ["ninja-admin"], newId: ids.newId });
		type("note");
		await confirmRelease();
		await expect.poll(attempt).toContain("No answer from the hub");
		// No re-read while the attempt is open.
		expect(h.gets("ninja-admin")).toBe(1);
		button(card(), "Try again")?.click();
		await expect.poll(attempt).toContain("tag created on GitHub");
		const posts = h.posts();
		expect(posts).toHaveLength(2);
		expect(posts[0]?.body).toBe(posts[1]?.body);
		expect(ids.used).toHaveLength(1);
		// A later attempt makes a new id.
		await expect.poll(() => release()?.disabled).toBe(false);
		await confirmRelease();
		await expect.poll(() => ids.used.length).toBe(2);
	});

	test("a bare 429 on the preview shows the too-many text", async () => {
		const h = hub({ "ninja-admin": [{ status: 429 }] });
		await setup(h.f, {
			service: "",
			ready: false,
			items: [board("ninja-admin")],
		});
		await expect
			.poll(() => entryText("ninja-admin", "status"))
			.toContain(TOO_MANY_TEXT);
	});

	test("a bare 429 on the post says so and Try again sends the same id and text", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [
			{ status: 429 },
			TAGGED(),
		]);
		const ids = makeIds();
		await setup(h.f, { services: ["ninja-admin"], newId: ids.newId });
		await confirmRelease();
		await expect.poll(attempt).toContain(TOO_MANY_TEXT);
		expect(button(card(), "Try again")).toBeDefined();
		button(card(), "Try again")?.click();
		await expect.poll(attempt).toContain("tag created on GitHub");
		const posts = h.posts();
		expect(posts).toHaveLength(2);
		expect(posts[0]?.body).toBe(posts[1]?.body);
		expect(ids.used).toHaveLength(1);
	});

	test("under_way on a retry starts the follow instead of a refusal", async () => {
		const h = hub(
			{
				"ninja-admin": [
					ok(pv("ninja-admin")),
					ok(pv("ninja-admin", { latest_request: lastRequest("tagging") })),
					ok(pv("ninja-admin", { latest_request: lastRequest("tagged") })),
				],
			},
			["network", { status: 409, body: { error: "under_way" } }],
		);
		await setup(h.f, { services: ["ninja-admin"], followMs: 20 });
		await confirmRelease();
		await expect.poll(attempt).toContain("No answer");
		button(card(), "Try again")?.click();
		await expect
			.poll(() => txt(card()?.querySelector("[data-latest-request]")))
			.toContain("Tag created on GitHub");
		expect(attempt()).not.toContain(releaseReasonText("under_way"));
		const a = card()?.querySelector(
			"[data-latest-request] a",
		) as HTMLAnchorElement;
		expect(a.href).toBe("https://github.com/o/ninja-admin/releases/tag/v0.4.1");
		expect(h.posts()[0]?.body).toBe(h.posts()[1]?.body);
	});

	test("ref_unknown is followed until the tag is on GitHub, and the link is built from the repo", async () => {
		const h = hub(
			{
				"ninja-admin": [
					ok(pv("ninja-admin")),
					ok(
						pv("ninja-admin", {
							latest_request: lastRequest("unconfirmed"),
							tag_url: "https://evil.example/a",
						}),
					),
					ok(
						pv("ninja-admin", {
							latest_request: lastRequest("tagged"),
							tag_url: "https://evil.example/b",
						}),
					),
				],
			},
			[
				{
					status: 502,
					body: { error: "ref_unknown", maybe_created: true, message: "m" },
				},
			],
		);
		await setup(h.f, { services: ["ninja-admin"], followMs: 20 });
		await confirmRelease();
		await expect.poll(attempt).toBe(releaseReasonText("ref_unknown"));
		await expect
			.poll(() => txt(card()?.querySelector("[data-latest-request]")))
			.toContain("Tag created on GitHub");
		const a = card()?.querySelector(
			"[data-latest-request] a",
		) as HTMLAnchorElement;
		expect(a.getAttribute("href")).toBe(
			"https://github.com/o/ninja-admin/releases/tag/v0.4.1",
		);
		expect(a.target).toBe("_blank");
		expect(a.rel).toBe("noopener noreferrer");
		expect(document.body.innerHTML).not.toContain("evil.example");
		// It stopped at tagged.
		const n = h.gets("ninja-admin");
		await wait(100);
		expect(h.gets("ninja-admin")).toBe(n);
	});

	test("a tag in the answer that is not the one sent is not shown", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [
			TAGGED({ tag: "v9.9.9" }),
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await confirmRelease();
		await expect.poll(attempt).toContain("v0.4.1: tag created on GitHub");
		expect(document.body.textContent).not.toContain("v9.9.9");
		const other = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [
			TAGGED({ commit: OTHER }),
		]);
		cleanup?.();
		document.body.innerHTML = "";
		await setup(other.f, { services: ["ninja-admin"] });
		await confirmRelease();
		await expect.poll(attempt).toContain("v0.4.1: tag created on GitHub");
	});

	test("a 201 whose body cannot be read counts as tagged for the version sent", async () => {
		const f = async (path: string, init?: RequestInit) => {
			if (path === "/api/releases" && init?.method === "POST") {
				return new Response("<html", { status: 201 });
			}
			return new Response(JSON.stringify(pv("ninja-admin")), { status: 200 });
		};
		await setup(f, { services: ["ninja-admin"] });
		await confirmRelease();
		await expect.poll(attempt).toContain("v0.4.1: tag created on GitHub");
	});

	test("an unknown refusal name shows as itself, and a known one as its text", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [
			{ status: 409, body: { error: "brand_new_refusal" } },
			{ status: 409, body: { error: "tag_exists" } },
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await confirmRelease();
		await expect.poll(attempt).toBe("brand_new_refusal");
		await expect.poll(() => h.gets("ninja-admin")).toBe(2);
		await confirmRelease();
		await expect.poll(attempt).toBe(releaseReasonText("tag_exists"));
	});

	test("tag_not_verified shows the text for its reason", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [
			{
				status: 502,
				body: { error: "tag_not_verified", reason: "unknown_key" },
			},
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await confirmRelease();
		await expect.poll(attempt).toContain("Signing key");
	});

	test("the stable button is off, with a fixed reason, for each blocking state", async () => {
		// The stream is not live.
		const h1 = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h1.f, { services: ["ninja-admin"], open: false });
		expect(release()?.disabled).toBe(true);
		expect(txt(card()?.querySelector("[data-reason]"))).toBe(
			"Waiting for the connection to the hub.",
		);
		cleanup?.();
		document.body.innerHTML = "";

		// The notes are refused.
		const h2 = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h2.f, { services: ["ninja-admin"] });
		type(`bad${String.fromCharCode(27)}notes`);
		await expect.poll(() => release()?.disabled).toBe(true);
		expect(txt(card()?.querySelector("[data-reason]"))).toBe(
			NOTES_REFUSED_TEXT,
		);
		type("fine");
		await expect.poll(() => release()?.disabled).toBe(false);

		// An attempt is open.
		release()?.click();
		await expect.poll(confirmEl).not.toBeNull();
		expect(release()?.disabled).toBe(true);
		expect(txt(card()?.querySelector("[data-reason]"))).toContain("is open");
		button(confirmEl(), "Cancel")?.click();
		await expect.poll(() => release()?.disabled).toBe(false);
		cleanup?.();
		document.body.innerHTML = "";

		// A tag is being made for this service.
		const h3 = hub({
			"ninja-admin": [
				ok(pv("ninja-admin", { latest_request: lastRequest("tagging") })),
			],
		});
		await setup(h3.f, { services: ["ninja-admin"] });
		expect(release()?.disabled).toBe(true);
		expect(txt(card()?.querySelector("[data-reason]"))).toContain("being made");
	});

	test("the notes field shows its count and the refusal text", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h.f, { services: ["ninja-admin"] });
		type("abc");
		await expect
			.poll(() => txt(card()?.querySelector("[data-notes-count]")))
			.toBe("3 / 8000");
		type("a".repeat(8001));
		await expect
			.poll(() => txt(card()?.querySelector("[data-notes-count]")))
			.toContain(NOTES_REFUSED_TEXT);
		expect(release()?.disabled).toBe(true);
	});

	test("cut lists say so, and repository text is shown as text only", async () => {
		const h = hub({
			"ninja-admin": [
				ok(
					pv("ninja-admin", {
						commits: [{ sha: "a1b2c3d", title: "<b>bold</b> <img src=x>" }],
						commits_total: 5,
						commits_cut: true,
						checks: {
							not_green: [
								{ name: "<i>x</i>", kind: "status", state: "pending" },
							],
							not_green_cut: true,
						},
						version_file: {
							path: "<u>p</u>",
							kind: "npm",
							value: "<s>1.0.0",
							value_cut: true,
							refusal: null,
						},
					}),
				),
			],
		});
		await setup(h.f, { services: ["ninja-admin"] });
		expect(txt(card()?.querySelector("[data-commits-cut]"))).toBe("and 4 more");
		expect(txt(card()?.querySelector("[data-checks-cut]"))).toBe(
			"and more checks not shown",
		);
		expect(txt(card()?.querySelector("[data-version-file]"))).toContain(
			"<s>1.0.0…",
		);
		expect(txt(card())).toContain("<b>bold</b> <img src=x>");
		expect(card()?.querySelector("b, img, i, u, s")).toBeNull();
	});

	test("a version file refusal shows its fixed text", async () => {
		const h = hub({
			"ninja-admin": [
				ok(
					pv("ninja-admin", {
						version_file: {
							path: "Cargo.toml",
							kind: "cargo",
							value: null,
							value_cut: false,
							refusal: "version_file_not_utf8",
						},
						results: ALLOWED.map((r) => ({
							...r,
							outcome: "version_file_not_utf8",
						})),
					}),
				),
			],
		});
		await setup(h.f, { services: ["ninja-admin"] });
		expect(txt(card()?.querySelector("[data-version-file]"))).toContain(
			releaseReasonText("version_file_not_utf8"),
		);
	});

	test("a read that failed shows fixed text and Refresh reads again", async () => {
		const h = hub({
			"ninja-admin": [
				{ status: 429, body: { error: "rate_limited" } },
				ok(pv("ninja-admin")),
			],
		});
		await setup(h.f, { services: ["ninja-admin"], ready: false });
		await expect
			.poll(() => txt(card()?.querySelector("[data-read-error]")))
			.toBe(previewReasonText("rate_limited"));
		button(card(), "Refresh")?.click();
		await expect
			.poll(() => card()?.querySelector("[data-head]"))
			.not.toBeNull();
		expect(card()?.querySelector("[data-read-error]")).toBeNull();
	});

	test("four previews are in flight at once", async () => {
		const names = ["a", "b", "c", "d", "e", "f"];
		const letGo: Record<string, () => void> = {};
		const previews: Record<string, Reply[]> = {};
		for (const n of names) {
			previews[n] = [
				() =>
					new Promise<Reply>((resolve) => {
						letGo[n] = () => resolve(ok(pv(n)));
					}),
			];
		}
		const h = hub(previews);
		await setup(h.f, { services: names, ready: false });
		await expect.poll(() => h.gets()).toBe(4);
		await wait(100);
		expect(h.gets()).toBe(4);
		letGo.a?.();
		await expect.poll(() => h.gets()).toBe(5);
		for (const n of names) {
			await expect.poll(() => letGo[n] !== undefined || n === "f").toBe(true);
		}
		for (const n of names) letGo[n]?.();
		await expect.poll(() => h.gets()).toBe(6);
	});

	test("Refresh shows Checking… and keeps the data", async () => {
		let letGo: () => void = () => {};
		const h = hub({
			"ninja-admin": [
				ok(pv("ninja-admin")),
				() =>
					new Promise<Reply>((resolve) => {
						letGo = () => resolve(ok(pv("ninja-admin", { commit: OTHER })));
					}),
			],
		});
		await setup(h.f, { services: ["ninja-admin"] });
		const refresh = () => button(card(), "Refresh") as HTMLButtonElement;
		expect(card()?.querySelector("[data-checking]")).toBeNull();
		expect(refresh().disabled).toBe(false);
		refresh().click();
		await expect
			.poll(() => txt(card()?.querySelector("[data-checking]")))
			.toBe("Checking…");
		expect(card()?.querySelector("[data-head]")).not.toBeNull();
		expect(txt(card())).not.toContain("Loading…");
		expect(refresh().disabled).toBe(true);
		letGo();
		await expect
			.poll(() => card()?.querySelector("[data-checking]"))
			.toBeNull();
		expect(refresh().disabled).toBe(false);
		expect(txt(card()?.querySelector("[data-head]"))).toContain(OTHER);
		expect(h.paths().filter((p) => p.endsWith("&fresh=1"))).toEqual([
			"/api/releases?service=ninja-admin&fresh=1",
		]);
		expect(h.paths()[0]).toBe("/api/releases?service=ninja-admin");
	});

	test("a failed re-read keeps the data and says when it was last read", async () => {
		const h = hub({
			"ninja-admin": [
				ok(pv("ninja-admin")),
				{ status: 502, body: { error: "github_unavailable" } },
			],
		});
		await setup(h.f, {
			services: ["ninja-admin"],
			now: () => new Date(2026, 11, 14, 12, 3, 41),
		});
		button(card(), "Refresh")?.click();
		await expect
			.poll(() => txt(card()?.querySelector("[data-read-error]")))
			.toBe("Last read 12:03:41. GitHub did not answer in time. Try Refresh.");
		expect(card()?.querySelector("[data-head]")).not.toBeNull();
	});

	test("a 401 on a preview signs out", async () => {
		let out = 0;
		const h = hub({ "ninja-admin": [{ status: 401, body: {} }] });
		await setup(h.f, {
			services: ["ninja-admin"],
			ready: false,
			onsignedout: () => out++,
		});
		await expect.poll(() => out).toBe(1);
	});

	test("the follow stops after 20 re-reads and asks for a Refresh", async () => {
		const tagging = ok(
			pv("ninja-admin", { latest_request: lastRequest("tagging") }),
		);
		const h = hub({ "ninja-admin": [tagging] });
		await setup(h.f, { services: ["ninja-admin"], followMs: 2 });
		await expect
			.poll(() => txt(card()?.querySelector("[data-waiting]")))
			.toBe("Still waiting for GitHub. Press Refresh to look again.");
		expect(h.gets("ninja-admin")).toBe(21);
		await wait(50);
		expect(h.gets("ninja-admin")).toBe(21);
		button(card(), "Refresh")?.click();
		await expect.poll(() => h.gets("ninja-admin")).toBeGreaterThan(21);
	});

	test("a 429 during the follow does not end it", async () => {
		const h = hub({
			"ninja-admin": [
				ok(pv("ninja-admin", { latest_request: lastRequest("tagging") })),
				{ status: 429, body: { error: "rate_limited" } },
				ok(pv("ninja-admin", { latest_request: lastRequest("tagged") })),
			],
		});
		await setup(h.f, { services: ["ninja-admin"], followMs: 20 });
		await expect
			.poll(() => txt(card()?.querySelector("[data-latest-request]")))
			.toContain("Tag created on GitHub");
		expect(h.gets("ninja-admin")).toBe(3);
	});

	test("a lost request shows its fixed text and the follow stops", async () => {
		const h = hub({
			"ninja-admin": [
				ok(
					pv("ninja-admin", {
						latest_request: lastRequest("unconfirmed", "none"),
					}),
				),
				ok(pv("ninja-admin", { latest_request: lastRequest("lost", "none") })),
			],
		});
		await setup(h.f, { services: ["ninja-admin"], followMs: 20 });
		await expect
			.poll(() => txt(card()?.querySelector("[data-latest-request]")))
			.toContain("No tag was found on GitHub for this request.");
		const n = h.gets("ninja-admin");
		await wait(80);
		expect(h.gets("ninja-admin")).toBe(n);
	});

	test("the follow sends nothing once the screen is gone", async () => {
		const h = hub({
			"ninja-admin": [
				ok(pv("ninja-admin", { latest_request: lastRequest("tagging") })),
			],
		});
		const { stop } = await setup(h.f, {
			services: ["ninja-admin"],
			followMs: 20,
		});
		await expect.poll(() => h.gets("ninja-admin")).toBeGreaterThan(1);
		stop();
		await wait(30);
		const n = h.calls.length;
		await wait(100);
		expect(h.calls.length).toBe(n);
	});

	test("nothing is read again while the post is in flight", async () => {
		let answerPost: (r: Response) => void = () => {};
		const calls: string[] = [];
		const f = async (path: string, init?: RequestInit) => {
			calls.push(path);
			if (path === "/api/releases" && init?.method === "POST") {
				return new Promise<Response>((r) => {
					answerPost = r;
				});
			}
			return new Response(JSON.stringify(pv("ninja-admin")), { status: 200 });
		};
		await setup(f, { services: ["ninja-admin"], followMs: 10 });
		await confirmRelease();
		await expect.poll(() => calls.includes("/api/releases")).toBe(true);
		const n = calls.length;
		await wait(80);
		expect(calls.length).toBe(n);
		answerPost(
			new Response(JSON.stringify((TAGGED() as { body: unknown }).body), {
				status: 201,
			}),
		);
		await expect.poll(attempt).toContain("tag created on GitHub");
	});

	test("the page has no style attribute", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h.f, { services: ["ninja-admin"] });
		await openConfirm();
		expect(document.querySelectorAll("[style]").length).toBe(0);
		expect(document.querySelectorAll("form").length).toBe(0);
		for (const b of document.querySelectorAll("button")) {
			expect(b.getAttribute("type")).toBe("button");
		}
	});

	// ---- alpha builds ----

	const alphaBtn = () =>
		button(card(), "Publish alpha") as HTMLButtonElement | undefined;
	const alphaConfirm = () =>
		card()?.querySelector("[data-confirm-alpha]") ?? null;
	const alphaRow = () => txt(card()?.querySelector("[data-alpha]"));
	const alphaReason = () => txt(card()?.querySelector("[data-alpha-reason]"));
	const alphaAttempt = () => txt(card()?.querySelector("[data-alpha-attempt]"));
	const alphaLine = () => txt(card()?.querySelector("[data-alpha-request]"));
	const hrefIn = (sel: string) =>
		card()?.querySelector<HTMLAnchorElement>(`${sel} a`)?.href ?? null;
	const only = (p: unknown) => hub({ "ninja-admin": [ok(p)] });

	async function openAlpha() {
		alphaBtn()?.click();
		await expect.poll(alphaConfirm).not.toBeNull();
	}

	const qs = (path: string) => new URLSearchParams(path.split("?")[1] ?? "");
	const previewPaths = (h: ReturnType<typeof hub>) =>
		h.paths().filter((p) => p.startsWith("/api/releases?"));

	test("the card has a Stable and an Alpha line, and the page is plain", async () => {
		const h = only(pv("ninja-admin"));
		await setup(h.f, { services: ["ninja-admin"] });
		expect(txt(card()?.querySelector("[data-latest-stable]"))).toBe(
			"Stable: v0.4.0",
		);
		expect(alphaRow()).toBe("Alpha: v0.4.1-alpha.2 at fedcba987654");
		expect(card()?.querySelector("[style]")).toBeNull();
		expect(document.querySelector("form")).toBeNull();
	});

	test("a card with no stable tag and no alpha says so", async () => {
		const h = only(
			pv("ninja-admin", {
				latest_stable: null,
				commits: null,
				prerelease: PRE({ newest: null }),
			}),
		);
		await setup(h.f, { services: ["ninja-admin"] });
		expect(txt(card()?.querySelector("[data-latest-stable]"))).toBe(
			"Stable: No stable tag yet",
		);
		expect(alphaRow()).toBe("Alpha: No alpha yet");
	});

	test("no alpha object, or one not configured, shows a fixed line and no button", async () => {
		const { prerelease: _p, ...bare } = pv("ninja-admin");
		await setup(only(bare).f, { services: ["ninja-admin"] });
		expect(alphaRow()).toBe("Alpha: The hub sent no alpha details.");
		expect(alphaBtn()).toBeUndefined();
		expect(release()?.disabled).toBe(false);
		cleanup?.();
		document.body.innerHTML = "";
		await setup(
			only(
				pv("ninja-admin", {
					prerelease: PRE({
						configured: false,
						outcome: "no_prerelease",
						workflow: null,
						declared: null,
						newest: null,
					}),
				}),
			).f,
			{ services: ["ninja-admin"] },
		);
		expect(alphaRow()).toBe(`Alpha: ${alphaReasonText("no_prerelease")}`);
		expect(alphaBtn()).toBeUndefined();
	});

	test("the button is on without a signing key", async () => {
		const h = only(pv("ninja-admin", { signing_set: false }));
		await setup(h.f, { services: ["ninja-admin"] });
		expect(release()).toBeUndefined();
		expect(alphaBtn()?.disabled).toBe(false);
		expect(card()?.querySelector("[data-alpha-reason]")).toBeNull();
	});

	test("the button is off, with a reason, when the outcome is not allowed", async () => {
		await setup(
			only(
				pv("ninja-admin", { prerelease: PRE({ outcome: "already_released" }) }),
			).f,
			{ services: ["ninja-admin"] },
		);
		expect(alphaBtn()?.disabled).toBe(true);
		expect(alphaReason()).toBe("Declare the next version to publish alphas.");
		cleanup?.();
		document.body.innerHTML = "";
		await setup(
			only(pv("ninja-admin", { prerelease: PRE({ outcome: "checks_failed" }) }))
				.f,
			{ services: ["ninja-admin"] },
		);
		expect(alphaReason()).toBe(alphaReasonText("checks_failed"));
	});

	test("the button is off while an alpha request is live", async () => {
		const h = only(
			pv("ninja-admin", {
				prerelease: PRE({ latest_request: PRE_REQ("running") }),
			}),
		);
		await setup(h.f, { services: ["ninja-admin"] });
		expect(alphaBtn()?.disabled).toBe(true);
		expect(alphaReason()).toBe("An alpha run is under way for this service.");
	});

	test("the alpha confirm names the version, branch and 12 characters of the commit", async () => {
		await setup(only(pv("ninja-admin")).f, { services: ["ninja-admin"] });
		await openAlpha();
		const t = txt(alphaConfirm());
		expect(t).toContain("Publish an alpha of 0.4.1 from main at 0123456789ab?");
		expect(t).toContain(
			"CI names the alpha and publishes it. A fresh passkey check is needed.",
		);
		expect(t).not.toContain("already has");
		expect(alphaConfirm()?.querySelector("[data-confirm-notes]")).toBeNull();
		expect(alphaConfirm()?.querySelector("textarea")).toBeNull();
		expect(document.querySelector("form")).toBeNull();
		expect(alphaBtn()?.disabled).toBe(true);
		await shot("ship-releases-alpha-confirm", 900);
	});

	test("the confirm warns when the head already has the newest alpha", async () => {
		await setup(
			only(
				pv("ninja-admin", {
					prerelease: PRE({
						newest: { tag: "v0.4.1-alpha.23", commit: COMMIT },
					}),
				}),
			).f,
			{ services: ["ninja-admin"] },
		);
		await openAlpha();
		expect(txt(alphaConfirm())).toContain(
			"This commit already has v0.4.1-alpha.23. CI builds it again and replaces that alpha's files.",
		);
		button(alphaConfirm(), "Cancel")?.click();
		await expect.poll(alphaConfirm).toBeNull();
		expect(alphaBtn()?.disabled).toBe(false);
	});

	test("an alpha attempt steps up once, keeps one id, and stays apart from the stable one", async () => {
		const h = hub(
			{
				"ninja-admin": [
					ok(pv("ninja-admin")),
					ok(
						pv("ninja-admin", {
							prerelease: PRE({ latest_request: PRE_REQ("queued") }),
						}),
					),
				],
			},
			[{ status: 500, body: { error: "unavailable" } }],
			[
				STEP,
				{
					status: 202,
					body: { run_id: 777, run_url: "https://evil.example/r" },
				},
			],
		);
		const ids = makeIds();
		const creds = fakeCreds();
		await setup(h.f, {
			services: ["ninja-admin"],
			newId: ids.newId,
			credentials: creds.c,
		});
		// Opening the alpha confirmation closes the stable one and sends nothing.
		await openConfirm();
		await openAlpha();
		expect(stableConfirm()).toBeNull();
		expect(h.posts()).toHaveLength(0);
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(() => txt(card())).toContain("queued");
		expect(creds.k.gets).toBe(1);
		expect(ids.used).toEqual(["request-id-0000000001"]);
		const sent = h.alphaPosts();
		expect(sent).toHaveLength(2);
		expect(sent[1]?.body).toBe(sent[0]?.body);
		expect(JSON.parse(sent[0]?.body ?? "")).toEqual({
			service: "ninja-admin",
			commit: COMMIT,
			request_id: "request-id-0000000001",
		});
		expect(h.posts()).toHaveLength(0);
		await openConfirm();
		confirmStable();
		await expect.poll(() => h.posts().length).toBe(1);
		expect(ids.used).toEqual([
			"request-id-0000000001",
			"request-id-0000000002",
		]);
		expect(JSON.parse(h.posts()[0]?.body ?? "").request_id).toBe(
			"request-id-0000000002",
		);
		expect(alphaLine()).toContain(PRERELEASE_STATE_TEXT.get("queued"));
		expect(hrefIn("[data-alpha-request]")).toBe(
			"https://github.com/o/ninja-admin/actions/runs/777",
		);
		expect(txt(card())).not.toContain("evil");
	});

	test("a failed passkey check sends nothing and says no run was started", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [], [STEP]);
		await setup(h.f, {
			services: ["ninja-admin"],
			credentials: fakeCreds(true).c,
		});
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toBe(ALPHA_STEP_UP_TEXT.cancelled);
	});

	test("with no answer, Try again sends the same id and the same text", async () => {
		const h = hub(
			{ "ninja-admin": [ok(pv("ninja-admin"))] },
			[],
			["network", { status: 202, body: { run_id: 9 } }],
		);
		const ids = makeIds();
		await setup(h.f, { services: ["ninja-admin"], newId: ids.newId });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toContain("No answer from the hub");
		expect(alphaBtn()?.disabled).toBe(true);
		button(card(), "Try again")?.click();
		await expect.poll(() => h.alphaPosts().length).toBe(2);
		expect(h.alphaPosts()[1]?.body).toBe(h.alphaPosts()[0]?.body);
		expect(ids.used).toHaveLength(1);
	});

	test("a dispatch the hub cannot place says a run may have started", async () => {
		const h = hub(
			{ "ninja-admin": [ok(pv("ninja-admin"))] },
			[],
			[
				{
					status: 502,
					body: { error: "dispatch_unknown", maybe_started: true },
				},
			],
		);
		await setup(h.f, { services: ["ninja-admin"] });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toBe(alphaReasonText("dispatch_unknown"));
		expect(alphaAttempt()).not.toContain("No run was started");
	});

	test("a refused alpha shows its fixed text, never the hub's message", async () => {
		const h = hub(
			{ "ninja-admin": [ok(pv("ninja-admin"))] },
			[],
			[{ status: 409, body: { error: "head_moved", message: "evil text" } }],
		);
		await setup(h.f, { services: ["ninja-admin"] });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toBe(alphaReasonText("head_moved"));
		expect(txt(card())).not.toContain("evil");
	});

	test("the button is off while the request is being sent", async () => {
		let release: () => void = () => {};
		const gate = new Promise<void>((r) => {
			release = r;
		});
		const h = hub(
			{ "ninja-admin": [ok(pv("ninja-admin"))] },
			[],
			[
				async () => {
					await gate;
					return { status: 202, body: { run_id: 5 } };
				},
			],
		);
		await setup(h.f, { services: ["ninja-admin"] });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toContain("sending");
		expect(alphaBtn()?.disabled).toBe(true);
		expect(alphaReason()).toBe("A request is being sent for this service.");
		release();
		await expect.poll(alphaAttempt).toContain("Alpha requested");
	});

	test("the follow runs from queued to running to published, with run link then release link, and never fresh", async () => {
		const states = [
			ok(pv("ninja-admin")),
			ok(
				pv("ninja-admin", {
					prerelease: PRE({ latest_request: PRE_REQ("queued") }),
				}),
			),
			ok(
				pv("ninja-admin", {
					prerelease: PRE({ latest_request: PRE_REQ("running") }),
				}),
			),
			ok(
				pv("ninja-admin", {
					prerelease: PRE({
						newest: { tag: "v0.4.1-alpha.3", commit: COMMIT },
						latest_request: PRE_REQ("published", {
							tag: "v0.4.1-alpha.3",
							run_commit: COMMIT,
						}),
					}),
				}),
			),
		];
		const h = hub(
			{ "ninja-admin": states },
			[],
			[{ status: 202, body: { run_id: 777 } }],
		);
		await setup(h.f, { services: ["ninja-admin"], alphaFollowMs: 250 });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaLine).toContain("queued");
		expect(hrefIn("[data-alpha-request]")).toBe(
			"https://github.com/o/ninja-admin/actions/runs/777",
		);
		await expect.poll(alphaLine).toContain("running");
		await expect.poll(alphaLine).toContain("The alpha is published.");
		expect(hrefIn("[data-alpha-request]")).toBe(
			"https://github.com/o/ninja-admin/releases/tag/v0.4.1-alpha.3",
		);
		expect(card()?.querySelectorAll("[data-alpha-request] a")).toHaveLength(1);
		expect(alphaRow()).toBe("Alpha: v0.4.1-alpha.3 at 0123456789ab");
		// The follow stops once the request is final.
		const n = previewPaths(h).length;
		await wait(600);
		expect(previewPaths(h)).toHaveLength(n);
		for (const p of previewPaths(h)) expect(qs(p).has("fresh"), p).toBe(false);
		expect(card()?.querySelector("[style]")).toBeNull();
	});

	test("a live alpha, running, looks right", async () => {
		await setup(
			only(
				pv("ninja-admin", {
					prerelease: PRE({ latest_request: PRE_REQ("running") }),
				}),
			).f,
			{ services: ["ninja-admin"] },
		);
		expect(alphaLine()).toContain("The run is running on GitHub.");
		await shot("ship-releases-alpha-running");
	});

	test("a published alpha looks right", async () => {
		await setup(
			only(
				pv("ninja-admin", {
					prerelease: PRE({
						newest: { tag: "v0.4.1-alpha.3", commit: COMMIT },
						latest_request: PRE_REQ("published", {
							tag: "v0.4.1-alpha.3",
							run_commit: COMMIT,
						}),
					}),
				}),
			).f,
			{ services: ["ninja-admin"] },
		);
		expect(alphaLine()).toContain("The alpha is published.");
		await shot("ship-releases-alpha-published");
	});

	async function stateCase(
		req: Record<string, unknown>,
		extra: Record<string, unknown> = {},
	) {
		cleanup?.();
		document.body.innerHTML = "";
		await setup(
			only(
				pv("ninja-admin", {
					prerelease: PRE({ latest_request: req, ...extra }),
				}),
			).f,
			{ services: ["ninja-admin"] },
		);
	}

	test("each state has its text and its links", async () => {
		await stateCase(PRE_REQ("waiting"));
		expect(alphaLine()).toContain(
			"The run is waiting for an approval on GitHub.",
		);
		expect(hrefIn("[data-alpha-request]")).toContain("/actions/runs/777");

		await stateCase(
			PRE_REQ("published", {
				tag: "v0.4.1-alpha.2",
				republished: true,
				run_commit: COMMIT,
			}),
		);
		expect(alphaLine()).toContain(PUBLISHED_AGAIN_TEXT);
		expect(hrefIn("[data-alpha-request]")).toBe(
			"https://github.com/o/ninja-admin/releases/tag/v0.4.1-alpha.2",
		);

		await stateCase(
			PRE_REQ("published", { tag: "v0.4.1-alpha.3", run_commit: OTHER }),
		);
		expect(txt(card()?.querySelector("[data-alpha-built-other]"))).toBe(
			builtOtherText("main", OTHER),
		);
		expect(txt(card()?.querySelector("[data-alpha-built-other]"))).toContain(
			"main moved before the run started; CI built fedcba987654",
		);

		await stateCase(PRE_REQ("not_published", { run_commit: COMMIT }));
		expect(alphaLine()).toContain(
			"The run finished without publishing an alpha. Open the run.",
		);
		expect(hrefIn("[data-alpha-request]")).toContain("/actions/runs/777");

		await stateCase(PRE_REQ("failed", { run_commit: COMMIT }));
		expect(alphaLine()).toContain(
			"Re-run its failed jobs on GitHub, or land a commit: until then this commit's checks count as failed.",
		);
		expect(hrefIn("[data-alpha-request]")).toContain("/actions/runs/777");
		expect(alphaBtn()?.disabled).toBe(false);

		await stateCase(PRE_REQ("refused", { run_id: null }));
		expect(alphaLine()).toContain(PRERELEASE_STATE_TEXT.get("refused"));
		expect(card()?.querySelector("[data-alpha-request] a")).toBeNull();

		await stateCase(PRE_REQ("lost", { run_id: null }));
		expect(alphaLine()).toContain(PRERELEASE_STATE_TEXT.get("lost"));
		expect(alphaLine()).not.toContain("No run was started");

		await stateCase(PRE_REQ("dispatching", { run_id: null }));
		expect(alphaLine()).toContain(PRERELEASE_STATE_TEXT.get("dispatching"));
		expect(alphaBtn()?.disabled).toBe(true);
	});

	test("a hub that sends odd text for message, workflow or urls shows none of it", async () => {
		await setup(
			only(
				pv("ninja-admin", {
					prerelease: PRE({
						message: "ODDTEXT",
						workflow: "ODDFLOW.yml",
						latest_request: PRE_REQ("running", {
							run_url: "https://evil.example/x",
						}),
					}),
				}),
			).f,
			{ services: ["ninja-admin"] },
		);
		expect(txt(card())).not.toContain("ODD");
		expect(txt(card())).not.toContain("evil");
		expect(card()?.querySelector('a[href*="evil"]')).toBeNull();
	});

	test("the alpha follow asks for Refresh after 45 re-reads, and Refresh starts it again", async () => {
		const h = only(
			pv("ninja-admin", {
				prerelease: PRE({ latest_request: PRE_REQ("running") }),
			}),
		);
		await setup(h.f, { services: ["ninja-admin"], alphaFollowMs: 2 });
		await expect
			.poll(() => card()?.querySelector("[data-alpha-waiting]"), {
				timeout: 5000,
			})
			.not.toBeNull();
		expect(txt(card()?.querySelector("[data-alpha-waiting]"))).toBe(
			ALPHA_WAITING_TEXT,
		);
		// One read to start, then 45 re-reads.
		expect(h.gets("ninja-admin")).toBe(46);
		await wait(60);
		expect(h.gets("ninja-admin")).toBe(46);
		button(card(), "Refresh")?.click();
		await expect.poll(() => h.gets("ninja-admin")).toBeGreaterThan(47);
		await expect.poll(() => h.gets("ninja-admin"), { timeout: 5000 }).toBe(92);
	});

	test("a 429, a 500 or a lost connection does not end the alpha follow", async () => {
		const running = ok(
			pv("ninja-admin", {
				prerelease: PRE({ latest_request: PRE_REQ("running") }),
			}),
		);
		const done = ok(
			pv("ninja-admin", {
				prerelease: PRE({
					newest: { tag: "v0.4.1-alpha.3", commit: COMMIT },
					latest_request: PRE_REQ("published", { tag: "v0.4.1-alpha.3" }),
				}),
			}),
		);
		const h = hub({
			"ninja-admin": [
				running,
				{ status: 429, body: { error: "rate_limited" } },
				{ status: 500 },
				"network",
				running,
				done,
			],
		});
		await setup(h.f, { services: ["ninja-admin"], alphaFollowMs: 10 });
		await expect
			.poll(alphaLine, { timeout: 5000 })
			.toContain("The alpha is published.");
	});

	test("a stable ref_refused with reason ruleset, or with none, has its own text", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [
			{ status: 502, body: { error: "ref_refused", reason: "ruleset" } },
			{ status: 502, body: { error: "ref_refused" } },
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await confirmRelease();
		await expect.poll(attempt).toBe(REF_REFUSED_RULESET_TEXT);
		expect(attempt()).not.toContain("No answer");
		await confirmRelease();
		await expect.poll(attempt).toBe(releaseReasonText("ref_refused"));
		expect(attempt()).toContain("add the hub's GitHub App to its bypass list");
		expect(attempt()).not.toContain("No answer");
	});

	test("a failed reload after a 202 does not end the follow, and the button stays off", async () => {
		const queued = ok(
			pv("ninja-admin", {
				prerelease: PRE({ latest_request: PRE_REQ("queued") }),
			}),
		);
		const h = hub(
			{
				"ninja-admin": [
					ok(pv("ninja-admin")),
					{ status: 429, body: { error: "rate_limited" } },
					queued,
				],
			},
			[],
			[{ status: 202, body: { run_id: 777 } }],
		);
		await setup(h.f, { services: ["ninja-admin"], alphaFollowMs: 250 });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toContain("Alpha requested");
		await expect.poll(() => h.gets("ninja-admin")).toBe(2);
		expect(alphaBtn()?.disabled).toBe(true);
		await expect.poll(alphaLine, { timeout: 3000 }).toContain("queued");
	});

	test("a later request from another client does not revive a finished attempt", async () => {
		const published = (extra: Record<string, unknown> = {}) =>
			ok(
				pv("ninja-admin", {
					prerelease: PRE({
						newest: { tag: "v0.4.1-alpha.3", commit: COMMIT },
						latest_request: PRE_REQ("published", {
							tag: "v0.4.1-alpha.3",
							...extra,
						}),
					}),
				}),
			);
		const h = hub(
			{
				"ninja-admin": [
					ok(pv("ninja-admin")),
					published(),
					published({ request_id: "request-id-other-device", run_id: 888 }),
				],
			},
			[],
			[{ status: 202, body: { run_id: 777 } }],
		);
		await setup(h.f, { services: ["ninja-admin"] });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(() => h.gets("ninja-admin")).toBe(2);
		await expect.poll(alphaLine).toContain("The alpha is published.");
		expect(alphaBtn()?.disabled).toBe(false);
		expect(alphaAttempt()).toBe("");
		button(card(), "Refresh")?.click();
		await expect.poll(() => h.gets("ninja-admin")).toBe(3);
		await wait(100);
		expect(alphaAttempt()).toBe("");
		expect(txt(card())).not.toContain("Alpha requested");
		expect(alphaBtn()?.disabled).toBe(false);
	});

	test("with no request ever shown, giving up says so", async () => {
		const h = hub(
			{ "ninja-admin": [ok(pv("ninja-admin")), { status: 500 }] },
			[],
			[{ status: 202, body: { run_id: 777 } }],
		);
		await setup(h.f, { services: ["ninja-admin"], alphaFollowMs: 2 });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect
			.poll(() => card()?.querySelector("[data-alpha-waiting]"), {
				timeout: 5000,
			})
			.not.toBeNull();
		expect(txt(card()?.querySelector("[data-alpha-waiting]"))).toBe(
			ALPHA_WAITING_TEXT,
		);
	});

	// ---- the version bump ----

	const BUMP = (extra: Record<string, unknown> = {}) => ({
		files: [{ path: "Cargo.lock", kind: "cargo-lock" }],
		from: "0.4.1",
		offers: { patch: "0.4.2", minor: "0.5.0", major: "1.0.0" },
		can_ask: true,
		refusal: null,
		message: "BUMPMESSAGE",
		latest: null,
		...extra,
	});

	const BUMP_LATEST = (extra: Record<string, unknown> = {}) => ({
		version: "0.4.2",
		branch: "release-bump/v0.4.2",
		state: "open",
		checks: "pending",
		head_changed: false,
		pr_number: 12,
		branch_left: false,
		...extra,
	});

	const withBump = (extra: Record<string, unknown> = {}, more = {}) =>
		pv("ninja-admin", { bump: BUMP(extra), ...more });

	const bumpBtn = () =>
		button(card(), "Prepare next version") as HTMLButtonElement | undefined;
	const bumpReason = () => txt(card()?.querySelector("[data-bump-reason]"));
	const bumpAttempt = () => txt(card()?.querySelector("[data-bump-attempt]"));
	const bumpEnded = () =>
		["[data-bump-attempt]", "[data-bump-attempt-branch-left]"]
			.map((q) => txt(card()?.querySelector(q)))
			.filter((t) => t !== "")
			.join(" ");
	const bumpLatest = () => txt(card()?.querySelector("[data-bump-latest]"));
	const bumpConfirm = () =>
		card()?.querySelector("[data-confirm-bump]") ?? null;

	async function openBump(kind = "patch") {
		bumpBtn()?.click();
		await expect
			.poll(() => card()?.querySelector("[data-bump-offers]"))
			.not.toBeNull();
		card()?.querySelector<HTMLButtonElement>(`[data-offer="${kind}"]`)?.click();
		await expect.poll(bumpConfirm).not.toBeNull();
	}

	const bumpHub = (p: unknown, posts: Reply[]) =>
		hub({ "ninja-admin": [ok(p)] }, [], [], posts);

	const BUMPED = (extra: Record<string, unknown> = {}): Reply => ({
		status: 201,
		body: {
			request_id: "x",
			service: "ninja-admin",
			version: "0.4.2",
			commit: COMMIT,
			branch: "release-bump/v0.4.2",
			state: "open",
			pr_number: 12,
			pr_url: "https://evil.example/pull/12",
			bump_commit: OTHER,
			...extra,
		},
	});

	function reset() {
		cleanup?.();
		cleanup = undefined;
		document.body.innerHTML = "";
	}

	test("a card with no bump object shows no bump section", async () => {
		await setup(only(pv("ninja-admin")).f, { services: ["ninja-admin"] });
		expect(bumpBtn()).toBeUndefined();
		expect(txt(card())).not.toContain("Version bump");
		reset();
		// A malformed one is the same.
		await setup(only(pv("ninja-admin", { bump: { from: 5 } })).f, {
			services: ["ninja-admin"],
		});
		expect(bumpBtn()).toBeUndefined();
		expect(txt(card())).not.toContain("Version bump");
	});

	test("the bump button is on when the hub allows it, with no merge button, form or style", async () => {
		await setup(only(withBump()).f, { services: ["ninja-admin"] });
		expect(bumpBtn()?.disabled).toBe(false);
		expect(bumpReason()).toBe("");
		expect(
			[...(card()?.querySelectorAll("button") ?? [])].filter((b) =>
				/merge|close/i.test(b.textContent ?? ""),
			),
		).toEqual([]);
		expect(document.querySelector("form")).toBeNull();
		expect(document.querySelector("[style]")).toBeNull();
		expect(txt(card())).not.toContain("BUMPMESSAGE");
	});

	test("the bump button is off, with its reason, while the stream is not live", async () => {
		await setup(only(withBump()).f, { services: ["ninja-admin"], open: false });
		expect(bumpBtn()?.disabled).toBe(true);
		expect(bumpReason()).toBe("Waiting for the connection to the hub.");
	});

	test("the bump button is off while the latest bump is opening or open", async () => {
		for (const state of ["opening", "open"]) {
			await setup(only(withBump({ latest: BUMP_LATEST({ state }) })).f, {
				services: ["ninja-admin"],
			});
			expect(bumpBtn()?.disabled, state).toBe(true);
			expect(bumpReason(), state).toContain("pull request is open");
			reset();
		}
	});

	test("the bump button is off with the refusal's text, or a fixed one for none or an unknown name", async () => {
		for (const refusal of ["version", "bump_file", "bump_open"]) {
			await setup(only(withBump({ can_ask: false, refusal })).f, {
				services: ["ninja-admin"],
			});
			expect(bumpBtn()?.disabled, refusal).toBe(true);
			expect(bumpReason(), refusal).toBe(bumpReasonText(refusal));
			reset();
		}
		for (const refusal of [null, "surprise"]) {
			await setup(only(withBump({ can_ask: false, refusal })).f, {
				services: ["ninja-admin"],
			});
			expect(bumpBtn()?.disabled, String(refusal)).toBe(true);
			expect(bumpReason(), String(refusal)).toBe(
				"The hub does not offer a version bump for this service just now.",
			);
			reset();
		}
	});

	test("the bump button is off while a request is in flight", async () => {
		let release!: () => void;
		const held = new Promise<void>((r) => {
			release = r;
		});
		const h = bumpHub(withBump(), [
			async () => {
				await held;
				return BUMPED();
			},
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await openBump();
		button(bumpConfirm(), "Open pull request")?.click();
		await expect.poll(() => h.bumpPosts().length).toBe(1);
		expect(bumpBtn()?.disabled).toBe(true);
		expect(bumpReason()).toBe("A request is being sent for this service.");
		release();
		await expect.poll(bumpAttempt).toContain("Pull request #12 opened.");
	});

	test("the bump button is off while a stable or alpha request is in flight", async () => {
		let release!: () => void;
		const held = new Promise<void>((r) => {
			release = r;
		});
		const h = hub({ "ninja-admin": [ok(withBump())] }, [
			async () => {
				await held;
				return { status: 500 };
			},
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await confirmRelease();
		await expect.poll(() => h.posts().length).toBe(1);
		expect(bumpBtn()?.disabled).toBe(true);
		expect(bumpReason()).toBe("A request is being sent for this service.");
		release();
	});

	test("the offers and the confirm name the service, version, branch and 12 characters", async () => {
		await setup(only(withBump()).f, { services: ["ninja-admin"] });
		bumpBtn()?.click();
		await expect
			.poll(() => card()?.querySelector("[data-bump-offers]"))
			.not.toBeNull();
		expect(
			[...(card()?.querySelectorAll("[data-bump-offers] button") ?? [])].map(
				(b) => txt(b),
			),
		).toEqual(["patch: 0.4.2", "minor: 0.5.0", "major: 1.0.0", "Cancel"]);
		card()?.querySelector<HTMLButtonElement>('[data-offer="minor"]')?.click();
		await expect.poll(bumpConfirm).not.toBeNull();
		expect(txt(bumpConfirm())).toContain(
			bumpConfirmText("ninja-admin", "0.5.0", "main", COMMIT),
		);
		expect(txt(bumpConfirm())).toContain(
			"Open a pull request that bumps ninja-admin to 0.5.0 from main at 0123456789ab?",
		);
		expect(txt(bumpConfirm())).toContain("Merging stays yours, on GitHub");
		button(bumpConfirm(), "Cancel")?.click();
		await expect.poll(bumpConfirm).toBeNull();
		expect(bumpBtn()?.disabled).toBe(false);
	});

	test("a bump steps up once and sends exactly four keys with one id", async () => {
		const h = bumpHub(withBump(), [STEP, BUMPED()]);
		const ids = makeIds();
		const creds = fakeCreds();
		await setup(h.f, {
			services: ["ninja-admin"],
			newId: ids.newId,
			credentials: creds.c,
		});
		await openBump("minor");
		button(bumpConfirm(), "Open pull request")?.click();
		await expect.poll(bumpAttempt).toContain("Pull request #12 opened.");
		expect(creds.k.gets).toBe(1);
		expect(ids.used).toEqual(["request-id-0000000001"]);
		const sent = h.bumpPosts();
		expect(sent).toHaveLength(2);
		expect(sent[1]?.body).toBe(sent[0]?.body);
		expect(JSON.parse(sent[0]?.body ?? "")).toEqual({
			service: "ninja-admin",
			version: "0.5.0",
			commit: COMMIT,
			request_id: "request-id-0000000001",
		});
		expect(
			card()?.querySelector<HTMLAnchorElement>("[data-bump-attempt] a")?.href,
		).toBe("https://github.com/o/ninja-admin/pull/12");
		expect(txt(card())).not.toContain("evil");
		expect(card()?.querySelector('a[href*="evil"]')).toBeNull();
		expect(h.posts()).toHaveLength(0);
		expect(h.alphaPosts()).toHaveLength(0);
	});

	test("two separate bump attempts use different ids", async () => {
		const h = bumpHub(withBump(), [
			{ status: 409, body: { error: "head_moved" } },
		]);
		const ids = makeIds();
		await setup(h.f, { services: ["ninja-admin"], newId: ids.newId });
		for (let i = 1; i <= 2; i++) {
			await openBump();
			button(bumpConfirm(), "Open pull request")?.click();
			await expect.poll(() => h.bumpPosts().length).toBe(i);
			await expect.poll(bumpAttempt).toBe(bumpReasonText("head_moved"));
			await expect.poll(() => bumpBtn()?.disabled).toBe(false);
		}
		expect(ids.used).toHaveLength(2);
		expect(ids.used[0]).not.toBe(ids.used[1]);
	});

	test("with no answer, Try again sends the same id and the same text", async () => {
		const h = bumpHub(withBump(), ["network", BUMPED()]);
		const ids = makeIds();
		await setup(h.f, { services: ["ninja-admin"], newId: ids.newId });
		await openBump();
		button(bumpConfirm(), "Open pull request")?.click();
		await expect.poll(bumpAttempt).toContain("No answer from the hub");
		expect(bumpBtn()?.disabled).toBe(true);
		button(card(), "Try again")?.click();
		await expect.poll(() => h.bumpPosts().length).toBe(2);
		expect(h.bumpPosts()[1]?.body).toBe(h.bumpPosts()[0]?.body);
		expect(ids.used).toHaveLength(1);
	});

	test("a 201 with no usable pr_number says so with no link", async () => {
		for (const n of [undefined, 0, -3, 1.5, "7"]) {
			const h = bumpHub(withBump(), [BUMPED({ pr_number: n })]);
			await setup(h.f, { services: ["ninja-admin"] });
			await openBump();
			button(bumpConfirm(), "Open pull request")?.click();
			await expect.poll(bumpAttempt).toBe("Pull request opened.");
			expect(
				card()?.querySelector("[data-bump-attempt] a"),
				String(n),
			).toBeNull();
			reset();
		}
	});

	test("a failed passkey check sends nothing more and says no pull request was opened", async () => {
		const h = bumpHub(withBump(), [STEP]);
		await setup(h.f, {
			services: ["ninja-admin"],
			credentials: fakeCreds(true).c,
		});
		await openBump();
		button(bumpConfirm(), "Open pull request")?.click();
		await expect.poll(bumpAttempt).toBe(BUMP_STEP_UP_TEXT.cancelled);
		expect(h.bumpPosts()).toHaveLength(1);
	});

	const BRANCH = "release-bump/v0.4.2";

	test("a refusal shows its fixed text, never the hub's message, and reloads once without fresh", async () => {
		const cases: [Reply, string][] = [
			[
				{ status: 409, body: { error: "head_moved", message: "HUBTEXT" } },
				bumpReasonText("head_moved"),
			],
			[
				{ status: 503, body: { error: "app_cannot_bump", message: "HUBTEXT" } },
				bumpReasonText("app_cannot_bump"),
			],
			[
				{
					status: 502,
					body: {
						error: "commit_not_verified",
						message: "HUBTEXT",
						step: "commit",
					},
				},
				bumpReasonText("commit_not_verified"),
			],
			[
				{
					status: 502,
					body: { error: "branch_refused", reason: "ruleset", step: "branch" },
				},
				BRANCH_REFUSED_RULESET_TEXT,
			],
			[
				{
					status: 502,
					body: { error: "pr_refused", branch_left: true, branch: BRANCH },
				},
				`${bumpReasonText("pr_refused")} ${bumpBranchLeftText(BRANCH)}`,
			],
			[
				{ status: 502, body: { error: "bump_unknown", branch_left: true } },
				`${bumpReasonText("bump_unknown")} ${bumpBranchLeftText(undefined)}`,
			],
			[
				{ status: 409, body: { error: "branch_exists", branch: BRANCH } },
				`${bumpReasonText("branch_exists")} Branch: ${BRANCH}`,
			],
			[
				{
					status: 409,
					body: { error: "branch_exists", branch: "evil branch" },
				},
				bumpReasonText("branch_exists"),
			],
			[
				{ status: 422, body: { error: "bump_file", path: "Cargo.lock" } },
				`${bumpReasonText("bump_file")} File: Cargo.lock`,
			],
			[
				{ status: 422, body: { error: "bump_file", path: "/etc/passwd" } },
				bumpReasonText("bump_file"),
			],
			[
				{ status: 409, body: { error: "under_way" } },
				bumpReasonText("under_way"),
			],
			[
				{ status: 422, body: { error: "not_offered" } },
				bumpReasonText("not_offered"),
			],
		];
		for (const [reply, text] of cases) {
			const h = bumpHub(withBump(), [reply]);
			await setup(h.f, { services: ["ninja-admin"] });
			await openBump();
			button(bumpConfirm(), "Open pull request")?.click();
			await expect.poll(bumpEnded).toBe(text);
			expect(txt(card())).not.toContain("HUBTEXT");
			await expect.poll(() => h.gets("ninja-admin")).toBe(2);
			await wait(20);
			expect(h.gets("ninja-admin")).toBe(2);
			expect(previewPaths(h).every((x) => !qs(x).has("fresh"))).toBe(true);
			expect(bumpBtn()?.disabled, text).toBe(false);
			reset();
		}
	});

	test("bump_open links the pull request from the repository and the number", async () => {
		const h = bumpHub(withBump(), [
			{ status: 409, body: { error: "bump_open", pr_number: 5 } },
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await openBump();
		button(bumpConfirm(), "Open pull request")?.click();
		await expect
			.poll(
				() =>
					card()?.querySelector<HTMLAnchorElement>("[data-bump-attempt] a")
						?.href,
			)
			.toBe("https://github.com/o/ninja-admin/pull/5");
	});

	test("under_way on a retry says the first request is being followed", async () => {
		const h = bumpHub(withBump(), [
			"network",
			{ status: 409, body: { error: "under_way" } },
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		await openBump();
		button(bumpConfirm(), "Open pull request")?.click();
		await expect.poll(bumpAttempt).toContain("No answer");
		button(card(), "Try again")?.click();
		await expect
			.poll(bumpAttempt)
			.toBe("The first request is still under way. The page is following it.");
	});

	test("the latest row shows the state, link, checks, head change and branch left", async () => {
		const row = async (extra: Record<string, unknown>) => {
			reset();
			await setup(only(withBump({ latest: BUMP_LATEST(extra) })).f, {
				services: ["ninja-admin"],
			});
		};
		await row({ checks: "failing", head_changed: true });
		expect(bumpLatest()).toContain("Bump to 0.4.2:");
		expect(bumpLatest()).toContain(BUMP_STATE_TEXT.get("open"));
		expect(hrefIn("[data-bump-latest]")).toBe(
			"https://github.com/o/ninja-admin/pull/12",
		);
		expect(txt(card()?.querySelector("[data-bump-checks]"))).toBe(
			BUMP_CHECKS_TEXT.get("failing"),
		);
		expect(txt(card()?.querySelector("[data-bump-head-changed]"))).toBe(
			HEAD_CHANGED_TEXT,
		);
		expect(card()?.querySelector("[data-bump-branch-left]")).toBeNull();

		await row({ state: "merged", checks: "passing" });
		expect(bumpLatest()).toContain(BUMP_STATE_TEXT.get("merged"));
		expect(card()?.querySelector("[data-bump-checks]")).toBeNull();
		expect(card()?.querySelector("[data-bump-head-changed]")).toBeNull();
		expect(bumpBtn()?.disabled).toBe(false);

		await row({ state: "open", checks: null, pr_number: null });
		expect(card()?.querySelector("[data-bump-checks]")).toBeNull();
		expect(card()?.querySelector("[data-bump-latest] a")).toBeNull();

		for (const state of ["failed", "lost"]) {
			await row({ state, branch_left: true, pr_number: null });
			expect(txt(card()?.querySelector("[data-bump-branch-left]")), state).toBe(
				bumpBranchLeftText(BRANCH),
			);
			expect(bumpBtn()?.disabled, state).toBe(false);
		}
		await row({ state: "failed", branch_left: true, branch: "evil/branch" });
		expect(txt(card()?.querySelector("[data-bump-branch-left]"))).toBe(
			bumpBranchLeftText(undefined),
		);
		await row({ state: "closed", branch_left: true });
		expect(card()?.querySelector("[data-bump-branch-left]")).toBeNull();
	});

	test("the bump follow reads at its own pace, never fresh, and stops when merged", async () => {
		const h = hub({
			"ninja-admin": [
				ok(withBump({ latest: BUMP_LATEST({ state: "open" }) })),
				ok(
					withBump({
						latest: BUMP_LATEST({ state: "open", checks: "passing" }),
					}),
				),
				ok(withBump({ latest: BUMP_LATEST({ state: "merged" }) })),
			],
		});
		await setup(h.f, { services: ["ninja-admin"], bumpFollowMs: 5 });
		await expect.poll(() => h.gets("ninja-admin")).toBe(3);
		await expect
			.poll(bumpLatest)
			.toContain(BUMP_STATE_TEXT.get("merged") ?? "");
		await wait(60);
		expect(h.gets("ninja-admin")).toBe(3);
		expect(previewPaths(h).every((x) => !qs(x).has("fresh"))).toBe(true);
	});

	test("a bump follow at the default pace does not re-read soon", async () => {
		const h = only(withBump({ latest: BUMP_LATEST() }));
		await setup(h.f, { services: ["ninja-admin"] });
		await wait(80);
		expect(h.gets("ninja-admin")).toBe(1);
	});

	test("the bump follow asks for Refresh after 45 re-reads, and Refresh starts it again", async () => {
		const h = only(withBump({ latest: BUMP_LATEST() }));
		await setup(h.f, { services: ["ninja-admin"], bumpFollowMs: 2 });
		await expect
			.poll(() => card()?.querySelector("[data-bump-waiting]"), {
				timeout: 5000,
			})
			.not.toBeNull();
		expect(txt(card()?.querySelector("[data-bump-waiting]"))).toBe(
			BUMP_WAITING_TEXT,
		);
		expect(h.gets("ninja-admin")).toBe(46);
		await wait(60);
		expect(h.gets("ninja-admin")).toBe(46);
		button(card(), "Refresh")?.click();
		await expect.poll(() => h.gets("ninja-admin")).toBeGreaterThan(47);
		await expect.poll(() => h.gets("ninja-admin"), { timeout: 5000 }).toBe(92);
	});

	test("an alpha follow and a bump follow on one card keep their own counts", async () => {
		const both = (n: number) =>
			Array.from({ length: n }, () =>
				ok(
					withBump(
						{ latest: BUMP_LATEST() },
						{ prerelease: PRE({ latest_request: PRE_REQ("running") }) },
					),
				),
			);
		// The alpha ends after 10 reads; the bump stays open.
		const h = hub({
			"ninja-admin": [...both(10), ok(withBump({ latest: BUMP_LATEST() }))],
		});
		await setup(h.f, {
			services: ["ninja-admin"],
			alphaFollowMs: 2,
			bumpFollowMs: 2,
		});
		await expect
			.poll(() => card()?.querySelector("[data-bump-waiting]"), {
				timeout: 5000,
			})
			.not.toBeNull();
		expect(card()?.querySelector("[data-alpha-waiting]")).toBeNull();
		expect(h.gets("ninja-admin")).toBe(46);
		reset();

		// The bump ends after 10 reads; the alpha stays live.
		const g = hub({
			"ninja-admin": [
				...both(10),
				ok(
					withBump(
						{ latest: BUMP_LATEST({ state: "merged" }) },
						{ prerelease: PRE({ latest_request: PRE_REQ("running") }) },
					),
				),
			],
		});
		await setup(g.f, {
			services: ["ninja-admin"],
			alphaFollowMs: 2,
			bumpFollowMs: 2,
		});
		await expect
			.poll(() => card()?.querySelector("[data-alpha-waiting]"), {
				timeout: 5000,
			})
			.not.toBeNull();
		expect(card()?.querySelector("[data-bump-waiting]")).toBeNull();
		expect(g.gets("ninja-admin")).toBe(46);
	});

	const FILE_PROPOSALS = {
		patch: "v0.4.1",
		minor: "v0.5.0",
		major: "v1.0.0",
		file: "v0.4.7",
	};

	test("proposals.file is offered beside the other three and sent", async () => {
		const withFile = pv("ninja-admin", {
			proposals: FILE_PROPOSALS,
			results: [
				...ALLOWED,
				{ version: "v0.4.7", outcome: "allowed", file_matches: true },
			],
		});
		const h = hub({ "ninja-admin": [ok(withFile)] }, [
			{ status: 201, body: { tag: "v0.4.7", commit: COMMIT } },
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		const choice = card()?.querySelector('[data-choice="file"]');
		expect(txt(choice)).toContain("version file: v0.4.7");
		expect(txt(choice)).toContain("Allowed");
		choice?.querySelector("input")?.click();
		await confirmRelease();
		await expect.poll(() => h.posts().length).toBe(1);
		expect(JSON.parse(h.posts()[0]?.body ?? "").version).toBe("v0.4.7");
	});

	test("a refused file proposal shows its outcome and keeps the stable button off", async () => {
		const withFile = pv("ninja-admin", {
			proposals: FILE_PROPOSALS,
			results: [
				...ALLOWED,
				{ version: "v0.4.7", outcome: "checks_pending", file_matches: true },
			],
		});
		await setup(only(withFile).f, { services: ["ninja-admin"] });
		const choice = card()?.querySelector('[data-choice="file"]');
		expect(txt(choice)).toContain(releaseReasonText("checks_pending"));
		choice?.querySelector("input")?.click();
		await expect.poll(() => release()?.disabled).toBe(true);
	});

	test("a stale file choice falls back to patch after a re-read without it", async () => {
		const withFile = pv("ninja-admin", { proposals: FILE_PROPOSALS });
		const h = hub({ "ninja-admin": [ok(withFile), ok(pv("ninja-admin"))] }, [
			{ status: 500, body: { error: "unavailable" } },
		]);
		await setup(h.f, { services: ["ninja-admin"] });
		card()
			?.querySelector<HTMLInputElement>('[data-choice="file"] input')
			?.click();
		button(card(), "Refresh")?.click();
		await expect.poll(() => h.gets("ninja-admin")).toBe(2);
		await expect
			.poll(() => card()?.querySelector('[data-choice="file"]'))
			.toBeNull();
		await confirmRelease();
		await expect.poll(() => h.posts().length).toBe(1);
		expect(JSON.parse(h.posts()[0]?.body ?? "").version).toBe("v0.4.1");
	});

	test("the bump confirm looks right", async () => {
		await setup(only(withBump()).f, { services: ["ninja-admin"] });
		await openBump();
		await shot("ship-releases-bump-confirm", 1100);
	});

	test("an open bump with passing checks looks right", async () => {
		await setup(
			only(
				withBump({
					can_ask: false,
					refusal: "bump_open",
					latest: BUMP_LATEST({ checks: "passing", head_changed: true }),
				}),
			).f,
			{ services: ["ninja-admin"] },
		);
		expect(bumpLatest()).toContain(BUMP_STATE_TEXT.get("open"));
		await shot("ship-releases-bump-open", 1000);
	});

	// ---- the stable release and the alpha build, apart ----

	const stableText = () => release()?.textContent?.trim();
	const choose = (kind: string) =>
		card()
			?.querySelector<HTMLInputElement>(`[data-choice=${kind}] input`)
			?.click();
	const anyConfirms = () => card()?.querySelectorAll("[data-confirm]").length;
	const bumpOffers = () => card()?.querySelector("[data-bump-offers]") ?? null;
	const releasePosts = (h: ReturnType<typeof hub>) =>
		h.posts().length + h.alphaPosts().length + h.bumpPosts().length;

	test("the stable and alpha buttons are in different ruled sections, never in one row", async () => {
		await setup(only(withBump()).f, { services: ["ninja-admin"] });
		expect(part("stable")?.contains(release() as Node)).toBe(true);
		expect(part("alpha")?.contains(alphaBtn() as Node)).toBe(true);
		expect(part("bump")?.contains(bumpBtn() as Node)).toBe(true);
		expect(part("stable")?.contains(alphaBtn() as Node)).toBe(false);
		expect(
			["stable", "alpha", "bump"].map((n) => txt(part(n)?.querySelector("h3"))),
		).toEqual(["Stable release", "Alpha build", "Version bump"]);
		for (const n of ["stable", "alpha", "bump"]) {
			const style = getComputedStyle(part(n) as HTMLElement);
			expect(style.borderTopStyle).toBe("solid");
			expect(Number.parseFloat(style.borderTopWidth)).toBeGreaterThan(0);
		}
		for (const width of [960, 600]) {
			await page.viewport(width, 1200);
			const stable = (release() as HTMLElement).getBoundingClientRect();
			const alpha = (alphaBtn() as HTMLElement).getBoundingClientRect();
			expect(stable.height).toBeGreaterThan(0);
			expect(alpha.top).toBeGreaterThan(stable.bottom);
		}
	});

	test("the stable button names the version the choice stands for", async () => {
		const results = ["v0.4.1", "v0.5.0", "v0.6.0", "v1.0.0"].map((version) => ({
			version,
			outcome: "allowed",
			file_matches: true,
		}));
		const h = only(
			pv("ninja-admin", {
				proposals: {
					patch: "v0.4.1",
					minor: "v0.5.0",
					major: "v1.0.0",
					file: "v0.6.0",
				},
				results,
			}),
		);
		await setup(h.f, { services: ["ninja-admin"] });
		expect(stableText()).toBe("Publish stable v0.4.1");
		choose("minor");
		await expect.poll(stableText).toBe("Publish stable v0.5.0");
		choose("file");
		await expect.poll(stableText).toBe("Publish stable v0.6.0");
		choose("patch");
		await expect.poll(stableText).toBe("Publish stable v0.4.1");
	});

	test("the stable confirmation names and sends the attempt's version and commit", async () => {
		const results = ["v0.4.1", "v0.5.0"].map((version) => ({
			version,
			outcome: "allowed",
			file_matches: true,
		}));
		const h = hub(
			{
				"ninja-admin": [
					ok(pv("ninja-admin", { results })),
					ok(pv("ninja-admin", { results, commit: OTHER })),
				],
			},
			[TAGGED()],
		);
		await setup(h.f, { services: ["ninja-admin"] });
		choose("minor");
		await expect.poll(stableText).toBe("Publish stable v0.5.0");
		await openConfirm();
		choose("patch");
		button(card(), "Refresh")?.click();
		await expect
			.poll(() => txt(card()?.querySelector("[data-head]")))
			.toContain(OTHER);
		expect(stableText()).toBe("Publish stable v0.4.1");
		expect(txt(stableConfirm())).toContain(
			`Publish stable v0.5.0 of ninja-admin at commit ${COMMIT}?`,
		);
		expect(button(stableConfirm(), "Publish stable v0.5.0")).toBeDefined();
		confirmStable();
		await expect.poll(() => h.posts().length).toBe(1);
		const sent = JSON.parse(h.posts()[0]?.body ?? "");
		expect(sent.version).toBe("v0.5.0");
		expect(sent.commit).toBe(COMMIT);
	});

	test("the not-an-alpha line shows only when the service can publish alphas", async () => {
		const { prerelease: _p, ...bare } = pv("ninja-admin");
		const cases: [unknown, boolean][] = [
			[pv("ninja-admin"), true],
			[
				pv("ninja-admin", {
					prerelease: PRE({ configured: false, outcome: "no_prerelease" }),
				}),
				false,
			],
			[bare, false],
		];
		for (const [preview, shown] of cases) {
			await setup(only(preview).f, { services: ["ninja-admin"] });
			await openConfirm();
			expect(txt(stableConfirm()).includes(NOT_ALPHA_TEXT)).toBe(shown);
			expect(txt(stableConfirm())).toContain("This makes a signed tag");
			reset();
		}
	});

	test("Publish alpha opens only the alpha confirmation and POSTs only the prerelease", async () => {
		const h = hub(
			{ "ninja-admin": [ok(withBump())] },
			[],
			[{ status: 202, body: { run_id: 5 } }],
		);
		await setup(h.f, { services: ["ninja-admin"] });
		await openAlpha();
		expect(anyConfirms()).toBe(1);
		expect(part("alpha")?.contains(alphaConfirm())).toBe(true);
		expect(stableConfirm()).toBeNull();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toContain("Alpha requested");
		expect(h.alphaPosts()).toHaveLength(1);
		expect(h.posts()).toHaveLength(0);
		expect(h.bumpPosts()).toHaveLength(0);
	});

	test("opening one confirmation closes another that is only a panel", async () => {
		const h = only(withBump());
		await setup(h.f, { services: ["ninja-admin"] });
		const bumpInChoose = async () => {
			bumpBtn()?.click();
			await expect.poll(bumpOffers).not.toBeNull();
		};
		const openers = {
			stable: openConfirm,
			alpha: openAlpha,
			choose: bumpInChoose,
			panel: () => openBump(),
		};
		const shown = () => [
			...(stableConfirm() === null ? [] : ["stable"]),
			...(alphaConfirm() === null ? [] : ["alpha"]),
			...(bumpOffers() === null ? [] : ["choose"]),
			...(bumpConfirm() === null ? [] : ["panel"]),
		];
		const pairs: (keyof typeof openers)[][] = [
			["stable", "alpha"],
			["stable", "choose"],
			["stable", "panel"],
			["alpha", "stable"],
			["alpha", "choose"],
			["alpha", "panel"],
			["choose", "stable"],
			["choose", "alpha"],
			["panel", "stable"],
			["panel", "alpha"],
		];
		for (const [first, second] of pairs as [
			keyof typeof openers,
			keyof typeof openers,
		][]) {
			await openers[first]();
			expect(shown()).toEqual([first]);
			await openers[second]();
			await expect.poll(shown).toEqual([second]);
			expect(releasePosts(h)).toBe(0);
			// Close what is left, so the next pair starts clean.
			const open =
				stableConfirm() ?? alphaConfirm() ?? bumpConfirm() ?? bumpOffers();
			button(open, "Cancel")?.click();
			await expect.poll(shown).toEqual([]);
		}
	});

	test("opening another confirmation leaves a sending alpha alone", async () => {
		let answer: () => void = () => {};
		const gate = new Promise<void>((r) => {
			answer = r;
		});
		const h = hub(
			{ "ninja-admin": [ok(pv("ninja-admin"))] },
			[],
			[
				async () => {
					await gate;
					return { status: 202, body: { run_id: 5 } };
				},
			],
		);
		await setup(h.f, { services: ["ninja-admin"] });
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect.poll(alphaAttempt).toContain("sending");
		await openConfirm();
		expect(alphaAttempt()).toContain("sending");
		expect(part("alpha")?.querySelector("[data-alpha-attempt]")).not.toBeNull();
		answer();
		await expect.poll(alphaAttempt).toContain("Alpha requested");
		expect(h.alphaPosts()).toHaveLength(1);
		expect(h.posts()).toHaveLength(0);
	});

	test("opening the alpha leaves a stable attempt with no answer, or ended, alone", async () => {
		const cases: [Reply, string][] = [
			["network", "No answer from the hub"],
			[{ status: 409, body: { error: "something_new" } }, "something_new"],
		];
		for (const [reply, text] of cases) {
			const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [reply]);
			await setup(h.f, { services: ["ninja-admin"] });
			await confirmRelease();
			await expect.poll(attempt).toContain(text);
			await openAlpha();
			expect(attempt()).toContain(text);
			expect(part("stable")?.querySelector("[data-attempt]")).not.toBeNull();
			expect(h.posts()).toHaveLength(1);
			expect(h.alphaPosts()).toHaveLength(0);
			reset();
		}
	});

	test("each confirmation and latest request is inside its own section", async () => {
		const h = only(
			withBump(
				{},
				{
					latest_request: lastRequest("tagged"),
					prerelease: PRE({ latest_request: PRE_REQ("failed") }),
				},
			),
		);
		await setup(h.f, { services: ["ninja-admin"] });
		for (const sel of ["[data-latest-request]", "[data-notes-state]"]) {
			expect(part("stable")?.querySelector(sel)).not.toBeNull();
		}
		for (const sel of ["[data-alpha]", "[data-alpha-request]"]) {
			expect(part("alpha")?.querySelector(sel)).not.toBeNull();
		}
		await openConfirm();
		expect(part("stable")?.contains(stableConfirm())).toBe(true);
		await openAlpha();
		expect(part("alpha")?.contains(alphaConfirm())).toBe(true);
		await openBump();
		expect(part("bump")?.contains(bumpConfirm())).toBe(true);
	});

	test("without a signing key the alpha confirmation still opens", async () => {
		await setup(only(pv("ninja-admin", { signing_set: false })).f, {
			services: ["ninja-admin"],
		});
		expect(txt(part("stable")?.querySelector("[data-signing]"))).toBe(
			SIGNING_NOT_SET_TEXT,
		);
		expect(part("stable")?.querySelector("button")).toBeNull();
		await openAlpha();
		expect(part("alpha")?.contains(alphaConfirm())).toBe(true);
	});

	// ---- the Release and deploy page: the list, the detail and the switching ----

	const notesValue = () =>
		card()?.querySelector<HTMLTextAreaElement>("textarea")?.value;
	const minorRadio = () =>
		card("kage-recorder")?.querySelector<HTMLInputElement>(
			"[data-choice=minor] input",
		);
	const entryOf = (s: string) =>
		document.querySelector(`[data-ship-entry="${s}"]`);
	const entryText = (s: string, part: string) =>
		txt(entryOf(s)?.querySelector(`[data-entry-${part}]`));
	const detailName = () => txt(document.querySelector("[data-detail-name]"));

	async function go(service: string) {
		location.hash = `#/ship/${service}`;
		await expect.poll(detailName).toBe(service);
	}

	const offerBody = (extra: Record<string, unknown> = {}) => ({
		latest_release: { tag: "v0.4.1", staging_smoke: "success" },
		staging: { version: "v0.4.0", sha: COMMIT, smoke: "success" },
		production: { version: "v0.4.0", sha: COMMIT },
		offers: [
			{ environment: "staging", version: "v0.4.1", refusal: null },
			{ environment: "prod", version: "v0.4.1", refusal: null },
		],
		...extra,
	});

	const runOf = (service: string, state: string) =>
		item(
			"runs",
			`run/${service}/prod`,
			{
				service,
				env: "prod",
				version: "v0.4.1",
				state,
				run_id: 7,
				run_url: `https://github.com/o/${service}/actions/runs/7`,
				request_id: "request-id-0000000099",
			},
			{ topic: "deploys", fetched_at_ms: T },
		);

	const envBlock = (service: string, env: string) =>
		document.querySelector(
			`[data-environments="${service}"] [data-offer="${env}"]`,
		);

	function deployHub(replies: Reply[], base: ReturnType<typeof hub>) {
		let n = 0;
		const sent: { path: string; body: string }[] = [];
		const f = async (path: string, init: RequestInit = {}) => {
			if (path !== "/api/deploys") return base.f(path, init);
			sent.push({ path, body: String(init.body ?? "") });
			let r: Reply = replies[Math.min(n++, replies.length - 1)] ?? {
				status: 500,
			};
			while (typeof r === "function") r = await r();
			if (r === "network") throw new TypeError("down");
			return new Response(
				r.body === undefined ? null : JSON.stringify(r.body),
				{
					status: r.status,
				},
			);
		};
		return { f, deploys: () => sent };
	}

	const holdOpen = () => {
		let release: (r: Reply) => void = () => {};
		const gate = new Promise<Reply>((res) => {
			release = res;
		});
		return { reply: (async () => gate) as Reply, release };
	};

	test("the list shows the board's services in its order, with every status line", async () => {
		const NONE_READY = pv("svc-none", { signing_set: false, prerelease: null });
		const h = hub({
			"svc-alpha": [ok(pv("svc-alpha", { signing_set: false }))],
			"svc-bump": [
				ok(
					pv("svc-bump", {
						signing_set: false,
						prerelease: null,
						bump: BUMP({ latest: BUMP_LATEST() }),
					}),
				),
			],
			"svc-error": [{ status: 500 }],
			"svc-hidden": [NO_RELEASE],
			"svc-none": [ok(NONE_READY)],
			"svc-ready": [ok(pv("svc-ready"))],
		});
		await setup(h.f, {
			service: "",
			ready: false,
			items: [
				board("svc-ready", {
					staging: { version: "v0.4.0", sha: COMMIT, smoke: null },
					behind: true,
					production: { version: "v0.3.0", sha: COMMIT },
				}),
				board("svc-none", { contract_version: "0.1.9", mismatch: true }),
				board("svc-alpha"),
				board("svc-bump"),
				board("svc-hidden"),
				board("svc-error"),
				runOf("svc-ready", "queued"),
			],
		});
		await expect
			.poll(() => entryText("svc-error", "status"))
			.not.toBe("Loading…");
		await expect
			.poll(() =>
				[...document.querySelectorAll("[data-ship-entry]")].map((e) =>
					e.getAttribute("data-ship-entry"),
				),
			)
			.toEqual([
				"svc-alpha",
				"svc-bump",
				"svc-error",
				"svc-hidden",
				"svc-none",
				"svc-ready",
			]);
		const status = (s: string) => entryText(s, "status");
		await expect.poll(() => status("svc-ready")).toBe("v0.4.1 can be released");
		expect(status("svc-bump")).toBe("Bump pull request open: 0.4.2");
		expect(status("svc-alpha")).toBe("Newest alpha: v0.4.1-alpha.2");
		expect(status("svc-none")).toBe("No release ready.");
		expect(status("svc-hidden")).toBe("Not released from the panel.");
		expect(status("svc-error")).toBe("No answer from the hub.");
		expect(entryText("svc-ready", "versions")).toBe(
			"Staging v0.4.0, production v0.3.0",
		);
		expect(entryText("svc-alpha", "versions")).toBe("Staging —, production —");
		expect(entryText("svc-ready", "marks")).toBe("behind");
		expect(
			entryOf("svc-ready")?.querySelector("[data-entry-marks]")?.className,
		).toContain("text-warn");
		expect(entryText("svc-none", "marks")).toBe("mismatch (reports 0.1.9)");
		expect(
			entryOf("svc-none")?.querySelector("[data-entry-marks]")?.className,
		).toContain("text-loss");
		expect(
			entryOf("svc-alpha")?.querySelector("[data-entry-marks]"),
		).toBeNull();
		expect(entryText("svc-ready", "deploying")).toBe("deploying");
		expect(
			entryOf("svc-none")?.querySelector("[data-entry-deploying]"),
		).toBeNull();
		for (const e of document.querySelectorAll("[data-ship-entry]")) {
			expect(e.getAttribute("href")).toBe(
				`#/ship/${e.getAttribute("data-ship-entry")}`,
			);
		}
		expect(document.querySelector("nav")?.getAttribute("aria-label")).toBe(
			"Services",
		);
		expect(document.querySelectorAll("[style]").length).toBe(0);
		expect(document.querySelectorAll("form").length).toBe(0);
		await shot("ship-list", 900);
	});

	test("with no service in the address the first service is chosen", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h.f, { service: "", ready: false });
		await expect.poll(detailName).toBe("kage-recorder");
		expect(entryOf("kage-recorder")?.getAttribute("aria-current")).toBe("true");
		expect(entryOf("ninja-admin")?.getAttribute("aria-current")).toBeNull();
	});

	test("an unknown service shows its text and the list stays usable", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h.f, { service: "nope", ready: false });
		await expect
			.poll(() => txt(document.querySelector("[data-no-service]")))
			.toBe("No service with this name.");
		expect(document.querySelector("[data-release]")).toBeNull();
		(entryOf("ninja-admin") as HTMLAnchorElement).click();
		await expect.poll(detailName).toBe("ninja-admin");
		expect(document.querySelector("[data-no-service]")).toBeNull();
		expect(location.hash).toBe("#/ship/ninja-admin");
		expect(entryOf("ninja-admin")?.getAttribute("aria-current")).toBe("true");
	});

	test("before the board has rows the page says it is connecting, not that the service is unknown", async () => {
		const src = new FakeSource();
		const stream = connectStream("/x", () => src);
		location.hash = "#/ship/nope";
		const comp = mount(ReleaseDeploy, {
			target: document.body,
			props: { stream, fetcher: hub({}).f, credentials: fakeCreds().c },
		});
		cleanup = () => {
			unmount(comp);
			stream.close();
		};
		expect(txt(document.body)).toContain("Connecting to the hub…");
		expect(document.querySelector("[data-no-service]")).toBeNull();
	});

	test("a service with no release rules says so in place of the panel, and one with no environments says so", async () => {
		const h = hub({
			"ninja-admin": [ok(pv("ninja-admin"))],
			"kage-recorder": [NO_RELEASE],
		});
		await setup(h.f, {
			service: "kage-recorder",
			ready: false,
			items: [board("ninja-admin", offerBody()), board("kage-recorder")],
		});
		await expect
			.poll(() => txt(document.querySelector("[data-not-released]")))
			.toBe("Not released from the panel.");
		expect(document.querySelector("[data-release]")).toBeNull();
		expect(txt(document.querySelector("[data-no-environments]"))).toBe(
			"No environments: this service is released only.",
		);
		expect(document.querySelector("[data-hidden]")).toBeNull();
		await go("ninja-admin");
		await expect
			.poll(() => document.querySelector("[data-head]"))
			.not.toBeNull();
		expect(document.querySelector("[data-not-released]")).toBeNull();
		expect(document.querySelector("[data-no-environments]")).toBeNull();
		expect(txt(envBlock("ninja-admin", "prod"))).toContain(
			"Deploy to production",
		);
	});

	test("a stable release in flight survives a switch of service: same id, one post, no extra read", async () => {
		const g = holdOpen();
		const h = hub(
			{
				"ninja-admin": [ok(pv("ninja-admin"))],
				"kage-recorder": [ok(pv("kage-recorder"))],
			},
			[g.reply],
		);
		const ids = makeIds();
		await setup(h.f, { newId: ids.newId });
		await expect.poll(() => h.gets("kage-recorder")).toBe(1);
		type("Notes that stay.");
		await confirmRelease();
		await expect.poll(attempt).toBe("v0.4.1: sending…");
		const gets = h.gets();
		await go("kage-recorder");
		await expect.poll(() => card("kage-recorder")).not.toBeNull();
		expect(card("ninja-admin")).toBeNull();
		minorRadio()?.click();
		await go("ninja-admin");
		expect(attempt()).toBe("v0.4.1: sending…");
		expect(notesValue()).toBe("Notes that stay.");
		g.release(TAGGED());
		await expect.poll(attempt).toContain("tag created on GitHub");
		await go("kage-recorder");
		expect(minorRadio()?.checked).toBe(true);
		expect(ids.used.length).toBe(1);
		expect(h.posts().length).toBe(1);
		expect(h.gets()).toBeGreaterThanOrEqual(gets);
		// One read at the start and one after the tag, none for a switch.
		expect(h.gets("ninja-admin")).toBe(2);
		expect(h.gets("kage-recorder")).toBe(1);
	});

	test("an open confirm and its typed notes survive a switch and back", async () => {
		const h = hub({
			"ninja-admin": [ok(pv("ninja-admin"))],
			"kage-recorder": [ok(pv("kage-recorder"))],
		});
		const ids = makeIds();
		await setup(h.f, { newId: ids.newId });
		await expect.poll(() => h.gets("kage-recorder")).toBe(1);
		type("Typed once.");
		await openConfirm();
		await go("kage-recorder");
		expect(confirmEl()).toBeNull();
		await go("ninja-admin");
		expect(confirmEl()).not.toBeNull();
		expect(ids.used.length).toBe(0);
		expect(h.posts().length).toBe(0);
	});

	test("an alpha follow keeps its request id across a switch", async () => {
		const h = hub(
			{
				"ninja-admin": [ok(pv("ninja-admin"))],
				"kage-recorder": [ok(pv("kage-recorder"))],
			},
			[],
			[{ status: 202, body: { run_id: 777 } }],
		);
		const ids = makeIds();
		await setup(h.f, { newId: ids.newId });
		await expect.poll(() => h.gets("kage-recorder")).toBe(1);
		await openAlpha();
		button(alphaConfirm(), "Publish alpha")?.click();
		await expect
			.poll(alphaAttempt)
			.toContain("Alpha requested. The page is following the run.");
		const gets = h.gets();
		await go("kage-recorder");
		await go("ninja-admin");
		expect(alphaAttempt()).toContain(
			"Alpha requested. The page is following the run.",
		);
		expect(ids.used.length).toBe(1);
		expect(h.alphaPosts().length).toBe(1);
		expect(h.gets()).toBeGreaterThanOrEqual(gets);
		expect(h.gets("ninja-admin")).toBe(2);
		expect(h.gets("kage-recorder")).toBe(1);
	});

	test("the alpha follow keeps reading while another service is chosen", async () => {
		const running = ok(
			pv("ninja-admin", {
				prerelease: PRE({ latest_request: PRE_REQ("running") }),
			}),
		);
		const h = hub(
			{
				"ninja-admin": [running],
				"kage-recorder": [ok(pv("kage-recorder"))],
			},
			[],
			[{ status: 202, body: { run_id: 777 } }],
		);
		const ids = makeIds();
		await setup(h.f, { newId: ids.newId, alphaFollowMs: 40 });
		await expect.poll(() => h.gets("kage-recorder")).toBe(1);
		await go("kage-recorder");
		const before = h.gets("ninja-admin");
		await expect.poll(() => h.gets("ninja-admin")).toBeGreaterThan(before + 1);
		expect(h.gets("kage-recorder")).toBe(1);
		expect(ids.used.length).toBe(0);
	});

	test("a bump follow keeps its request id across a switch", async () => {
		const h = hub(
			{
				"ninja-admin": [ok(withBump())],
				"kage-recorder": [ok(pv("kage-recorder"))],
			},
			[],
			[],
			[BUMPED()],
		);
		const ids = makeIds();
		await setup(h.f, { newId: ids.newId });
		await expect.poll(() => h.gets("kage-recorder")).toBe(1);
		await openBump("patch");
		button(bumpConfirm(), "Open pull request")?.click();
		await expect.poll(bumpAttempt).toContain("Pull request #12 opened.");
		await go("kage-recorder");
		await go("ninja-admin");
		expect(bumpAttempt()).toContain("Pull request #12 opened.");
		expect(ids.used.length).toBe(1);
		expect(h.bumpPosts().length).toBe(1);
		expect(h.gets("kage-recorder")).toBe(1);
	});

	test("a bump choice that is open survives a switch", async () => {
		const h = hub({
			"ninja-admin": [ok(withBump())],
			"kage-recorder": [ok(pv("kage-recorder"))],
		});
		await setup(h.f);
		await expect.poll(() => h.gets("kage-recorder")).toBe(1);
		bumpBtn()?.click();
		await expect
			.poll(() => card()?.querySelector("[data-bump-offers]"))
			.not.toBeNull();
		await go("kage-recorder");
		await go("ninja-admin");
		expect(card()?.querySelector("[data-bump-offers]")).not.toBeNull();
	});

	test("a deploy in flight, its rollback pick and its break-glass reason survive a switch", async () => {
		const g = holdOpen();
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		const ids = makeIds();
		const dh = deployHub([g.reply], h);
		await setup(dh.f, {
			newId: ids.newId,
			items: [
				board(
					"ninja-admin",
					offerBody({
						offers: [
							{ environment: "staging", version: "v0.4.1", refusal: null },
							{
								environment: "prod",
								version: "v0.4.1",
								refusal: "not_passed_staging",
							},
						],
						rollback: [
							{
								environment: "prod",
								versions: [
									{ version: "v0.3.0", refusal: null },
									{ version: "v0.2.0", refusal: null },
								],
							},
						],
					}),
				),
				board("kage-recorder"),
			],
		});
		const sel = () =>
			envBlock("ninja-admin", "prod")?.querySelector(
				"select",
			) as HTMLSelectElement;
		sel().value = "v0.2.0";
		sel().dispatchEvent(new Event("change", { bubbles: true }));
		button(envBlock("ninja-admin", "prod"), "Break-glass…")?.click();
		await expect
			.poll(() =>
				envBlock("ninja-admin", "prod")?.querySelector("[data-confirm]"),
			)
			.not.toBeNull();
		const input = () =>
			envBlock("ninja-admin", "prod")?.querySelector(
				"input",
			) as HTMLInputElement;
		input().value = "Incident 1234: fix needed";
		input().dispatchEvent(new Event("input", { bubbles: true }));
		await go("kage-recorder");
		await go("ninja-admin");
		expect(input().value).toBe("Incident 1234: fix needed");
		button(
			envBlock("ninja-admin", "prod")?.querySelector("[data-confirm]") ?? null,
			"Deploy with break-glass",
		)?.click();
		await expect.poll(() => dh.deploys().length).toBe(1);
		await go("kage-recorder");
		await go("ninja-admin");
		expect(
			txt(envBlock("ninja-admin", "prod")?.querySelector("[data-attempt]")),
		).toBe("v0.4.1: sending…");
		expect(sel().value).toBe("v0.2.0");
		g.release({
			status: 202,
			body: {
				request_id: "x",
				run_id: 7,
				run_url: "https://github.com/o/ninja-admin/actions/runs/7",
			},
		});
		await expect
			.poll(() =>
				txt(envBlock("ninja-admin", "prod")?.querySelector("[data-attempt]")),
			)
			.toContain("Queued");
		expect(ids.used.length).toBe(1);
		expect(dh.deploys().length).toBe(1);
		expect(h.gets("ninja-admin")).toBe(1);
	});

	test("a step-up in progress finishes into its own service after a switch", async () => {
		let release: () => void = () => {};
		const held = new Promise<void>((res) => {
			release = res;
		});
		const k = fakeCreds();
		const creds = {
			create: k.c.create,
			get: async (o?: unknown) => {
				await held;
				return (
					k.c as unknown as { get: (o?: unknown) => Promise<unknown> }
				).get(o);
			},
		} as unknown as CredentialsLike;
		const h = hub(
			{
				"ninja-admin": [ok(pv("ninja-admin"))],
				"kage-recorder": [ok(pv("kage-recorder"))],
			},
			[STEP, TAGGED()],
		);
		const ids = makeIds();
		await setup(h.f, { newId: ids.newId, credentials: creds });
		await expect.poll(() => h.gets("kage-recorder")).toBe(1);
		type("Kept.");
		await confirmRelease();
		await expect.poll(() => h.posts().length).toBe(1);
		await go("kage-recorder");
		await go("ninja-admin");
		expect(attempt()).toBe("v0.4.1: sending…");
		await go("kage-recorder");
		release();
		await expect.poll(() => h.posts().length).toBe(2);
		await go("ninja-admin");
		await expect.poll(attempt).toContain("tag created on GitHub");
		expect(ids.used.length).toBe(1);
		expect(h.posts()[0].body).toBe(h.posts()[1].body);
		expect(txt(card("kage-recorder"))).toBe("");
	});

	test("the narrow layout puts the list above the detail", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h.f);
		await page.viewport(600, 900);
		await document.fonts.ready;
		const nav = document.querySelector(
			"nav[aria-label=Services]",
		) as HTMLElement;
		const detail = document.querySelector("[data-ship-detail]") as HTMLElement;
		expect(detail.getBoundingClientRect().top).toBeGreaterThanOrEqual(
			nav.getBoundingClientRect().bottom,
		);
		await shot("ship-narrow", 1500, 600);
	});

	test("at 960 px the list and the detail sit side by side", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h.f);
		await page.viewport(960, 700);
		const nav = document.querySelector(
			"nav[aria-label=Services]",
		) as HTMLElement;
		const detail = document.querySelector("[data-ship-detail]") as HTMLElement;
		expect(detail.getBoundingClientRect().left).toBeGreaterThanOrEqual(
			nav.getBoundingClientRect().right,
		);
		expect(nav.getBoundingClientRect().width).toBeLessThanOrEqual(224);
	});

	// ---- the whole app: the old addresses, and leaving and coming back ----

	async function mountApp(
		h: ReturnType<typeof hub>,
		hash: string,
		items: unknown[],
	) {
		await document.fonts.ready;
		let src: FakeSource | undefined;
		location.hash = hash;
		const ids = makeIds();
		const f = async (path: string, init?: RequestInit) =>
			path === "/api/session"
				? new Response(JSON.stringify({}), { status: 200 })
				: h.f(path, init);
		const comp = mount(App, {
			target: document.body,
			props: {
				fetcher: f,
				credentials: fakeCreds().c,
				open: () => {
					src = new FakeSource();
					return src;
				},
			},
		});
		cleanup = () => unmount(comp);
		await expect.poll(() => src).toBeDefined();
		src?.emit("open", "");
		src?.emit("snapshot", { items });
		return { src, ids };
	}

	test("#/deploys and #/releases open Release and deploy, with its title", async () => {
		for (const hash of ["#/deploys", "#/releases", "#/ship"]) {
			const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
			await mountApp(h, hash, [board("ninja-admin")]);
			await expect
				.poll(() => document.querySelector("[data-ship-entry]"))
				.not.toBeNull();
			expect(document.title).toBe("Release and deploy · ninja-admin");
			expect(
				document.querySelector("[data-ship]")?.closest(".hidden"),
			).toBeNull();
			cleanup?.();
			cleanup = undefined;
			document.body.innerHTML = "";
		}
	});

	test("a service address, then another section, then back keeps the attempt and reads nothing", async () => {
		const g = holdOpen();
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] }, [g.reply]);
		const ids = makeIds();
		location.hash = "#/ship/ninja-admin";
		let src: FakeSource | undefined;
		const f = async (path: string, init?: RequestInit) =>
			path === "/api/session"
				? new Response(JSON.stringify({}), { status: 200 })
				: h.f(path, init);
		const comp = mount(App, {
			target: document.body,
			props: {
				fetcher: f,
				credentials: fakeCreds().c,
				open: () => {
					src = new FakeSource();
					return src;
				},
			},
		});
		cleanup = () => unmount(comp);
		await expect.poll(() => src).toBeDefined();
		src?.emit("open", "");
		src?.emit("snapshot", { items: [board("ninja-admin")] });
		await expect
			.poll(() => document.querySelector("[data-head]"))
			.not.toBeNull();
		void ids;
		type("Kept notes.");
		await confirmRelease();
		await expect.poll(attempt).toBe("v0.4.1: sending…");
		const gets = h.gets();
		location.hash = "#/repositories";
		await expect.poll(() => document.title).toBe("Repositories · ninja-admin");
		expect(
			document.querySelector("[data-ship]")?.closest(".hidden"),
		).not.toBeNull();
		location.hash = "#/ship/ninja-admin";
		await expect
			.poll(() => document.title)
			.toBe("Release and deploy · ninja-admin");
		expect(
			document.querySelector("[data-ship]")?.closest(".hidden"),
		).toBeNull();
		expect(attempt()).toBe("v0.4.1: sending…");
		expect(notesValue()).toBe("Kept notes.");
		expect(h.gets()).toBe(gets);
		expect(h.posts().length).toBe(1);
		g.release(TAGGED());
		await expect.poll(attempt).toContain("tag created on GitHub");
		expect(h.posts().length).toBe(1);
	});

	// ---- following a release (P3-04) ----

	const FOLLOW = (stages: [string, string, Record<string, unknown>?][]) => ({
		tag: "v0.4.1",
		commit: COMMIT,
		stages: stages.map(([name, state, extra]) => ({ name, state, ...extra })),
	});
	const RUN_URL = "https://github.com/o/ninja-admin/actions/runs/9005";
	const RUNNING = FOLLOW([
		["build", "running"],
		["published", "not_found_yet"],
		["production", "unknown"],
	]);
	const READY = FOLLOW([
		["build", "success"],
		[
			"published",
			"published",
			{ files: ["a.tar.gz", "b.tar.gz", "SHA256SUMS"] },
		],
		["staging", "live", { version: "v0.4.1" }],
		["smoke", "passed"],
		["production", "ready", { version: "v0.4.1" }],
	]);
	const withFollow = (f: unknown) => ok(pv("ninja-admin", { follow: f }));
	const followBoard = () =>
		board("ninja-admin", {
			latest_release: { tag: "v0.4.1", staging_smoke: "success" },
			offers: [{ environment: "prod", version: "v0.4.1", refusal: null }],
		});
	const followList = () => card()?.querySelector("[data-follow]");
	const previewReads = (h: ReturnType<typeof hub>) =>
		h.paths().filter((p) => p.startsWith("/api/releases?service="));

	test("the follow shows each stage as a fixed line, in the hub's order", async () => {
		const h = hub({ "ninja-admin": [withFollow(READY)] });
		await setup(h.f, { items: [followBoard()] });
		await expect.poll(followList).not.toBeNull();
		expect(
			[...(followList()?.querySelectorAll("li") ?? [])].map((li) => txt(li)),
		).toEqual([
			"Build: success",
			"Published: 3 files",
			"Staging: v0.4.1 live",
			"Smoke: passed",
			"Production: ready to deploy",
		]);
	});

	test("no follow is shown when the hub sends none", async () => {
		const h = hub({ "ninja-admin": [ok(pv("ninja-admin"))] });
		await setup(h.f, { items: [followBoard()] });
		expect(followList()).toBeNull();
	});

	test("the follow is read again at the alpha pace until nothing is live, and never fresh", async () => {
		const h = hub({
			"ninja-admin": [
				withFollow(RUNNING),
				withFollow(RUNNING),
				withFollow(READY),
			],
		});
		await setup(h.f, { items: [followBoard()], alphaFollowMs: 5 });
		await expect.poll(() => h.gets("ninja-admin")).toBe(3);
		await expect
			.poll(() => txt(followList()?.querySelector("li")))
			.toBe("Build: success");
		await wait(60);
		expect(h.gets("ninja-admin")).toBe(3);
		expect(previewReads(h).every((p) => !p.includes("fresh"))).toBe(true);
	});

	test("a follow at the default pace does not re-read soon", async () => {
		const h = hub({ "ninja-admin": [withFollow(RUNNING)] });
		await setup(h.f, { items: [followBoard()] });
		await wait(80);
		expect(h.gets("ninja-admin")).toBe(1);
	});

	test("the follow asks for Refresh after 45 re-reads, and Refresh starts it again", async () => {
		const h = hub({ "ninja-admin": [withFollow(RUNNING)] });
		await setup(h.f, { items: [followBoard()], alphaFollowMs: 2 });
		await expect
			.poll(() => card()?.querySelector("[data-follow-waiting]"), {
				timeout: 5000,
			})
			.not.toBeNull();
		expect(txt(card()?.querySelector("[data-follow-waiting]"))).toContain(
			"Press Refresh",
		);
		expect(h.gets("ninja-admin")).toBe(46);
		await wait(60);
		expect(h.gets("ninja-admin")).toBe(46);
		button(card(), "Refresh")?.click();
		await expect.poll(() => h.gets("ninja-admin")).toBeGreaterThan(47);
	});

	test("the follow keeps reading while production waits for the board", async () => {
		const lagging = FOLLOW([
			["build", "success"],
			["published", "published", { files: ["a"] }],
			["production", "waiting"],
		]);
		const h = hub({
			"ninja-admin": [
				withFollow(lagging),
				withFollow(lagging),
				withFollow(READY),
			],
		});
		await setup(h.f, { items: [followBoard()], alphaFollowMs: 5 });
		await expect.poll(() => h.gets("ninja-admin")).toBe(3);
		await expect
			.poll(() => txt(followList()?.querySelector("li:last-child")))
			.toBe("Production: ready to deploy");
		await wait(60);
		expect(h.gets("ninja-admin")).toBe(3);
	});

	test("a stage that is final or failed does not keep the follow reading", async () => {
		const failed = FOLLOW([
			["build", "failed", { run_url: RUN_URL }],
			["published", "skipped"],
			["production", "skipped"],
		]);
		const h = hub({ "ninja-admin": [withFollow(failed)] });
		await setup(h.f, { items: [followBoard()], alphaFollowMs: 5 });
		await wait(60);
		expect(h.gets("ninja-admin")).toBe(1);
	});

	test("Production: ready to deploy moves focus to the prod Deploy button", async () => {
		const h = hub({ "ninja-admin": [withFollow(READY)] });
		await setup(h.f, { items: [followBoard()] });
		await expect.poll(followList).not.toBeNull();
		const go = card()?.querySelector("[data-follow-deploy]") as HTMLElement;
		expect(txt(go)).toBe("Production: ready to deploy");
		const target = document.getElementById("deploy-ninja-admin-prod");
		expect(target).not.toBeNull();
		go.click();
		expect(document.activeElement).toBe(target);
	});

	test("a failed stage shows its text and a link to the run, only when the link is the run's", async () => {
		const failed = (url: string | null) =>
			FOLLOW([
				["build", "failed", url === null ? {} : { run_url: url }],
				["published", "skipped"],
			]);
		const h = hub({ "ninja-admin": [withFollow(failed(RUN_URL))] });
		await setup(h.f, { items: [followBoard()] });
		await expect.poll(followList).not.toBeNull();
		const a = followList()?.querySelector("[data-follow-run]");
		expect(txt(a)).toBe("Open the run");
		expect(a?.getAttribute("href")).toBe(RUN_URL);
		expect(txt(followList()?.querySelector("li"))).toContain("Build failed");
		cleanup?.();
		cleanup = undefined;
		document.body.innerHTML = "";
		// A link to another repository, or none, is not shown.
		for (const url of [
			"https://evil.example/o/ninja-admin/actions/runs/1",
			"https://github.com/o/other/actions/runs/1",
			null,
		]) {
			const g = hub({ "ninja-admin": [withFollow(failed(url))] });
			await setup(g.f, { items: [followBoard()] });
			await expect.poll(followList).not.toBeNull();
			expect(followList()?.querySelector("[data-follow-run]")).toBeNull();
			(cleanup as (() => void) | undefined)?.();
			cleanup = undefined;
			document.body.innerHTML = "";
		}
	});

	test("a smoke failure reads as Smoke failed with its link, and a refusal is named", async () => {
		const f = FOLLOW([
			["build", "success"],
			["published", "published", { files: ["a"] }],
			["staging", "live", { version: "v0.4.1" }],
			["smoke", "failed", { run_url: RUN_URL }],
			["production", "refused", { refusal: "not_passed_staging" }],
		]);
		const h = hub({ "ninja-admin": [withFollow(f)] });
		await setup(h.f, { items: [followBoard()] });
		await expect.poll(followList).not.toBeNull();
		const lines = [...(followList()?.querySelectorAll("li") ?? [])].map((li) =>
			txt(li),
		);
		expect(lines[1]).toBe("Published: 1 file");
		expect(lines[3]).toBe("Smoke failed Open the run");
		expect(lines[4]).toContain("Production: not offered");
	});

	test("the build running looks right", async () => {
		const h = hub({ "ninja-admin": [withFollow(RUNNING)] });
		await setup(h.f, { items: [followBoard()] });
		await expect.poll(followList).not.toBeNull();
		await shot("ship-releases-follow-running", 1000);
	});

	test("the build failed with its link looks right", async () => {
		const failed = FOLLOW([
			["build", "failed", { run_url: RUN_URL }],
			["published", "skipped"],
			["production", "skipped"],
		]);
		const h = hub({ "ninja-admin": [withFollow(failed)] });
		await setup(h.f, { items: [followBoard()] });
		await expect.poll(followList).not.toBeNull();
		await shot("ship-releases-follow-failed", 1000);
	});

	test("staging live, smoke passed and production ready looks right", async () => {
		const h = hub({ "ninja-admin": [withFollow(READY)] });
		// The board's row agrees with the follow: staging is live at v0.4.1.
		const live = board("ninja-admin", {
			latest_release: { tag: "v0.4.1", staging_smoke: "success" },
			staging: { version: "v0.4.1", sha: COMMIT, smoke: "success" },
			offers: [{ environment: "prod", version: "v0.4.1", refusal: null }],
		});
		await setup(h.f, { items: [live] });
		await expect.poll(followList).not.toBeNull();
		await shot("ship-releases-follow-ready", 1000);
	});
});
