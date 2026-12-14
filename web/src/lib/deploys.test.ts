import { describe, expect, test } from "vitest";
import { type DeployRow, deployRows } from "./deploys";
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
