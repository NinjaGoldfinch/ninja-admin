import { expect, test } from "vitest";
import {
	type AuditItem,
	appendPage,
	auditRow,
	formatLocalTime,
	formatSummary,
	formatWho,
	loadAuditPage,
	parseAuditPage,
} from "./audit";

const row = (over: Record<string, unknown> = {}) => ({
	id: 3,
	at_ms: 1_700_000_000_000,
	who: 3,
	route: "/auth/login/finish",
	action: "login.finish",
	outcome: "allowed",
	reason: null,
	status: 200,
	summary: { passkey: 3 },
	...over,
});
const page = (items: unknown[] = [row()], next_before: unknown = null) => ({
	items,
	next_before,
});

const first = (v: unknown): AuditItem => {
	const p = parseAuditPage(v);
	if (p === null) throw new Error("expected a page");
	return p.items[0];
};

test("a good page keeps every field", () => {
	const p = parseAuditPage(
		page(
			[
				row({ id: 9 }),
				row({
					id: 8,
					outcome: "refused",
					reason: "no_session",
					status: 401,
					who: null,
				}),
				row({ id: 7, outcome: "unfinished", status: null }),
			],
			7,
		),
	);
	expect(p?.next_before).toBe(7);
	expect(p?.items.map((i) => [i.id, i.outcome, i.status])).toEqual([
		[9, "allowed", 200],
		[8, "refused", 401],
		[7, "unfinished", null],
	]);
});

test("each outcome has its own tone and shows its word", () => {
	const tone = (outcome: string) => auditRow(first(page([row({ outcome })])));
	expect(tone("allowed")).toMatchObject({ outcome: "allowed", tone: "ok" });
	expect(tone("refused")).toMatchObject({ outcome: "refused", tone: "loss" });
	expect(tone("unfinished")).toMatchObject({
		outcome: "unfinished",
		tone: "warn",
	});
});

test("who: a number is a passkey and null is no session", () => {
	expect(formatWho(3)).toBe("passkey 3");
	expect(formatWho(null)).toBe("no session");
	expect(auditRow(first(page([row({ who: null })]))).who).toBe("no session");
});

test("null reason and null status show as a dash", () => {
	const r = auditRow(first(page([row({ status: null })])));
	expect(r.reason).toBe("—");
	expect(r.status).toBe("—");
	expect(
		auditRow(
			first(page([row({ outcome: "refused", reason: "stale", status: 403 })])),
		),
	).toMatchObject({ reason: "stale", status: "403" });
});

test("reason, action and route are free strings", () => {
	const r = auditRow(
		first(
			page([
				row({
					outcome: "refused",
					reason: "new_reason",
					action: "new_action",
					route: "/x/y",
				}),
			]),
		),
	);
	expect([r.reason, r.action, r.route]).toEqual([
		"new_reason",
		"new_action",
		"/x/y",
	]);
});

test("summary text", () => {
	expect(formatSummary([])).toBe("—");
	expect(formatSummary([["check", "setup code"]])).toBe("check: setup code");
	expect(formatSummary([["authority", "first_run"]])).toBe(
		"authority: first_run",
	);
	expect(formatSummary([["passkey", 3]])).toBe("passkey: 3");
	expect(
		formatSummary([
			["sessions", 2],
			["truncated", true],
		]),
	).toBe("sessions: 2, truncated: true");
	expect(formatSummary(null)).toBe("(unreadable)");
});

test("a null summary is shown as empty", () => {
	expect(auditRow(first(page([row({ summary: null })]))).summary).toBe("—");
});

test("a bad summary shows (unreadable) for that row only, not a failed page", () => {
	for (const summary of [
		"x",
		[1],
		5,
		true,
		{ a: {} },
		{ a: null },
		{ a: 1.5 },
	]) {
		const p = parseAuditPage(
			page([row({ id: 5, summary }), row({ id: 4, summary: { ok: 1 } })]),
		);
		expect(p?.items.map((i) => i.id)).toEqual([5, 4]);
		expect(p?.items.map((i) => auditRow(i).summary)).toEqual([
			"(unreadable)",
			"ok: 1",
		]);
	}
});

test("a bad id or outcome still refuses the page", () => {
	expect(parseAuditPage(page([row({ id: 0 })]))).toBeNull();
	expect(parseAuditPage(page([row({ outcome: "maybe" })]))).toBeNull();
});

test("keys such as __proto__, constructor and toString are kept as data", () => {
	const text =
		'{"__proto__":"a","constructor":"b","toString":"c","hasOwnProperty":1}';
	const p = parseAuditPage(page([row({ summary: JSON.parse(text) })]));
	expect(p?.items[0] && auditRow(p.items[0]).summary).toBe(
		"__proto__: a, constructor: b, toString: c, hasOwnProperty: 1",
	);
	expect(Object.keys({})).toEqual([]);
});

test("a reason the screen does not know shows as plain text", () => {
	const p = parseAuditPage(
		page([row({ outcome: "refused", reason: "github_refused" })]),
	);
	expect(p?.items[0] && auditRow(p.items[0]).reason).toBe("github_refused");
	const q = parseAuditPage(
		page([row({ outcome: "refused", reason: "something_new" })]),
	);
	expect(q?.items[0] && auditRow(q.items[0]).reason).toBe("something_new");
});

test("next_before is null or a positive integer", () => {
	expect(parseAuditPage(page([row()], null))?.next_before).toBeNull();
	expect(parseAuditPage(page([row()], 12))?.next_before).toBe(12);
	expect(parseAuditPage(page([row()], "12"))).toBeNull();
	expect(parseAuditPage(page([row()], 0))).toBeNull();
	expect(parseAuditPage({ items: [] })).toBeNull();
});

test("an empty page is a page", () => {
	expect(parseAuditPage(page([]))).toEqual({ items: [], next_before: null });
});

test("local time is built by hand", () => {
	expect(formatLocalTime(new Date(2026, 11, 14, 9, 30, 5).getTime())).toBe(
		"2026-12-14 09:30:05",
	);
	expect(formatLocalTime(Number.NaN)).toBe("NaN");
});

test("malformed answers are refused", () => {
	const bad: unknown[] = [
		null,
		[],
		"x",
		{},
		{ items: "x", next_before: null },
		page([row({ outcome: "done" })]),
		page([row({ outcome: undefined })]),
		page([row({ id: 1.5 })]),
		page([row({ id: "3" })]),
		page([row({ id: 0 })]),
		page([row({ at_ms: 1.5 })]),
		page([row({ at_ms: -1 })]),
		page([row({ who: "3" })]),
		page([row({ who: 1.5 })]),
		page([row({ route: 1 })]),
		page([row({ action: null })]),
		page([row({ reason: 4 })]),
		page([row({ status: "200" })]),
		page([row({ status: 99 })]),
		page([row({ status: 600 })]),
		page([row({ id: 2 }), row({ id: 2 })]),
		page([null]),
		page([[]]),
	];
	for (const b of bad) expect(parseAuditPage(b)).toBeNull();
});

const reply = (status: number, body: unknown) =>
	new Response(typeof body === "string" ? body : JSON.stringify(body), {
		status,
	});

test("loadAuditPage asks for the first page and for an older one", async () => {
	const seen: [string, RequestInit | undefined][] = [];
	const f = async (p: string, init?: RequestInit) => {
		seen.push([p, init]);
		return reply(200, page([row()], 2));
	};
	const a = await loadAuditPage(f);
	const b = await loadAuditPage(f, 7);
	expect(a.kind).toBe("ok");
	expect(b.kind).toBe("ok");
	expect(seen.map((s) => s[0])).toEqual(["/api/audit", "/api/audit?before=7"]);
	expect(seen[0][1]).toMatchObject({
		method: "GET",
		credentials: "same-origin",
	});
});

test("loadAuditPage: 401 is signed out, other failures are failed", async () => {
	expect(await loadAuditPage(async () => reply(401, {}))).toEqual({
		kind: "signed_out",
	});
	expect(await loadAuditPage(async () => reply(500, page()))).toEqual({
		kind: "failed",
	});
	expect(
		await loadAuditPage(async () => {
			throw new Error("down");
		}),
	).toEqual({ kind: "failed" });
	expect(await loadAuditPage(async () => reply(200, "not json"))).toEqual({
		kind: "failed",
	});
	expect(
		await loadAuditPage(async () => reply(200, page([row({ outcome: "x" })]))),
	).toEqual({ kind: "failed" });
});

test("appendPage keeps shown rows and drops ids it already shows", () => {
	const a = parseAuditPage(page([row({ id: 5 }), row({ id: 4 })], 4));
	const b = parseAuditPage(page([row({ id: 4 }), row({ id: 3 })]));
	if (a === null || b === null) throw new Error("bad fixture");
	expect(appendPage(a.items, b).map((i) => i.id)).toEqual([5, 4, 3]);
});
