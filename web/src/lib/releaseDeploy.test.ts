import { expect, test } from "vitest";
import { type DeployRow, NONE, type Run } from "./deploys";
import {
	chosen,
	NO_RELEASE_READY_TEXT,
	NOT_RELEASED_TEXT,
	type ShipEntry,
	shipEntries,
	statusLine,
} from "./releaseDeploy";
import type { Preview, ReleaseCard } from "./releases";

const row = (service: string, extra: Partial<DeployRow> = {}): DeployRow => ({
	key: service,
	service,
	repo: `o/${service}`,
	offers: [],
	rollback: [],
	stale: false,
	latest: NONE,
	staging: NONE,
	smoke: NONE,
	smokeTone: "muted",
	production: NONE,
	inProgress: [],
	marks: NONE,
	marksTone: "muted",
	...extra,
});

const run = (service: string, state: string, env = "prod"): Run => ({
	service,
	env,
	version: "v1.0.0",
	state,
	runId: 1,
	runUrl: null,
	requestId: "r",
	stale: false,
});

const preview = (extra: Record<string, unknown> = {}): Preview =>
	({
		signingSet: true,
		proposals: { patch: "v0.4.1", minor: "v0.5.0", major: "v1.0.0" },
		results: [
			{ version: "v0.4.1", outcome: "version_mismatch" },
			{ version: "v0.5.0", outcome: "version_mismatch" },
			{ version: "v1.0.0", outcome: "version_mismatch" },
		],
		prerelease: null,
		bump: null,
		...extra,
	}) as unknown as Preview;

const card = (p: Preview | null, extra: Partial<ReleaseCard> = {}) => ({
	status: "ready" as const,
	preview: p,
	text: null,
	...extra,
});

const allow = (version: string) => ({
	results: [{ version, outcome: "allowed" }],
});

test("entries follow the board's order, one for each service", () => {
	const e = shipEntries(
		[row("b"), row("a"), row("b", { staging: "v9" })],
		{},
		new Map(),
	);
	expect(e.map((x) => x.service)).toEqual(["b", "a"]);
	expect(e[0].staging).toBe(NONE);
});

test("an entry carries the stale flag, the versions with dashes and the marks", () => {
	const [e, f, g] = shipEntries(
		[
			row("a", { stale: true, staging: "v1.0.0", production: NONE }),
			row("b", { marks: "behind", marksTone: "warn" }),
			row("c", { marks: "mismatch (reports v0.1.9)", marksTone: "loss" }),
		],
		{},
		new Map(),
	);
	expect(e.stale).toBe(true);
	expect(e.staging).toBe("v1.0.0");
	expect(e.production).toBe(NONE);
	expect([f.marks, f.marksTone]).toEqual(["behind", "warn"]);
	expect([g.marks, g.marksTone]).toEqual(["mismatch (reports v0.1.9)", "loss"]);
});

test("deploying is on for each live run state and off for final ones", () => {
	for (const s of ["dispatching", "queued", "waiting", "deploying"]) {
		const [e] = shipEntries([row("a")], {}, new Map([["k", run("a", s)]]));
		expect(e.deploying).toBe(true);
	}
	for (const s of ["live", "failed", "rolled_back", "lost", "refused"]) {
		const [e] = shipEntries([row("a")], {}, new Map([["k", run("a", s)]]));
		expect(e.deploying).toBe(false);
	}
	const [e] = shipEntries(
		[row("a")],
		{},
		new Map([["k", run("other", "queued")]]),
	);
	expect(e.deploying).toBe(false);
});

test("the status line: loading, hidden and a read error come first", () => {
	expect(statusLine(undefined).text).toBe("Loading…");
	expect(
		statusLine({ status: "loading", preview: null, text: null }).text,
	).toBe("Loading…");
	expect(statusLine({ status: "hidden", preview: null, text: null }).text).toBe(
		NOT_RELEASED_TEXT,
	);
	expect(
		statusLine({ status: "failed", preview: null, text: "No answer." }),
	).toEqual({ text: "No answer.", tone: "warn" });
	// A failed re-read over old data shows the error, not the old line.
	expect(
		statusLine(card(preview(allow("v0.4.1")), { text: "Read failed." })).text,
	).toBe("Read failed.");
});

test("the status line: a release that can be made now", () => {
	expect(statusLine(card(preview(allow("v0.4.1"))))).toEqual({
		text: "v0.4.1 can be released",
		tone: "ok",
	});
	// The first allowed proposal in patch, minor, major, file order.
	expect(
		statusLine(
			card(
				preview({
					results: [
						{ version: "v0.5.0", outcome: "allowed" },
						{ version: "v1.0.0", outcome: "allowed" },
					],
				}),
			),
		).text,
	).toBe("v0.5.0 can be released");
	expect(
		statusLine(
			card(
				preview({
					proposals: {
						patch: "v0.4.1",
						minor: "v0.5.0",
						major: "v1.0.0",
						file: "v0.4.7",
					},
					...allow("v0.4.7"),
				}),
			),
		).text,
	).toBe("v0.4.7 can be released");
});

test("the status line: signing unset is not releasable", () => {
	expect(
		statusLine(card(preview({ signingSet: false, ...allow("v0.4.1") }))).text,
	).toBe(NO_RELEASE_READY_TEXT);
});

test("the status line: an open bump pull request, then the newest alpha", () => {
	const bump = (state: string) => ({
		bump: { latest: { state, version: "v0.4.2" } },
	});
	const alpha = { prerelease: { newest: { tag: "v0.4.1-alpha.3" } } };
	for (const s of ["open", "opening"]) {
		expect(statusLine(card(preview({ ...bump(s), ...alpha }))).text).toBe(
			"Bump pull request open: v0.4.2",
		);
	}
	expect(statusLine(card(preview({ ...bump("merged"), ...alpha }))).text).toBe(
		"Newest alpha: v0.4.1-alpha.3",
	);
	// A release that can be made now wins over the bump.
	expect(
		statusLine(card(preview({ ...bump("open"), ...allow("v0.4.1") }))).text,
	).toBe("v0.4.1 can be released");
	expect(statusLine(card(preview())).text).toBe(NO_RELEASE_READY_TEXT);
});

test("an entry's status comes from its card", () => {
	const [e] = shipEntries(
		[row("a")],
		{ a: { status: "hidden", preview: null, text: null } },
		new Map(),
	);
	expect(e.status.text).toBe(NOT_RELEASED_TEXT);
});

test("chosen: the first, a known one, an unknown one, and none yet", () => {
	const es = shipEntries([row("a"), row("b")], {}, new Map());
	expect((chosen(es, null) as ShipEntry).service).toBe("a");
	expect((chosen(es, "b") as ShipEntry).service).toBe("b");
	expect(chosen(es, "zzz")).toBe("unknown");
	expect(chosen([], "b")).toBeNull();
});
