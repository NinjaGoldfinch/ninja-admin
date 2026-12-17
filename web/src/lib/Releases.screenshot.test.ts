import { mount, unmount } from "svelte";
import { afterEach, expect, test } from "vitest";
import { page } from "vitest/browser";
import "../styles";
import { FakeSource, item } from "./fakeSource";
import Releases from "./Releases.svelte";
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
	NOTES_REFUSED_TEXT,
	PRERELEASE_STATE_TEXT,
	PUBLISHED_AGAIN_TEXT,
	previewReasonText,
	REF_REFUSED_RULESET_TEXT,
	RELEASE_STEP_UP_TEXT,
	releaseReasonText,
	SIGNING_NOT_SET_TEXT,
} from "./releases";
import type { CredentialsLike } from "./signin";
import { connectStream } from "./stream";

const T = Date.UTC(2026, 11, 14, 9, 30);
const COMMIT = "0123456789abcdef0123456789abcdef01234567";
const OTHER = "fedcba9876543210fedcba9876543210fedcba98";

const board = (service: string) =>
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
		},
		{ topic: "deploys", fetched_at_ms: T },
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
			r = alphaPosts[Math.min(na++, alphaPosts.length - 1)] ?? { status: 500 };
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
		return new Response(r.body === undefined ? null : JSON.stringify(r.body), {
			status: r.status,
		});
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
	const comp = mount(Releases, {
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
		items: (opts.services ?? ["ninja-admin", "kage-recorder"]).map(board),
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
const release = () =>
	button(card(), "Release") as HTMLButtonElement | undefined;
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
	button(confirmEl(), "Release")?.click();
}

async function shot(name: string, height = 760) {
	// The whole card, with the button and what follows it.
	await page.viewport(960, height);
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
	await shot("releases-allowed");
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
	await shot("releases-refused");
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
						results: ALLOWED.map((r) => ({ ...r, outcome: "tag_exists" })),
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
	const a = card()?.querySelector("[data-attempt] a") as HTMLAnchorElement;
	expect(a.href).toBe("https://github.com/o/ninja-admin/releases/tag/v0.4.1");
	await shot("releases-tagged");
});

test("without a signing key the page says so and offers no release button", async () => {
	const h = hub({
		"ninja-admin": [ok(pv("ninja-admin", { signing_set: false }))],
	});
	await setup(h.f, { services: ["ninja-admin"] });
	expect(txt(card())).toContain(SIGNING_NOT_SET_TEXT);
	expect(txt(card())).toContain("Releases from the panel");
	expect(release()).toBeUndefined();
	expect(card()?.querySelector("input[type=radio]")).toBeNull();
});

test("a service with no release table is hidden and named in one line", async () => {
	const h = hub({
		"ninja-admin": [ok(pv("ninja-admin"))],
		"kage-recorder": [NO_RELEASE],
	});
	await setup(h.f);
	await expect.poll(() => card("kage-recorder")).toBeNull();
	await expect
		.poll(() => txt(document.querySelector("[data-hidden]")))
		.toBe("Not released from the panel: kage-recorder");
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
		`Release v0.4.1 of ninja-admin at commit ${COMMIT}?`,
	);
	expect(confirmEl()?.querySelector("[data-confirm-notes]")?.textContent).toBe(
		"line one\nline two",
	);
	button(confirmEl(), "Release")?.click();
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
		{ status: 502, body: { error: "tag_not_verified", reason: "unknown_key" } },
	]);
	await setup(h.f, { services: ["ninja-admin"] });
	await confirmRelease();
	await expect.poll(attempt).toContain("Signing key");
});

test("the Release button is off, with a fixed reason, for each blocking state", async () => {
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
	expect(txt(card()?.querySelector("[data-reason]"))).toBe(NOTES_REFUSED_TEXT);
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
						not_green: [{ name: "<i>x</i>", kind: "status", state: "pending" }],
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
	await expect.poll(() => card()?.querySelector("[data-head]")).not.toBeNull();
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
	await expect.poll(() => card()?.querySelector("[data-checking]")).toBeNull();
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
	let release: (r: Response) => void = () => {};
	const calls: string[] = [];
	const f = async (path: string, init?: RequestInit) => {
		calls.push(path);
		if (path === "/api/releases" && init?.method === "POST") {
			return new Promise<Response>((r) => {
				release = r;
			});
		}
		return new Response(
			JSON.stringify(
				pv("ninja-admin", { latest_request: lastRequest("tagging") }),
			),
			{ status: 200 },
		);
	};
	await setup(f, { services: ["ninja-admin"], followMs: 10 });
	// The preview says tagging, so the button is off: open from a clean state.
	cleanup?.();
	document.body.innerHTML = "";
	calls.length = 0;
	const g = async (path: string, init?: RequestInit) => {
		calls.push(path);
		if (path === "/api/releases" && init?.method === "POST") {
			return new Promise<Response>((r) => {
				release = r;
			});
		}
		return new Response(JSON.stringify(pv("ninja-admin")), { status: 200 });
	};
	await setup(g, { services: ["ninja-admin"], followMs: 10 });
	await confirmRelease();
	await expect.poll(() => calls.includes("/api/releases")).toBe(true);
	const n = calls.length;
	await wait(80);
	expect(calls.length).toBe(n);
	release(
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

test("the card has two rows, Stable and Alpha, and the page is plain", async () => {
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
	await shot("releases-alpha-confirm", 900);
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
			{ status: 202, body: { run_id: 777, run_url: "https://evil.example/r" } },
		],
	);
	const ids = makeIds();
	const creds = fakeCreds();
	await setup(h.f, {
		services: ["ninja-admin"],
		newId: ids.newId,
		credentials: creds.c,
	});
	// Both confirms open on one card.
	release()?.click();
	await expect
		.poll(() =>
			card()?.querySelector("[data-confirm]:not([data-confirm-alpha])"),
		)
		.not.toBeNull();
	await openAlpha();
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
	// The stable confirm is still open and has sent nothing.
	expect(h.posts()).toHaveLength(0);
	const stableConfirm = card()?.querySelector(
		"[data-confirm]:not([data-confirm-alpha])",
	);
	expect(stableConfirm).not.toBeNull();
	button(stableConfirm, "Release")?.click();
	await expect.poll(() => h.posts().length).toBe(1);
	expect(ids.used).toEqual(["request-id-0000000001", "request-id-0000000002"]);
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
		[{ status: 502, body: { error: "dispatch_unknown", maybe_started: true } }],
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
	await shot("releases-alpha-running");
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
	await shot("releases-alpha-published");
});

async function stateCase(
	req: Record<string, unknown>,
	extra: Record<string, unknown> = {},
) {
	cleanup?.();
	document.body.innerHTML = "";
	await setup(
		only(
			pv("ninja-admin", { prerelease: PRE({ latest_request: req, ...extra }) }),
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
const bumpConfirm = () => card()?.querySelector("[data-confirm-bump]") ?? null;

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
			{ status: 409, body: { error: "branch_exists", branch: "evil branch" } },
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
				card()?.querySelector<HTMLAnchorElement>("[data-bump-attempt] a")?.href,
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
	await expect.poll(bumpLatest).toContain(BUMP_STATE_TEXT.get("merged") ?? "");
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

test("a refused file proposal shows its outcome and keeps Release off", async () => {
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
	await shot("releases-bump-confirm", 1100);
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
	await shot("releases-bump-open", 1000);
});
