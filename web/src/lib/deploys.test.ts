import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import {
	breakGlassOffered,
	checkReason,
	type DeployRow,
	deployRows,
	REFUSAL_TEXT,
	reasonText,
	runKey,
	runLink,
	runsFor,
	runText,
} from "./deploys";
import { FakeSource, item } from "./fakeSource";
import { connectStream } from "./stream";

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

const bitem = (service: string, b: unknown, extra: { stale?: boolean } = {}) =>
	item("board", `deploys/${service}`, b, { topic: "deploys", ...extra });

function rowsOf(list: ReturnType<typeof item>[]): DeployRow[] {
	const src = new FakeSource();
	const s = connectStream("/x", () => src);
	src.emit("snapshot", { items: list });
	return deployRows(s.current().items);
}

const one = (b: unknown, extra: { stale?: boolean } = {}) =>
	rowsOf([bitem("a", b, extra)])[0];

describe("deployRows", () => {
	test("one row per service, sorted by name, with the cells as text", () => {
		const rows = rowsOf([
			bitem("zed", body("zed")),
			bitem(
				"alpha",
				body("alpha", {
					latest_release: { tag: "v2.13.0", staging_smoke: "success" },
					staging: {
						version: "v2.13.0",
						sha: "a".repeat(64),
						smoke: "success",
					},
					production: { version: "v2.12.0", sha: "b".repeat(40) },
					in_progress: [
						{ environment: "prod", version: "v2.13.0", state: "in_progress" },
					],
				}),
			),
		]);
		expect(rows.map((r) => r.service)).toEqual(["alpha", "zed"]);
		expect(rows[0]).toMatchObject({
			key: "deploys/alpha",
			latest: "v2.13.0",
			staging: "v2.13.0",
			smoke: "passed",
			production: "v2.12.0",
			inProgress: ["prod v2.13.0 (in progress)"],
			marks: "—",
		});
		expect(rows[1]).toMatchObject({
			latest: "—",
			staging: "—",
			smoke: "—",
			production: "—",
			inProgress: [],
		});
	});

	test("smoke: success passed, failure and error failed, pending pending, else a dash", () => {
		const smoke = (s: unknown) =>
			one(body("a", { staging: { version: "v1", smoke: s } })).smoke;
		expect(smoke("success")).toBe("passed");
		expect(smoke("failure")).toBe("failed");
		expect(smoke("error")).toBe("failed");
		expect(smoke("pending")).toBe("pending");
		expect(smoke("other")).toBe("—");
		expect(smoke(null)).toBe("—");
		expect(smoke(7)).toBe("—");
	});

	test("marks: behind, mismatch naming what the service reports, both, or none", () => {
		expect(one(body("a", { behind: true })).marks).toBe("behind");
		expect(
			one(body("a", { mismatch: true, contract_version: "v2.11.0" })).marks,
		).toBe("mismatch (reports v2.11.0)");
		expect(one(body("a", { mismatch: true })).marks).toBe("mismatch");
		expect(
			one(body("a", { behind: true, mismatch: true, contract_version: "1" }))
				.marks,
		).toBe("behind, mismatch (reports 1)");
		expect(one(body("a")).marks).toBe("—");
		// Only a real `true` is a mark.
		expect(one(body("a", { behind: "true", mismatch: 1 })).marks).toBe("—");
	});

	test("a stale row says so and its marks are muted, not an alarm", () => {
		const fresh = one(body("a", { behind: true, mismatch: true }));
		expect(fresh.stale).toBe(false);
		expect(fresh.marksTone).toBe("loss");
		const stale = one(body("a", { behind: true, mismatch: true }), {
			stale: true,
		});
		expect(stale.stale).toBe(true);
		expect(stale.marksTone).toBe("muted");
		expect(stale.marks).toBe("behind, mismatch");
		expect(one(body("a", { behind: true })).marksTone).toBe("warn");
	});

	test("in-progress runs with no version or an unknown state", () => {
		const r = one(
			body("a", {
				in_progress: [
					{ environment: "staging", version: null, state: "queued" },
					{ environment: "prod", version: "v1", state: "waiting" },
					{ environment: "prod", version: "v2", state: "mystery" },
					{ environment: "prod", version: "v4", state: "constructor" },
					{ environment: "prod", version: "v5", state: "toString" },
					{ version: "v3", state: "queued" },
					"junk",
				],
			}),
		);
		expect(r.inProgress).toEqual(["staging (queued)", "prod v1 (waiting)"]);
	});

	test("missing or malformed values become a dash and never a mark", () => {
		const r = one({
			service: "a",
			latest_release: "v1",
			staging: [],
			production: { version: 5 },
			in_progress: "x",
			behind: null,
		});
		expect(r).toMatchObject({
			latest: "—",
			staging: "—",
			smoke: "—",
			production: "—",
			inProgress: [],
			marks: "—",
		});
	});

	test("an item that is not a board row is skipped", () => {
		const rows = rowsOf([
			bitem("a", null),
			bitem("b", "text"),
			bitem("c", { repo: "no service" }),
			bitem("d", [1]),
			bitem("ok", body("ok")),
		]);
		expect(rows.map((r) => r.service)).toEqual(["ok"]);
	});

	test("the github items of the same topic and other sources are ignored", () => {
		const rows = rowsOf([
			item("github", "deployments/o/a/prod", [], { topic: "deploys" }),
			item("github", "statuses/o/a", [], { topic: "deploys" }),
			item("board", "deploys/a", body("a"), { topic: "repos" }),
			item("board", "other/a", body("a"), { topic: "deploys" }),
			item("contract", "deploys/a", body("a"), { topic: "deploys" }),
			bitem("real", body("real")),
		]);
		expect(rows.map((r) => r.key)).toEqual(["deploys/real"]);
	});

	test("a removed row drops out of the board", () => {
		const src = new FakeSource();
		const s = connectStream("/x", () => src);
		src.emit("snapshot", { items: [bitem("a", body("a"))] });
		src.emit("deploys", { ...bitem("a", null), removed: true });
		expect(deployRows(s.current().items)).toEqual([]);
	});
});

describe("offers", () => {
	test("a row carries the repo and the hub's offers", () => {
		const r = one(
			body("a", {
				offers: [
					{ environment: "staging", version: "v1.0.0", refusal: null },
					{
						environment: "prod",
						version: "v1.0.0",
						refusal: "not_passed_staging",
					},
				],
			}),
		);
		expect(r.repo).toBe("o/a");
		expect(r.offers).toEqual([
			{ environment: "staging", version: "v1.0.0", refusal: null },
			{ environment: "prod", version: "v1.0.0", refusal: "not_passed_staging" },
		]);
	});

	test("anything malformed gives no offer", () => {
		expect(one(body("a")).offers).toEqual([]);
		expect(one(body("a", { offers: "x" })).offers).toEqual([]);
		const bad = [
			{ environment: "dev", version: null, refusal: null },
			{ environment: "prod", version: 3, refusal: null },
			{ environment: "prod", version: "", refusal: null },
			{ environment: "prod", version: null, refusal: 4 },
			null,
			"x",
		];
		expect(one(body("a", { offers: bad })).offers).toEqual([]);
		const twice = { environment: "prod", version: "v1.0.0", refusal: null };
		expect(one(body("a", { offers: [twice, twice] })).offers.length).toBe(1);
	});
});

describe("refusal texts", () => {
	test("an unknown name shows as itself, and prototype names are safe", () => {
		expect(reasonText("github_refused")).toBe("github_refused");
		expect(reasonText("__proto__")).toBe("__proto__");
		expect(reasonText("constructor")).toBe("constructor");
		expect(reasonText("already_live")).toBe(REFUSAL_TEXT.get("already_live"));
	});

	test("every name of the POST's answers table has a text", () => {
		const doc = readFileSync("../docs/ARCHITECTURE.md", "utf8");
		const start = doc.indexOf("### Dispatch and follow (P2-03)");
		const end = doc.indexOf("\n## ", start);
		const names = new Set<string>();
		for (const line of doc.slice(start, end).split("\n")) {
			if (!line.trim().startsWith("|")) continue;
			const cells = line.split("|").map((c) => c.trim());
			for (const m of (cells[1] ?? "").matchAll(/`([a-z_]+)`/g)) {
				names.add(m[1]);
			}
			for (const m of (cells[2] ?? "").matchAll(/`\d{3} ([a-z_]+)`/g)) {
				names.add(m[1]);
			}
			for (const m of (cells[2] ?? "").matchAll(/"error":"([a-z_]+)"/g)) {
				names.add(m[1]);
			}
		}
		for (const n of [
			"bad_request",
			"github_not_set",
			"under_way",
			"request_id_reused",
			"board_stale",
			"statuses_unread",
			"step_up_required",
			"rate_limited",
			"app_cannot_dispatch",
			"token_refused",
			"github_unavailable",
			"dispatch_refused",
			"dispatch_unknown",
			"no_deploy",
			"break_glass_reason",
		]) {
			expect(names, n).toContain(n);
		}
		// `request_id` is a field of the body, not an answer name.
		names.delete("request_id");
		for (const n of names) expect(REFUSAL_TEXT.has(n), n).toBe(true);
	});
});

const run = (over: Record<string, unknown> = {}) => ({
	service: "a",
	env: "prod",
	version: "v1.0.0",
	state: "queued",
	run_id: 7,
	run_url: "https://github.com/o/a/actions/runs/7",
	request_id: "0123456789abcdef0123",
	...over,
});

const runsOf = (list: ReturnType<typeof item>[]) => {
	const src = new FakeSource();
	const s = connectStream("/x", () => src);
	src.emit("snapshot", { items: list });
	return runsFor(s.current().items);
};

describe("runsFor", () => {
	test("reads the runs source by service and environment", () => {
		const m = runsOf([
			item("runs", "run/a/prod", run(), { topic: "deploys", stale: true }),
		]);
		expect(m.get(runKey("a", "prod"))).toEqual({
			service: "a",
			env: "prod",
			version: "v1.0.0",
			state: "queued",
			runId: 7,
			runUrl: "https://github.com/o/a/actions/runs/7",
			requestId: "0123456789abcdef0123",
			stale: true,
		});
	});

	test("a wrong key, topic, source or field is ignored", () => {
		const m = runsOf([
			item("runs", "run/b/prod", run(), { topic: "deploys" }),
			item("runs", "run/a/prod", run(), { topic: "repos" }),
			item("board", "run/a/prod", run(), { topic: "deploys" }),
			item("runs", "run/a/prod", run({ state: 3 }), { topic: "deploys" }),
			item("runs", "run/a/prod", run({ request_id: "" }), { topic: "deploys" }),
		]);
		expect(m.size).toBe(0);
	});

	test("an unknown state shows its name; a known one has fixed text", () => {
		expect(runText("odd_state")).toBe("odd_state");
		expect(runText("waiting")).toBe("Waiting for approval on GitHub");
		expect(runText("lost")).toContain("Check Actions before trying again");
	});
});

describe("runLink", () => {
	const ok = "https://github.com/o/a/actions/runs/7";
	test("accepts exactly the run of this repository", () => {
		expect(runLink(ok, "o/a")).toBe(ok);
		expect(runLink("https://github.com/o/a/actions/runs/123456", "o/a")).toBe(
			"https://github.com/o/a/actions/runs/123456",
		);
	});

	test("refuses everything else", () => {
		const bad: [string | null, string | null][] = [
			["https://evil.example/o/a/actions/runs/7", "o/a"],
			["http://github.com/o/a/actions/runs/7", "o/a"],
			["HTTPS://github.com/o/a/actions/runs/7", "o/a"],
			["https://user@github.com/o/a/actions/runs/7", "o/a"],
			["https://github.com:443/o/a/actions/runs/7", "o/a"],
			["https://github.com/o/b/actions/runs/7", "o/a"],
			["https://github.com/o/a/../b/actions/runs/7", "o/a"],
			[`${ok}?x=1`, "o/a"],
			[`${ok}#x`, "o/a"],
			[`${ok}/`, "o/a"],
			[`${ok} x`, "o/a"],
			["https://github.com/o/a/actions/runs/0", "o/a"],
			["https://github.com/o/a/actions/runs/+7", "o/a"],
			["https://github.com/o/a/actions/runs/-7", "o/a"],
			["https://github.com/o/a/actions/runs/7a", "o/a"],
			["https://github.com/o/a/actions/runs/", "o/a"],
			["https://github.com/o/a/actions/runs/07", "o/a"],
			[ok, null],
			[null, "o/a"],
			[ok, "o"],
			[ok, "o/a/b"],
			[ok, "o/ a"],
			["https://github.com/../a/actions/runs/7", "../a"],
		];
		for (const [url, repo] of bad) {
			expect(runLink(url, repo), `${url} ${repo}`).toBeNull();
		}
	});
});

describe("breakGlassOffered", () => {
	const staging = { environment: "staging", version: "v1", refusal: null };
	const prod = (refusal: string | null) => ({
		environment: "prod",
		version: "v1",
		refusal,
	});
	test("only for prod, not_passed_staging, with a staging offer", () => {
		const nps = prod("not_passed_staging");
		expect(breakGlassOffered(nps as never, [staging, nps] as never)).toBe(true);
		expect(breakGlassOffered(nps as never, [nps] as never)).toBe(false);
		expect(breakGlassOffered(prod(null) as never, [staging] as never)).toBe(
			false,
		);
		expect(
			breakGlassOffered(prod("statuses_unknown") as never, [staging] as never),
		).toBe(false);
		expect(
			breakGlassOffered(
				{ ...staging, refusal: "not_passed_staging" } as never,
				[staging] as never,
			),
		).toBe(false);
	});
});

describe("checkReason", () => {
	test("length counts code points, at 9, 10, 300 and 301", () => {
		expect(checkReason("a".repeat(9))).toBeNull();
		expect(checkReason("a".repeat(10))).toBe("a".repeat(10));
		expect(checkReason("a".repeat(300))).toBe("a".repeat(300));
		expect(checkReason("a".repeat(301))).toBeNull();
		// 300 characters outside the BMP are 600 UTF-16 units.
		expect(checkReason("\u{1F600}".repeat(300))).not.toBeNull();
		expect(checkReason("\u{1F600}".repeat(301))).toBeNull();
		expect(checkReason("\u{1F600}".repeat(9))).toBeNull();
	});

	test("it is trimmed before counting and returned trimmed", () => {
		expect(checkReason("  hello world  ")).toBe("hello world");
		expect(checkReason("          a")).toBeNull();
		expect(checkReason("\u00A0hello world\u3000")).toBe("hello world");
	});

	test("no control character, no white space but a space, no invisible one", () => {
		expect(checkReason("hello\nworld again")).toBeNull();
		expect(checkReason("hello\tworld again")).toBeNull();
		expect(checkReason("hello\u00A0world again")).toBeNull();
		expect(checkReason("hello\u0000world again")).toBeNull();
		expect(checkReason("hello\u007Fworld again")).toBeNull();
		for (const c of [
			"\u061C",
			"\u200B",
			"\u200F",
			"\u202A",
			"\u202E",
			"\u2060",
			"\u2064",
			"\u2066",
			"\u2069",
			"\uFEFF",
		]) {
			expect(checkReason(`hello${c}world again`), c).toBeNull();
			expect(checkReason(`${c}hello world again`), c).toBeNull();
		}
		expect(checkReason("hello world again")).toBe("hello world again");
		expect(checkReason("hello\ud800world again")).toBeNull();
	});
});

describe("rollback", () => {
	const entry = (
		environment: unknown,
		versions: unknown,
	): Record<string, unknown> => ({ environment, versions });
	const v = (version: unknown, refusal: unknown = null) => ({
		version,
		refusal,
	});
	const rb = (list: unknown) => one(body("a", { rollback: list }))?.rollback;

	test("a well-formed list is read as given, in order", () => {
		expect(
			rb([
				entry("staging", [v("v1.2.0"), v("v1.1.0", "under_way")]),
				entry("prod", [v("v1.0.0-rc.1")]),
			]),
		).toEqual([
			{
				environment: "staging",
				versions: [
					{ version: "v1.2.0", refusal: null },
					{ version: "v1.1.0", refusal: "under_way" },
				],
			},
			{
				environment: "prod",
				versions: [{ version: "v1.0.0-rc.1", refusal: null }],
			},
		]);
	});

	test("a missing field or a field that is not a list gives none", () => {
		expect(one(body("a"))?.rollback).toEqual([]);
		for (const bad of [null, "x", 3, {}, true]) expect(rb(bad)).toEqual([]);
	});

	test("a malformed entry gives no list, and the others are kept", () => {
		const good = entry("prod", [v("v1.0.0")]);
		const bads = [
			entry("dev", [v("v1.0.0")]),
			entry(1, [v("v1.0.0")]),
			entry("staging", "v1.0.0"),
			entry("staging", null),
			entry("staging", [v("v1.0.0"), v("v1.0.0")]),
			entry("staging", [v("")]),
			entry("staging", [v(3)]),
			entry("staging", [v("1.0.0")]),
			entry("staging", [v("v1.0")]),
			entry("staging", [v("latest")]),
			entry("staging", [v("v1.0.0 ")]),
			entry("staging", [v(`v1.0.0-${"a".repeat(64)}`)]),
			entry("staging", [v("v1.0.0", "")]),
			entry("staging", [v("v1.0.0", 3)]),
			entry("staging", [v("v1.0.0"), "x"]),
			entry("staging", [
				v("v1.0.0"),
				v("v1.0.1"),
				v("v1.0.2"),
				v("v1.0.3"),
				v("v1.0.4"),
			]),
			"staging",
			null,
		];
		for (const bad of bads) {
			expect(rb([bad, good]), JSON.stringify(bad)).toEqual([
				{
					environment: "prod",
					versions: [{ version: "v1.0.0", refusal: null }],
				},
			]);
		}
	});

	test("one entry for an environment: the second is ignored; four versions are allowed", () => {
		const four = [v("v1.0.0"), v("v1.0.1"), v("v1.0.2"), v("v1.0.3")];
		const got = rb([entry("prod", four), entry("prod", [v("v0.9.0")])]);
		expect(got).toHaveLength(1);
		expect(got?.[0].versions).toHaveLength(4);
	});
});
