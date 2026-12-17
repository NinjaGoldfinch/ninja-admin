import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
import {
	cleanNotes,
	clockTime,
	FOLLOWING,
	lastReadText,
	NOTES_MAX,
	notesStateText,
	notVerifiedText,
	parsePreview,
	previewReasonText,
	RELEASE_REFUSAL_TEXT,
	RELEASE_STEP_UP_TEXT,
	releaseReasonText,
	requestStateText,
	SIGNING_NOT_SET_TEXT,
	tagLink,
} from "./releases";
import { STEP_UP_TEXT } from "./stepup";

const SHA = "0123456789abcdef0123456789abcdef01234567";

const good = () => ({
	service: "ninja-admin",
	repo: "o/ninja-admin",
	signing_set: true,
	default_branch: "main",
	commit: SHA,
	latest_stable: "v0.4.0",
	commits: [{ sha: "abc1234", title: "Add a thing" }],
	commits_total: 1,
	commits_cut: false,
	checks: {
		not_green: [{ name: "check", kind: "check_run", state: "failed" }],
		not_green_cut: false,
	},
	version_file: {
		path: "Cargo.toml",
		kind: "cargo",
		value: "0.5.0",
		value_cut: false,
		refusal: null,
	},
	proposals: { patch: "v0.4.1", minor: "v0.5.0", major: "v1.0.0" },
	results: [
		{ version: "v0.4.1", outcome: "allowed", file_matches: true },
		{ version: "v0.5.0", outcome: "tag_exists", file_matches: null },
	],
	latest_request: {
		request_id: "r",
		tag: "v0.4.0",
		state: "tagged",
		notes_state: "pending",
	},
});

test("parsePreview reads a good answer", () => {
	const p = parsePreview(good());
	expect(p?.service).toBe("ninja-admin");
	expect(p?.commit).toBe(SHA);
	expect(p?.signingSet).toBe(true);
	expect(p?.commits).toEqual([{ sha: "abc1234", title: "Add a thing" }]);
	expect(p?.notGreen).toEqual([
		{ name: "check", kind: "check_run", state: "failed" },
	]);
	expect(p?.proposals.patch).toBe("v0.4.1");
	expect(p?.results).toHaveLength(2);
	expect(p?.latestRequest?.notesState).toBe("pending");
});

test("parsePreview gives null for a malformed top level", () => {
	expect(parsePreview(null)).toBeNull();
	expect(parsePreview([])).toBeNull();
	expect(parsePreview("x")).toBeNull();
	for (const [k, v] of [
		["service", 1],
		["repo", null],
		["signing_set", "yes"],
		["commit", "abc"],
		["commit", SHA.toUpperCase()],
		["default_branch", 3],
		["latest_stable", 3],
		["checks", null],
		["version_file", "x"],
		["proposals", {}],
	] as const) {
		expect(parsePreview({ ...good(), [k]: v }), k).toBeNull();
	}
	expect(
		parsePreview({
			...good(),
			version_file: { ...good().version_file, refusal: "Bad Name" },
		}),
	).toBeNull();
});

test("parsePreview drops a malformed entry and keeps the rest", () => {
	const p = parsePreview({
		...good(),
		commits: [{ sha: 1, title: "x" }, { sha: "a", title: "ok" }, null],
		checks: {
			not_green: [
				{ name: "a", kind: "other", state: "failed" },
				{ name: "b", kind: "status", state: "pending" },
				{ name: 5, kind: "status", state: "pending" },
			],
			not_green_cut: true,
		},
		results: [
			{ version: "v1.0.0", outcome: "allowed", file_matches: "yes" },
			{ version: "v1.0.1", outcome: "allowed", file_matches: false },
		],
		latest_request: { request_id: "r", tag: "v1.0.0" },
	});
	expect(p?.commits).toEqual([{ sha: "a", title: "ok" }]);
	expect(p?.notGreen).toEqual([
		{ name: "b", kind: "status", state: "pending" },
	]);
	expect(p?.notGreenCut).toBe(true);
	expect(p?.results).toEqual([
		{ version: "v1.0.1", outcome: "allowed", fileMatches: false },
	]);
	expect(p?.latestRequest).toBeNull();
	expect(parsePreview({ ...good(), commits: null })?.commits).toBeNull();
});

test("the hub's message and tag_url are never read", () => {
	const p = parsePreview({
		...good(),
		message: "evil",
		tag_url: "https://evil.example/x",
	});
	expect(JSON.stringify(p)).not.toContain("evil");
});

test("an unknown name shows as itself, and __proto__ too", () => {
	expect(releaseReasonText("something_new")).toBe("something_new");
	expect(releaseReasonText("__proto__")).toBe("__proto__");
	expect(releaseReasonText("constructor")).toBe("constructor");
	expect(releaseReasonText("checks_failed")).toBe(
		"A check on the commit has failed.",
	);
	expect(requestStateText("odd")).toBe("odd");
	expect(notesStateText("odd")).toBe("odd");
	expect(notesStateText("pending")).toContain("added");
	expect(FOLLOWING.has("tagging")).toBe(true);
	expect(FOLLOWING.has("tagged")).toBe(false);
});

test("a tag_not_verified reason has its text, and a stranger falls back", () => {
	expect(notVerifiedText("unknown_key")).toContain("Signing key");
	expect(notVerifiedText("gpgverify_error")).toContain("Try again");
	expect(notVerifiedText("zzz")).toBe(releaseReasonText("tag_not_verified"));
	expect(notVerifiedText(undefined)).toBe(
		releaseReasonText("tag_not_verified"),
	);
});

test("the signing text names the DEPLOY.md section, which exists", () => {
	expect(SIGNING_NOT_SET_TEXT).toContain("Releases from the panel");
	expect(readFileSync("../docs/DEPLOY.md", "utf8")).toContain(
		"## Releases from the panel",
	);
	expect(RELEASE_REFUSAL_TEXT.get("tag_lost")).toBe(
		"No tag was found on GitHub for this request.",
	);
});

test("the release step-up texts have the keys of the shared ones", () => {
	expect(Object.keys(RELEASE_STEP_UP_TEXT).sort()).toEqual(
		Object.keys(STEP_UP_TEXT).sort(),
	);
	for (const v of Object.values(RELEASE_STEP_UP_TEXT)) {
		expect(v).toContain("No tag was made.");
	}
});

// Every name the hub can send. Read from the Rust source, in every form it
// uses, so a new name in the hub fails here until it has a text.
const NAMED = "[a-z][a-z0-9_]*";
function hubNames(src: { release: string; rules: string; file: string }) {
	const names = new Set<string>();
	const add = (re: RegExp, text: string) => {
		for (const m of text.matchAll(re)) names.add(m[1] as string);
	};
	// {"error": "name"} and json!({"error": "name", ...}) bodies.
	add(new RegExp(`"error":\\s*"(${NAMED})"`, "g"), src.release);
	// error(StatusCode::X, "name")
	add(
		new RegExp(`\\berror\\(\\s*StatusCode::[A-Z_]+,\\s*"(${NAMED})"`, "g"),
		src.release,
	);
	// check_failed(StatusCode::X, "name", ..) and Answer::check_failed(..)
	add(
		new RegExp(
			`check_failed\\(\\s*(?:StatusCode::[A-Z_]+,\\s*)?"(${NAMED})"`,
			"g",
		),
		src.release,
	);
	// unavailable("name")
	add(new RegExp(`\\bunavailable\\("(${NAMED})"\\)`, "g"), src.release);
	// The name() functions: Variant => "name",
	for (const text of [src.rules, src.file]) {
		const fn = /pub fn name\(self\) -> &'static str \{([\s\S]*?)\n {4}\}/.exec(
			text,
		);
		add(new RegExp(`=>\\s*"(${NAMED})",`, "g"), fn?.[1] ?? "");
	}
	return names;
}

const read = (f: string) => readFileSync(`../crates/hub/src/${f}`, "utf8");
const hubSource = () => ({
	release: read("release.rs"),
	rules: read("release_rules.rs"),
	file: read("version_file.rs"),
});

test("the scan finds the names it should", () => {
	const names = hubNames(hubSource());
	for (const n of [
		// error(StatusCode, "name")
		"unknown_service",
		"github_not_set",
		// check_failed forms
		"request_id_reused",
		"under_way",
		// unavailable("name")
		"signing_not_set",
		// json! bodies
		"tag_not_verified",
		"ref_unknown",
		"app_cannot_tag",
		"unavailable",
		"tag_lost",
		// name() functions
		"checks_missing",
		"version_file_not_utf8",
		"version_mismatch",
	]) {
		expect(names.has(n), n).toBe(true);
	}
	expect(names.size).toBeGreaterThanOrEqual(30);
	// A scan that reads nothing must fail, not pass.
	expect(hubNames({ release: "", rules: "", file: "" }).size).toBe(0);
});

test("every refusal name the hub can send has a fixed text", () => {
	const missing = [...hubNames(hubSource())].filter(
		(n) => !RELEASE_REFUSAL_TEXT.has(n),
	);
	expect(missing).toEqual([]);
});

test("the texts hold no name the hub never sends, bar the step-up one", () => {
	const names = hubNames(hubSource());
	const extra = [...RELEASE_REFUSAL_TEXT.keys()].filter(
		(n) => !names.has(n) && n !== "step_up_required",
	);
	expect(extra).toEqual([]);
});

test("tagLink builds a link only for the repository and a tag", () => {
	expect(tagLink("o/r", "v0.5.1")).toBe(
		"https://github.com/o/r/releases/tag/v0.5.1",
	);
	expect(tagLink("o/r", "1.2.3")).toBe(
		"https://github.com/o/r/releases/tag/1.2.3",
	);
	expect(tagLink("o/r", "app-v10.0.2")).toBe(
		"https://github.com/o/r/releases/tag/app-v10.0.2",
	);
	expect(tagLink("o/r", `${"a".repeat(32)}1.2.3`)).not.toBeNull();
	expect(tagLink("o/r", `${"a".repeat(33)}1.2.3`)).toBeNull();
	for (const bad of [
		"v1.2",
		"v1.2.3-rc.1",
		"v1.2.3+b",
		"",
		"v1.2.3/../x",
		"v1.2.3?x=1",
		"v1.2.3#a",
		"a b1.2.3",
		"../v1.2.3",
	]) {
		expect(tagLink("o/r", bad), bad).toBeNull();
	}
	for (const repo of [
		null,
		"o",
		"o/r/x",
		"../r",
		"o/..",
		"./r",
		"o/r?x",
		"o/r#x",
		"evil.example@o/r",
		"o/r\n",
	]) {
		expect(tagLink(repo, "v1.2.3"), String(repo)).toBeNull();
	}
});

const cc = (n: number) => String.fromCharCode(n);

test("cleanNotes strips every carriage return", () => {
	expect(cleanNotes("a\r\nb\rc")).toEqual({
		ok: true,
		text: "a\nbc",
		count: 4,
	});
});

test("cleanNotes refuses NUL and ESC but allows a tab and a line feed", () => {
	const nul = `a${cc(0)}b`;
	const esc = `a${cc(27)}b`;
	expect(nul).toContain("\x00");
	expect(esc).toContain("\x1b");
	expect(cleanNotes(nul).ok).toBe(false);
	expect(cleanNotes(esc).ok).toBe(false);
	expect(cleanNotes(`a${cc(0x85)}b`).ok).toBe(false);
	expect(cleanNotes(cc(0x7f)).ok).toBe(false);
	expect(cleanNotes("a\tb\nc")).toEqual({
		ok: true,
		text: "a\tb\nc",
		count: 5,
	});
});

test("cleanNotes drops white space at the end only, and empty is none", () => {
	expect(cleanNotes("  a  \n\t   ")).toEqual({
		ok: true,
		text: "  a",
		count: 3,
	});
	expect(cleanNotes("")).toEqual({ ok: true, text: null, count: 0 });
	expect(cleanNotes(" \r\n\t ")).toEqual({ ok: true, text: null, count: 0 });
});

test("cleanNotes counts code points against 8000", () => {
	expect(NOTES_MAX).toBe(8000);
	expect(cleanNotes("a".repeat(8000)).ok).toBe(true);
	expect(cleanNotes("a".repeat(8001)).ok).toBe(false);
	// An emoji is one code point and two UTF-16 units.
	const emoji = "\u{1F600}";
	expect(cleanNotes(emoji.repeat(8000))).toMatchObject({
		ok: true,
		count: 8000,
	});
	expect(cleanNotes(emoji.repeat(8001)).ok).toBe(false);
	// White space at the end does not count, as the hub trims before sending.
	expect(cleanNotes(`${"a".repeat(8000)}   `).ok).toBe(true);
	// Carriage returns do not count.
	expect(cleanNotes(`${"a".repeat(8000)}\r`).ok).toBe(true);
});

test("a failed preview read has its own two texts and falls back to the table", () => {
	expect(previewReasonText("github_unavailable")).toBe(
		"GitHub did not answer in time. Try Refresh.",
	);
	expect(previewReasonText("rate_limited")).toBe(
		"Too many checks in the last minute. Try again shortly.",
	);
	// The POST keeps its own text.
	expect(releaseReasonText("github_unavailable")).toBe(
		"GitHub did not answer. No tag was made.",
	);
	expect(previewReasonText("checks_failed")).toBe(
		releaseReasonText("checks_failed"),
	);
	expect(previewReasonText("__proto__")).toBe("__proto__");
});

test("the last read time is HH:MM:SS in local time, zero-padded", () => {
	expect(clockTime(new Date(2026, 11, 14, 9, 5, 7))).toBe("09:05:07");
	expect(clockTime(new Date(2026, 11, 14, 23, 59, 59))).toBe("23:59:59");
	expect(
		lastReadText(new Date(2026, 11, 14, 12, 3, 41), "GitHub did not answer."),
	).toBe("Last read 12:03:41. GitHub did not answer.");
});
