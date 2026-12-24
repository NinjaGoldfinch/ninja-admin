import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import {
	ALPHA_LIVE,
	ALPHA_STEP_UP_TEXT,
	alphaConfirmText,
	alphaReasonText,
	alphaTagLink,
	BRANCH_REFUSED_RULESET_TEXT,
	BUMP_CHECKS_TEXT,
	BUMP_LIVE,
	BUMP_REFUSAL_TEXT,
	BUMP_STATE_TEXT,
	BUMP_STEP_UP_TEXT,
	branchRefusedText,
	builtOtherText,
	bumpBranchLeftText,
	bumpConfirmText,
	bumpReasonText,
	cleanNotes,
	clockTime,
	deployButtonId,
	FOLLOWING,
	type Follow,
	followLive,
	followText,
	lastReadText,
	NOT_ALPHA_TEXT,
	NOTES_MAX,
	notesStateText,
	notVerifiedText,
	PRERELEASE_REFUSAL_TEXT,
	PRERELEASE_STATE_TEXT,
	parseBump,
	parseFollow,
	parsePreview,
	previewReasonText,
	pullLink,
	RELEASE_REFUSAL_TEXT,
	RELEASE_STEP_UP_TEXT,
	refRefusedText,
	releaseReasonText,
	requestStateText,
	runLink,
	SIGNING_NOT_SET_TEXT,
	stableButtonText,
	stableConfirmText,
	tagLink,
	versionFor,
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

// ---- alpha builds ----

const SHA64 = "0123456789abcdef".repeat(4);

const goodPre = () => ({
	configured: true,
	workflow: "ci.yml",
	branch: "main",
	declared: "0.1.0",
	outcome: "allowed",
	message: "an alpha may be asked for",
	newest: { tag: "v0.1.0-alpha.23", commit: SHA },
	latest_request: {
		request_id: "r",
		commit: SHA,
		run_commit: SHA,
		version: "0.1.0",
		state: "published",
		run_id: 123,
		tag: "v0.1.0-alpha.23",
		republished: false,
	},
});

test("parsePreview reads the prerelease object, with 40 or 64 character commits", () => {
	const p = parsePreview({ ...good(), prerelease: goodPre() });
	expect(p?.prerelease).toEqual({
		configured: true,
		branch: "main",
		declared: "0.1.0",
		outcome: "allowed",
		newest: { tag: "v0.1.0-alpha.23", commit: SHA },
		latestRequest: {
			requestId: "r",
			commit: SHA,
			runCommit: SHA,
			version: "0.1.0",
			state: "published",
			runId: 123,
			tag: "v0.1.0-alpha.23",
			republished: false,
		},
	});
	const q = parsePreview({
		...good(),
		commit: SHA64,
		prerelease: {
			...goodPre(),
			newest: { tag: "v0.1.0-alpha.1", commit: SHA64 },
			latest_request: {
				...goodPre().latest_request,
				commit: SHA64,
				run_commit: null,
				run_id: null,
				tag: null,
				state: "dispatching",
			},
		},
	});
	expect(q?.prerelease?.newest?.commit).toBe(SHA64);
	expect(q?.prerelease?.latestRequest?.runCommit).toBeNull();
	expect(q?.prerelease?.latestRequest?.runId).toBeNull();
});

test("an absent or malformed prerelease gives null and leaves the stable card alone", () => {
	const stable = parsePreview(good());
	expect(stable?.prerelease).toBeNull();
	for (const bad of [
		null,
		[],
		"x",
		{ ...goodPre(), configured: "yes" },
		{ ...goodPre(), branch: 3 },
		{ ...goodPre(), outcome: "Bad Name" },
		{ ...goodPre(), declared: 5 },
		{ ...goodPre(), declared: "1".repeat(65) },
	]) {
		const p = parsePreview({ ...good(), prerelease: bad });
		expect(p, JSON.stringify(bad)).not.toBeNull();
		expect(p?.prerelease).toBeNull();
		expect({ ...p, prerelease: null }).toEqual(stable);
	}
});

test("a malformed newest or latest_request is null on its own", () => {
	for (const newest of [
		{ tag: "v1.0.0", commit: SHA },
		{ tag: "v0.1.0-alpha.1", commit: "abc" },
		{ tag: "v0.1.0-alpha.1", commit: SHA.toUpperCase() },
		"x",
		{},
	]) {
		const p = parsePreview({ ...good(), prerelease: { ...goodPre(), newest } });
		expect(p?.prerelease?.newest, JSON.stringify(newest)).toBeNull();
		expect(p?.prerelease?.latestRequest).not.toBeNull();
	}
	const lr = goodPre().latest_request;
	for (const bad of [
		"x",
		{ ...lr, request_id: 1 },
		{ ...lr, commit: "abc" },
		{ ...lr, run_commit: "abc" },
		{ ...lr, version: 3 },
		{ ...lr, state: "Bad State" },
		{ ...lr, run_id: 0 },
		{ ...lr, run_id: 1.5 },
		{ ...lr, run_id: 2 ** 53 },
		{ ...lr, run_id: "7" },
		{ ...lr, tag: 5 },
		{ ...lr, republished: "yes" },
	]) {
		const p = parsePreview({
			...good(),
			prerelease: { ...goodPre(), latest_request: bad },
		});
		expect(p?.prerelease?.latestRequest, JSON.stringify(bad)).toBeNull();
		expect(p?.prerelease?.newest).not.toBeNull();
	}
	// A missing republished counts as false.
	const { republished: _r, ...noRep } = lr;
	const p = parsePreview({
		...good(),
		prerelease: { ...goodPre(), latest_request: noRep },
	});
	expect(p?.prerelease?.latestRequest?.republished).toBe(false);
});

test("the hub's alpha message and workflow are never read", () => {
	const p = parsePreview({
		...good(),
		prerelease: {
			...goodPre(),
			message: "evil message",
			workflow: "evil.yml",
			run_url: "https://evil.example/run",
			tag_url: "https://evil.example/tag",
		},
	});
	expect(JSON.stringify(p)).not.toContain("evil");
});

// Every name and state the alpha code can send, read from prerelease.rs.
function alphaNames(src: {
	pre: string;
	file: string;
	release: string;
}): Set<string> {
	const names = new Set<string>();
	const add = (re: RegExp, text: string) => {
		for (const m of text.matchAll(re)) names.add(m[1] as string);
	};
	if (src.pre === "") return names;
	add(new RegExp(`"error":\\s*"(${NAMED})"`, "g"), src.pre);
	add(
		new RegExp(
			`check_failed\\(\\s*(?:StatusCode::[A-Z_]+,\\s*)?"(${NAMED})"`,
			"g",
		),
		src.pre,
	);
	// PrereleaseRefusal::name(): Variant => "name",
	const fn = /pub fn name\(self\) -> &'static str \{([\s\S]*?)\n {4}\}/.exec(
		src.pre,
	);
	add(new RegExp(`=>\\s*"(${NAMED})",`, "g"), fn?.[1] ?? "");
	// The version file's names, which PrereleaseRefusal::File passes on.
	const vf = /pub fn name\(self\) -> &'static str \{([\s\S]*?)\n {4}\}/.exec(
		src.file,
	);
	add(new RegExp(`=>\\s*"(version_file_${NAMED})",`, "g"), vf?.[1] ?? "");
	// bad_request() and database_unavailable() in release.rs, used here.
	if (
		/\bbad_request\(\)/.test(src.pre) &&
		/"error": "bad_request"/.test(src.release)
	) {
		names.add("bad_request");
	}
	if (
		/\bdatabase_unavailable\(/.test(src.pre) &&
		/"error": "unavailable"/.test(src.release)
	) {
		names.add("unavailable");
	}
	return names;
}

function alphaStates(pre: string): Set<string> {
	const out = new Set<string>();
	for (const c of ["LIVE", "FINAL"]) {
		const m = new RegExp(`const ${c}: &str = "\\(([^)]*)\\)";`).exec(pre);
		for (const x of (m?.[1] ?? "").matchAll(/'([a-z_]+)'/g)) {
			out.add(x[1] as string);
		}
	}
	return out;
}

const alphaSource = () => ({
	pre: read("prerelease.rs"),
	file: read("version_file.rs"),
	release: read("release.rs"),
});

test("the alpha scan finds the names and states it should", () => {
	const names = alphaNames(alphaSource());
	for (const n of [
		"head_moved",
		"dispatch_unknown",
		"dispatch_refused",
		"app_cannot_dispatch",
		"token_refused",
		"no_prerelease",
		"already_released",
		"version",
		"commit",
		"checks_failed",
		"version_file_missing",
		"request_id_reused",
		"under_way",
		"rate_limited",
		"github_not_set",
		"unknown_service",
		"github_unavailable",
		"bad_request",
		"unavailable",
	]) {
		expect(names.has(n), n).toBe(true);
	}
	const states = alphaStates(alphaSource().pre);
	for (const st of [
		"dispatching",
		"queued",
		"waiting",
		"running",
		"published",
		"not_published",
		"failed",
		"refused",
		"lost",
	]) {
		expect(states.has(st), st).toBe(true);
	}
	// A scan that reads nothing must fail, not pass.
	expect(alphaNames({ pre: "", file: "", release: "" }).size).toBe(0);
	expect(alphaStates("").size).toBe(0);
});

test("every alpha name and state has a fixed text", () => {
	const names = [...alphaNames(alphaSource())];
	expect(names.length).toBeGreaterThanOrEqual(20);
	expect(names.filter((n) => !PRERELEASE_REFUSAL_TEXT.has(n))).toEqual([]);
	const states = [...alphaStates(alphaSource().pre)];
	expect(states).toHaveLength(9);
	expect(states.filter((n) => !PRERELEASE_STATE_TEXT.has(n))).toEqual([]);
	for (const st of ALPHA_LIVE) expect(states).toContain(st);
	// Only names the hub sends, bar the step-up one.
	const extra = [...PRERELEASE_REFUSAL_TEXT.keys()].filter(
		(n) => !names.includes(n) && n !== "step_up_required",
	);
	expect(extra).toEqual([]);
});

test("'No run was started.' is never said where a run may have started", () => {
	for (const n of ["dispatch_unknown"]) {
		expect(alphaReasonText(n)).not.toContain("No run was started");
		expect(alphaReasonText(n)).toContain("may have started");
	}
	expect(PRERELEASE_STATE_TEXT.get("lost")).not.toContain("No run was started");
	expect(PRERELEASE_STATE_TEXT.get("lost")).toContain("may have started");
	expect(alphaReasonText("already_released")).toBe(
		"Declare the next version to publish alphas.",
	);
	expect(alphaReasonText("__proto__")).toBe("__proto__");
	expect(alphaReasonText("odd")).toBe("odd");
});

test("the alpha step-up texts have the keys of the shared ones", () => {
	expect(Object.keys(ALPHA_STEP_UP_TEXT).sort()).toEqual(
		Object.keys(STEP_UP_TEXT).sort(),
	);
	for (const v of Object.values(ALPHA_STEP_UP_TEXT)) {
		expect(v).toContain("No run was started.");
	}
});

test("runLink needs a good repository and a whole run id above 0", () => {
	expect(runLink("o/r", 123)).toBe("https://github.com/o/r/actions/runs/123");
	for (const id of [
		0,
		-1,
		1.5,
		Number.NaN,
		2 ** 53,
		Number.POSITIVE_INFINITY,
	]) {
		expect(runLink("o/r", id), String(id)).toBeNull();
	}
	for (const repo of [null, "o", "../r", "o/..", "o/r?x", "o/r/x", "o/r\n"]) {
		expect(runLink(repo, 5), String(repo)).toBeNull();
	}
});

test("alphaTagLink has its own strict rule, and tagLink stays stable-only", () => {
	const goodTags = ["v0.1.0-alpha.23", "0.1.0-alpha.0", "app-v10.0.2-beta.7"];
	for (const t of goodTags) {
		expect(alphaTagLink("o/r", t), t).toBe(
			`https://github.com/o/r/releases/tag/${t}`,
		);
		expect(tagLink("o/r", t), t).toBeNull();
	}
	const bad = [
		"v0.1.0-alpha.023",
		"v0.01.0-alpha.1",
		"v0.1.0-alpha",
		"v0.1.0-.1",
		"v0.1.0-alpha1.1",
		"v0.1.0-al1pha.1",
		`v0.1.0-${"a".repeat(21)}.1`,
		`${"a".repeat(33)}0.1.0-alpha.1`,
		`v0.1.0-alpha.${"1".repeat(52)}`,
		"v0.1.0-alpha.1?x=1",
		"v0.1.0-alpha.1#a",
		"v0.1.0-alpha.1/x",
		"v0.1.0-alpha.1/../x",
		"..",
		"v0.1.0-alpha.1+b",
		"v0.1.0-alpha.1.2",
		"",
		"v1.2.3",
		"1.2.3",
	];
	for (const t of bad) expect(alphaTagLink("o/r", t), t).toBeNull();
	expect(alphaTagLink(null, "v0.1.0-alpha.1")).toBeNull();
	expect(alphaTagLink("../r", "v0.1.0-alpha.1")).toBeNull();
	expect(alphaTagLink("o/r", `${"a".repeat(32)}0.1.0-alpha.1`)).not.toBeNull();
	expect(tagLink("o/r", "v1.2.3")).not.toBeNull();
	expect(alphaTagLink("o/r", "v1.2.3")).toBeNull();
});

test("the confirm and state texts are exact", () => {
	expect(
		alphaConfirmText("0.1.0", "main", `1a2b3c4d5e6f${"0".repeat(28)}`),
	).toBe("alpha of 0.1.0 from main at 1a2b3c4d5e6f");
	expect(builtOtherText("main", `fedcba9876543210${"0".repeat(24)}`)).toBe(
		"main moved before the run started; CI built fedcba987654",
	);
	expect(PRERELEASE_STATE_TEXT.get("waiting")).toBe(
		"The run is waiting for an approval on GitHub.",
	);
	expect(PRERELEASE_STATE_TEXT.get("failed")).toContain(
		"Re-run its failed jobs on GitHub, or land a commit: until then this commit's checks count as failed.",
	);
});

test("ref_refused has two texts, and only exactly 'ruleset' picks the first", () => {
	expect(refRefusedText("ruleset")).toBe(
		"GitHub refused the tag: a ruleset blocks it. Add the hub's GitHub App to the ruleset's bypass list.",
	);
	for (const r of [undefined, "Ruleset", "ruleset ", "other", ""]) {
		expect(refRefusedText(r), String(r)).toBe(
			"GitHub refused to create the tag's reference. If the repository has a tag ruleset, add the hub's GitHub App to its bypass list.",
		);
	}
});

// ---- the version bump (crates/hub/src/bump.rs) ----

// Every name the bump code can send, read from bump.rs.
function bumpNames(src: { bump: string; release: string }): Set<string> {
	const names = new Set<string>();
	const add = (re: RegExp, text: string) => {
		for (const m of text.matchAll(re)) names.add(m[1] as string);
	};
	if (src.bump === "") return names;
	add(new RegExp(`"error":\\s*"(${NAMED})"`, "g"), src.bump);
	add(
		new RegExp(
			`check_failed\\(\\s*(?:StatusCode::[A-Z_]+,\\s*)?"(${NAMED})"`,
			"g",
		),
		src.bump,
	);
	// BumpRefusal::name(): Variant => "name",
	const fn = /pub fn name\(self\) -> &'static str \{([\s\S]*?)\n {4}\}/.exec(
		src.bump,
	);
	add(new RegExp(`=>\\s*"(${NAMED})",`, "g"), fn?.[1] ?? "");
	// The job's failures sit in tuples in failure_answer, and only there.
	const start = src.bump.indexOf("fn failure_answer(");
	if (start >= 0) {
		const end = src.bump.indexOf("\n}\n", start);
		const body = src.bump.slice(start, end < 0 ? undefined : end);
		add(new RegExp(`StatusCode::[A-Z_]+,\\s*"(${NAMED})"`, "g"), body);
	}
	if (
		/\bbad_request\(\)/.test(src.bump) &&
		/"error": "bad_request"/.test(src.release)
	) {
		names.add("bad_request");
	}
	if (
		/\bdatabase_unavailable\(/.test(src.bump) &&
		/"error": "unavailable"/.test(src.release)
	) {
		names.add("unavailable");
	}
	return names;
}

function bumpStates(bump: string): Set<string> {
	return alphaStates(bump);
}

function bumpChecks(bump: string): Set<string> {
	const out = new Set<string>();
	const fn = /fn judge_checks\([\s\S]*?\n}\n/.exec(bump);
	for (const m of (fn?.[0] ?? "").matchAll(
		/return "([a-z]+)";|\n\s*"([a-z]+)"\n/g,
	)) {
		out.add((m[1] ?? m[2]) as string);
	}
	return out;
}

const bumpSource = () => ({
	bump: read("bump.rs"),
	release: read("release.rs"),
});

test("the bump scan finds the names, states and checks it should", () => {
	const names = bumpNames(bumpSource());
	for (const n of [
		"app_cannot_bump",
		"token_refused",
		"bump_refused",
		"commit_not_verified",
		"branch_exists",
		"branch_refused",
		"bump_unknown",
		"bump_mismatch",
		"pr_refused",
		"github_unavailable",
		"github_not_set",
		"unknown_service",
		"no_release",
		"under_way",
		"request_id_reused",
		"head_moved",
		"version",
		"bump_file",
		"bump_open",
		"not_offered",
		"rate_limited",
		"bad_request",
		"unavailable",
	]) {
		expect(names.has(n), n).toBe(true);
	}
	const states = bumpStates(bumpSource().bump);
	for (const st of ["opening", "open", "merged", "closed", "failed", "lost"]) {
		expect(states.has(st), st).toBe(true);
	}
	const checks = bumpChecks(bumpSource().bump);
	for (const c of ["pending", "passing", "failing"]) {
		expect(checks.has(c), c).toBe(true);
	}
	// A scan that reads nothing finds nothing.
	expect(bumpNames({ bump: "", release: "" }).size).toBe(0);
	expect(bumpStates("").size).toBe(0);
	expect(bumpChecks("").size).toBe(0);
});

test("every bump name, state and check value has a fixed text", () => {
	const names = [...bumpNames(bumpSource())];
	expect(names.filter((n) => !BUMP_REFUSAL_TEXT.has(n))).toEqual([]);
	const states = [...bumpStates(bumpSource().bump)];
	expect(states.filter((n) => !BUMP_STATE_TEXT.has(n))).toEqual([]);
	for (const st of BUMP_LIVE) expect(states).toContain(st);
	const checks = [...bumpChecks(bumpSource().bump)];
	expect(checks.filter((n) => !BUMP_CHECKS_TEXT.has(n))).toEqual([]);
	// Only names the hub sends, bar the step-up one.
	const extra = [...BUMP_REFUSAL_TEXT.keys()].filter(
		(n) => !names.includes(n) && n !== "step_up_required",
	);
	expect(extra).toEqual([]);
	expect(Object.keys(BUMP_STEP_UP_TEXT).sort()).toEqual(
		Object.keys(STEP_UP_TEXT).sort(),
	);
	expect(bumpReasonText("__proto__")).toBe("__proto__");
});

test("the texts say what was or was not made", () => {
	expect(bumpReasonText("app_cannot_bump")).toContain("Applications");
	expect(bumpReasonText("commit_not_verified")).toContain("planning thread");
	expect(bumpReasonText("bump_unknown")).toContain("may exist");
	expect(bumpReasonText("branch_exists")).toContain("Delete it on GitHub");
	expect(branchRefusedText("ruleset")).toBe(BRANCH_REFUSED_RULESET_TEXT);
	expect(branchRefusedText("Ruleset")).toBe(bumpReasonText("branch_refused"));
	expect(branchRefusedText(undefined)).toBe(bumpReasonText("branch_refused"));
});

const goodBump = () => ({
	files: [{ path: "Cargo.lock", kind: "cargo-lock" }],
	from: "0.5.0",
	offers: { patch: "0.5.1", minor: "0.6.0", major: "1.0.0" },
	can_ask: true,
	refusal: null,
	message: "evil",
	latest: {
		version: "0.5.1",
		branch: "release-bump/v0.5.1",
		state: "open",
		checks: "passing",
		head_changed: false,
		pr_number: 12,
		branch_left: false,
	},
});

test("parseBump reads a good object and never the message", () => {
	const b = parseBump(goodBump());
	expect(b).toEqual({
		files: [{ path: "Cargo.lock", kind: "cargo-lock" }],
		from: "0.5.0",
		offers: { patch: "0.5.1", minor: "0.6.0", major: "1.0.0" },
		canAsk: true,
		refusal: null,
		latest: {
			version: "0.5.1",
			branch: "release-bump/v0.5.1",
			state: "open",
			checks: "passing",
			headChanged: false,
			prNumber: 12,
			branchLeft: false,
		},
	});
	expect(JSON.stringify(b)).not.toContain("evil");
});

test("parseBump gives null for a missing or malformed object", () => {
	expect(parseBump(undefined)).toBeNull();
	expect(parseBump(null)).toBeNull();
	expect(parseBump([])).toBeNull();
	for (const m of [
		(o: Record<string, unknown>) => {
			o.from = "v0.5.0";
		},
		(o: Record<string, unknown>) => {
			o.from = "01.5.0";
		},
		(o: Record<string, unknown>) => {
			o.offers = { patch: "0.5.1", minor: "x", major: "1.0.0" };
		},
		(o: Record<string, unknown>) => {
			o.can_ask = "yes";
		},
		(o: Record<string, unknown>) => {
			o.refusal = "Bad Name";
		},
	]) {
		const o = goodBump() as Record<string, unknown>;
		m(o);
		expect(parseBump(o)).toBeNull();
	}
});

test("parseBump drops bad files and a bad latest on their own", () => {
	const o = goodBump() as Record<string, unknown>;
	o.files = [{ path: "a" }, { path: "uv.lock", kind: "uv-lock" }, 5];
	o.latest = { ...goodBump().latest, state: "Bad State" };
	expect(parseBump(o)).toMatchObject({
		files: [{ path: "uv.lock", kind: "uv-lock" }],
		latest: null,
	});
	for (const bad of [
		{ checks: "green" },
		{ pr_number: 0 },
		{ pr_number: 1.5 },
		{ head_changed: "no" },
		{ branch_left: 1 },
		{ branch: "x".repeat(101) },
	]) {
		const p = goodBump() as Record<string, unknown>;
		p.latest = { ...goodBump().latest, ...bad };
		expect(parseBump(p)?.latest, JSON.stringify(bad)).toBeNull();
	}
	const n = goodBump() as Record<string, unknown>;
	n.latest = { ...goodBump().latest, checks: null, pr_number: null };
	expect(parseBump(n)?.latest).toMatchObject({ checks: null, prNumber: null });
});

test("a preview takes bump and proposals.file, and drops a malformed file", () => {
	const raw = good() as Record<string, unknown>;
	raw.bump = goodBump();
	raw.proposals = {
		patch: "v0.4.1",
		minor: "v0.5.0",
		major: "v1.0.0",
		file: "v0.5.2",
	};
	const p = parsePreview(raw);
	expect(p?.bump?.from).toBe("0.5.0");
	expect(p?.proposals.file).toBe("v0.5.2");
	raw.proposals = {
		patch: "v0.4.1",
		minor: "v0.5.0",
		major: "v1.0.0",
		file: 5,
	};
	const q = parsePreview(raw);
	expect(q).not.toBeNull();
	expect(q?.proposals).toEqual({
		patch: "v0.4.1",
		minor: "v0.5.0",
		major: "v1.0.0",
	});
	expect(parsePreview(good())?.bump).toBeNull();
	raw.bump = { from: 1 };
	expect(parsePreview(raw)?.bump).toBeNull();
});

test("pullLink needs a good repository and a whole number above 0", () => {
	expect(pullLink("o/r", 7)).toBe("https://github.com/o/r/pull/7");
	for (const n of [0, -1, 1.5, Number.NaN, null, 2 ** 60]) {
		expect(pullLink("o/r", n), String(n)).toBeNull();
	}
	for (const r of ["..", "a/..", "o r/x", "o/r/x", "", null, "o/r?x"]) {
		expect(pullLink(r, 7), String(r)).toBeNull();
	}
});

test("the confirm text and the branch-left text", () => {
	expect(bumpConfirmText("ninja-admin", "0.5.4", "main", `${SHA}ffff`)).toBe(
		`Open a pull request that bumps ninja-admin to 0.5.4 from main at ${SHA.slice(0, 12)}?`,
	);
	expect(bumpBranchLeftText("release-bump/v0.5.4")).toContain(
		"release-bump/v0.5.4",
	);
	for (const b of [
		"evil",
		"release-bump/v1.2",
		"x release-bump/v1.2.3",
		undefined,
	]) {
		const text = bumpBranchLeftText(b);
		expect(text, String(b)).toMatch(/^The bump branch is left on GitHub\./);
		expect(text, String(b)).not.toContain("The branch the");
	}
});

describe("following a release (P3-04)", () => {
	const COMMIT = "a1".repeat(32);
	const stage = (
		name: string,
		state: string,
		extra: Record<string, unknown> = {},
	) => ({ name, state, ...extra });
	const body = (stages: unknown[]) => ({
		tag: "v1.2.3",
		commit: COMMIT,
		stages,
	});

	test("parseFollow reads the stages in the hub's order", () => {
		const f = parseFollow(
			body([
				stage("build", "success"),
				stage("published", "published", { files: ["a", "b", "c"] }),
				stage("staging", "live", { version: "v1.2.3" }),
				stage("smoke", "failed", {
					run_url: "https://github.com/O/r/actions/runs/7",
				}),
				stage("production", "refused", { refusal: "not_passed_staging" }),
			]),
		);
		expect(f?.stages.map((s) => s.name)).toEqual([
			"build",
			"published",
			"staging",
			"smoke",
			"production",
		]);
		expect(f?.stages[1].files).toEqual(["a", "b", "c"]);
		expect(f?.stages[3].runUrl).toBe("https://github.com/O/r/actions/runs/7");
		expect(f?.stages[4].refusal).toBe("not_passed_staging");
	});

	test("parseFollow drops unknown stage names and shows unknown states as unknown", () => {
		const f = parseFollow(
			body([
				stage("__proto__", "success"),
				stage("deploy", "success"),
				stage("build", "exploded"),
				stage("smoke", 5 as unknown as string),
			]),
		);
		expect(f?.stages.map((s) => [s.name, s.state])).toEqual([
			["build", "unknown"],
			["smoke", "unknown"],
		]);
	});

	test("parseFollow refuses a malformed whole", () => {
		for (const v of [
			null,
			[],
			"x",
			{ tag: "v1.2.3", commit: COMMIT },
			{ tag: "", commit: COMMIT, stages: [] },
			{ tag: "v1.2.3", commit: "short", stages: [] },
		]) {
			expect(parseFollow(v)).toBeNull();
		}
		// A refusal that is not a plain name is not kept.
		const f = parseFollow(
			body([stage("production", "refused", { refusal: "<b>x</b>" })]),
		);
		expect(f?.stages[0].refusal).toBeNull();
	});

	test("the preview carries the follow, or null", () => {
		expect(parseFollow(undefined)).toBeNull();
		expect(followLive(null)).toBe(false);
	});

	test("every stage and state has a fixed text", () => {
		const t = (name: string, state: string, extra = {}) => {
			const f = parseFollow(body([stage(name, state, extra)]));
			return followText((f as Follow).stages[0], "v1.2.3");
		};
		expect(t("build", "queued")).toBe("Build: queued");
		expect(t("build", "running")).toBe("Build: running");
		expect(t("build", "success")).toBe("Build: success");
		expect(t("build", "not_found_yet")).toBe("Build: not started yet");
		expect(t("build", "failed")).toBe("Build failed");
		expect(t("published", "published", { files: ["a", "b", "c"] })).toBe(
			"Published: 3 files",
		);
		expect(t("published", "published", { files: ["a"] })).toBe(
			"Published: 1 file",
		);
		expect(t("published", "draft")).toBe("Published: draft");
		expect(t("published", "no_assets")).toBe("Published: no files yet");
		expect(t("published", "not_found_yet")).toBe("Published: not yet");
		expect(t("staging", "live")).toBe("Staging: v1.2.3 live");
		expect(t("staging", "deploying")).toBe("Staging: deploying v1.2.3");
		expect(t("staging", "waiting")).toBe("Staging: waiting");
		expect(t("staging", "failed")).toBe("Staging failed");
		expect(t("smoke", "passed")).toBe("Smoke: passed");
		expect(t("smoke", "running")).toBe("Smoke: running");
		expect(t("smoke", "waiting")).toBe("Smoke: waiting");
		expect(t("smoke", "failed")).toBe("Smoke failed");
		expect(t("production", "waiting")).toBe("Production: waiting");
		expect(t("production", "ready")).toBe("Production: ready to deploy");
		expect(t("production", "live")).toBe("Production: v1.2.3 live");
		expect(t("production", "refused")).toBe("Production: not offered");
		for (const n of ["build", "published", "staging", "smoke", "production"]) {
			expect(t(n, "skipped")).toBe(
				`${n[0].toUpperCase()}${n.slice(1)}: skipped`,
			);
			expect(t(n, "unknown")).toBe(
				`${n[0].toUpperCase()}${n.slice(1)}: unknown`,
			);
		}
	});

	test("the follow is live while a stage is moving, and not otherwise", () => {
		const live = (states: [string, string][]) =>
			followLive(parseFollow(body(states.map(([n, s]) => stage(n, s)))));
		for (const [n, s] of [
			["build", "not_found_yet"],
			["build", "queued"],
			["build", "running"],
			["published", "draft"],
			["published", "no_assets"],
			["staging", "waiting"],
			["staging", "deploying"],
			["smoke", "waiting"],
			["production", "waiting"],
		] as [string, string][]) {
			expect(live([[n, s]]), `${n} ${s}`).toBe(true);
		}
		for (const [n, s] of [
			["build", "success"],
			["build", "failed"],
			["build", "skipped"],
			["build", "unknown"],
			["published", "published"],
			["staging", "live"],
			["staging", "failed"],
			["smoke", "passed"],
			["smoke", "failed"],
			["production", "ready"],
			["production", "live"],
			["production", "refused"],
		] as [string, string][]) {
			expect(live([[n, s]]), `${n} ${s}`).toBe(false);
		}
	});

	test("parseFollow keeps only the first stage of each name", () => {
		const f = parseFollow(
			body([stage("build", "running"), stage("build", "success")]),
		);
		expect(f?.stages.map((s) => [s.name, s.state])).toEqual([
			["build", "running"],
		]);
	});

	test("the deploy button id is built from the service and environment", () => {
		expect(deployButtonId("kage-api", "prod")).toBe("deploy-kage-api-prod");
	});
});

describe("the stable release's words and version", () => {
	const preview = (proposals: Record<string, string>) =>
		({ proposals }) as unknown as Parameters<typeof versionFor>[0];

	test("the version is the choice's whole tag, and a gone file choice is patch", () => {
		const p = preview({ patch: "v0.4.1", minor: "v0.5.0", major: "v1.0.0" });
		expect(versionFor(p, "patch")).toBe("v0.4.1");
		expect(versionFor(p, "minor")).toBe("v0.5.0");
		expect(versionFor(p, "major")).toBe("v1.0.0");
		expect(versionFor(p, "file")).toBe("v0.4.1");
		expect(
			versionFor(preview({ patch: "v0.4.1", file: "v0.6.0" }), "file"),
		).toBe("v0.6.0");
	});

	test("the button, the question and the warning say it is stable", () => {
		expect(stableButtonText("v0.4.1")).toBe("Publish stable v0.4.1");
		expect(stableConfirmText("ninja-admin", "v0.4.1", SHA)).toBe(
			`Publish stable v0.4.1 of ninja-admin at commit ${SHA}?`,
		);
		expect(NOT_ALPHA_TEXT).toBe("This is a stable release, not an alpha.");
	});
});
