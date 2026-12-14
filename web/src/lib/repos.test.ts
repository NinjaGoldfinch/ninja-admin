import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import { FakeSource, item } from "./fakeSource";
import { formatPush, repoRows } from "./repos";
import { connectStream } from "./stream";

const repo = (full: string, extra: Record<string, unknown> = {}) => ({
	full_name: `o/${full}`,
	name: full,
	visibility: "public",
	archived: false,
	default_branch: "main",
	pushed_at: "2026-03-04T05:06:07Z",
	...extra,
});

function items(list: ReturnType<typeof item>[]) {
	const src = new FakeSource();
	const s = connectStream("/x", () => src);
	src.emit("snapshot", { items: list });
	return s.current().items;
}

describe("repoRows", () => {
	test("one row per repository with every value", () => {
		const view = repoRows(
			items([
				item("github", "repos", [
					repo("b"),
					repo("a", { visibility: "weird", pushed_at: null }),
				]),
				item("github", "ci/o/b", "failing"),
				item("github", "pulls/o/b", [{}, {}]),
				item("github", "release/o/b", { tag: "v1.2" }),
				item("github", "release/o/a", null),
			]),
			{ showArchived: false },
		);
		expect(view.rows.map((r) => r.fullName)).toEqual(["o/a", "o/b"]);
		expect(view.rows[1]).toEqual({
			fullName: "o/b",
			name: "b",
			visibility: "public",
			archived: false,
			ci: "failing",
			openPulls: 2,
			release: "v1.2",
			lastPush: "2026-03-04 05:06 UTC",
			stale: false,
		});
		expect(view.rows[0]).toMatchObject({
			visibility: "weird",
			ci: "unknown",
			openPulls: null,
			release: "none",
			lastPush: "never",
		});
	});

	test("a missing release item is unknown", () => {
		const v = repoRows(items([item("github", "repos", [repo("a")])]), {
			showArchived: false,
		});
		expect(v.rows[0].release).toBeNull();
	});

	test("archived repositories are hidden, counted and can be shown", () => {
		const it = items([
			item("github", "repos", [repo("a"), repo("z", { archived: true })]),
		]);
		const hidden = repoRows(it, { showArchived: false });
		expect(hidden.rows).toHaveLength(1);
		expect(hidden.hiddenArchived).toBe(1);
		expect(repoRows(it, { showArchived: true }).rows).toHaveLength(2);
	});

	test("stale comes from the list and from a repository's own items", () => {
		const fromList = repoRows(
			items([item("github", "repos", [repo("a")], { stale: true })]),
			{ showArchived: false },
		);
		expect(fromList.rows[0].stale).toBe(true);
		const own = repoRows(
			items([
				item("github", "repos", [repo("a"), repo("b")]),
				item("github", "ci/o/b", "passing", { stale: true }),
			]),
			{ showArchived: false },
		);
		expect(own.rows.map((r) => r.stale)).toEqual([false, true]);
	});

	test("malformed bodies give no row and no throw", () => {
		const v = repoRows(
			items([
				item("github", "repos", [
					null,
					3,
					{ name: "x" },
					{ full_name: "o/x", name: "x", archived: "no" },
					repo("ok"),
				]),
			]),
			{ showArchived: false },
		);
		expect(v.rows.map((r) => r.name)).toEqual(["ok"]);
		expect(
			repoRows(items([item("github", "repos", "junk")]), {
				showArchived: false,
			}).listed,
		).toBe(false);
	});
});

describe("formatPush", () => {
	test("is fixed", () => {
		expect(formatPush("2026-12-01T23:59:59+01:00")).toBe(
			"2026-12-01 22:59 UTC",
		);
		expect(formatPush(null)).toBe("never");
		expect(formatPush("garbage")).toBe("garbage");
	});
});

test("no .svelte file under src uses raw HTML", () => {
	const walk = (dir: string): string[] =>
		readdirSync(dir).flatMap((n) =>
			n.endsWith(".svelte")
				? [`${dir}/${n}`]
				: n.includes(".")
					? []
					: walk(`${dir}/${n}`),
		);
	for (const f of walk("src").filter((p) => p.endsWith(".svelte"))) {
		expect(readFileSync(f, "utf8"), f).not.toContain("{@html");
	}
});
