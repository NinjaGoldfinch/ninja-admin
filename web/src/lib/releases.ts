// The release page's logic, with no DOM so node tests can run it. The names,
// fields and states are the hub's own (crates/hub/src/release.rs) and are
// Proposed in docs/ARCHITECTURE.md. Every text is fixed and keyed by name. The
// hub's `message` and `tag_url` are never read: the texts are ours, and the
// link is built from the preview's repository.

import type { BumpBody, PrereleaseBody, ReleaseBody } from "./releaseRequest";

export const NOTES_MAX = 8000;

export type NotGreen = {
	name: string;
	kind: "check_run" | "status";
	state: "failed" | "pending";
};

export type Commit = { sha: string; title: string };

export type Outcome = {
	version: string;
	outcome: string;
	fileMatches: boolean | null;
};

export type LatestRequest = {
	requestId: string;
	tag: string;
	state: string;
	notesState: string;
};

export type PrereleaseRequest = {
	requestId: string;
	commit: string;
	// The commit the run built, once known.
	runCommit: string | null;
	version: string;
	state: string;
	runId: number | null;
	tag: string | null;
	republished: boolean;
};

export type Prerelease = {
	configured: boolean;
	branch: string;
	declared: string | null;
	outcome: string;
	newest: { tag: string; commit: string } | null;
	latestRequest: PrereleaseRequest | null;
};

export type Preview = {
	service: string;
	repo: string;
	signingSet: boolean;
	defaultBranch: string;
	commit: string;
	latestStable: string | null;
	commits: Commit[] | null;
	commitsTotal: number | null;
	commitsCut: boolean;
	notGreen: NotGreen[];
	notGreenCut: boolean;
	versionFile: {
		path: string;
		kind: string;
		value: string | null;
		valueCut: boolean;
		refusal: string | null;
	};
	// `file` is the tag of the version file's own version, when the hub offers
	// it as a fourth choice.
	proposals: { patch: string; minor: string; major: string; file?: string };
	results: Outcome[];
	latestRequest: LatestRequest | null;
	// Null when the hub sent none or a malformed one. Never a reason to drop
	// the stable card.
	prerelease: Prerelease | null;
	// Null when the hub sent none or a malformed one (a hub older than the bump
	// write path): the card then shows no bump section.
	bump: Bump | null;
	// Null when the hub sent none (no panel release is tagged) or a malformed one.
	follow: Follow | null;
};

export type BumpFile = { path: string; kind: string };

export type BumpLatest = {
	version: string;
	branch: string;
	state: string;
	checks: "pending" | "passing" | "failing" | null;
	headChanged: boolean;
	prNumber: number | null;
	branchLeft: boolean;
};

export type Bump = {
	files: BumpFile[];
	from: string;
	offers: { patch: string; minor: string; major: string };
	canAsk: boolean;
	refusal: string | null;
	latest: BumpLatest | null;
};

const NAME = /^[a-z][a-z0-9_]{0,39}$/;
const COMMIT = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;

const rec = (v: unknown): Record<string, unknown> | null =>
	typeof v === "object" && v !== null && !Array.isArray(v)
		? (v as Record<string, unknown>)
		: null;
const str = (v: unknown): string | null => (typeof v === "string" ? v : null);
const tagStr = (v: unknown): string | null =>
	typeof v === "string" && v.length >= 1 && v.length <= 64 ? v : null;

function parseNotGreen(v: unknown): NotGreen[] {
	if (!Array.isArray(v)) return [];
	const out: NotGreen[] = [];
	for (const e of v) {
		const o = rec(e);
		const name = str(o?.name);
		const kind = o?.kind;
		const state = o?.state;
		if (
			name !== null &&
			(kind === "check_run" || kind === "status") &&
			(state === "failed" || state === "pending")
		) {
			out.push({ name, kind, state });
		}
	}
	return out;
}

function parseCommits(v: unknown): Commit[] | null {
	if (!Array.isArray(v)) return null;
	const out: Commit[] = [];
	for (const e of v) {
		const o = rec(e);
		const sha = str(o?.sha);
		const title = str(o?.title);
		if (sha !== null && title !== null) out.push({ sha, title });
	}
	return out;
}

function parseResults(v: unknown): Outcome[] {
	if (!Array.isArray(v)) return [];
	const out: Outcome[] = [];
	for (const e of v) {
		const o = rec(e);
		const version = tagStr(o?.version);
		const outcome = o?.outcome;
		const fm = o?.file_matches;
		if (
			version !== null &&
			typeof outcome === "string" &&
			NAME.test(outcome) &&
			(typeof fm === "boolean" || fm === null || fm === undefined)
		) {
			out.push({ version, outcome, fileMatches: fm ?? null });
		}
	}
	return out;
}

function parseLatest(v: unknown): LatestRequest | null {
	const o = rec(v);
	if (o === null) return null;
	const requestId = str(o.request_id);
	const tag = str(o.tag);
	const state = str(o.state);
	const notesState = str(o.notes_state);
	if (
		requestId === null ||
		tag === null ||
		state === null ||
		notesState === null
	) {
		return null;
	}
	return { requestId, tag, state, notesState };
}

const fullCommit = (v: unknown): string | null =>
	typeof v === "string" && COMMIT.test(v) ? v : null;

function parseNewest(v: unknown): Prerelease["newest"] {
	const o = rec(v);
	const tag = str(o?.tag);
	const commit = fullCommit(o?.commit);
	if (tag === null || commit === null || !ALPHA_TAG.test(tag)) return null;
	if (tag.length > 64) return null;
	return { tag, commit };
}

function parsePrereleaseRequest(v: unknown): PrereleaseRequest | null {
	const o = rec(v);
	if (o === null) return null;
	const requestId = str(o.request_id);
	const commit = fullCommit(o.commit);
	const runCommit = o.run_commit === null ? null : fullCommit(o.run_commit);
	const version = tagStr(o.version);
	const state = str(o.state);
	const runId = o.run_id;
	const tag = o.tag === null ? null : tagStr(o.tag);
	const rep = o.republished;
	if (
		requestId === null ||
		commit === null ||
		(o.run_commit !== null && runCommit === null) ||
		version === null ||
		state === null ||
		!NAME.test(state) ||
		(runId !== null &&
			!(
				typeof runId === "number" &&
				Number.isSafeInteger(runId) &&
				runId > 0
			)) ||
		(o.tag !== null && tag === null) ||
		(rep !== undefined && typeof rep !== "boolean")
	) {
		return null;
	}
	return {
		requestId,
		commit,
		runCommit,
		version,
		state,
		runId: runId === null || runId === undefined ? null : (runId as number),
		tag,
		republished: rep === true,
	};
}

// The preview's `prerelease` object. The hub's `message` and `workflow` are
// never read. A malformed `newest` or `latest_request` becomes null on its own.
export function parsePrerelease(v: unknown): Prerelease | null {
	const o = rec(v);
	if (o === null) return null;
	const branch = str(o.branch);
	const outcome = str(o.outcome);
	const declared = o.declared;
	if (
		typeof o.configured !== "boolean" ||
		branch === null ||
		outcome === null ||
		!NAME.test(outcome) ||
		(declared !== null &&
			declared !== undefined &&
			(typeof declared !== "string" || declared.length > 64))
	) {
		return null;
	}
	return {
		configured: o.configured,
		branch,
		declared: declared ?? null,
		outcome,
		newest: parseNewest(o.newest),
		latestRequest: parsePrereleaseRequest(o.latest_request),
	};
}

const PLAIN = /^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/;
const plain = (v: unknown): string | null =>
	typeof v === "string" && v.length <= 40 && PLAIN.test(v) ? v : null;
const BUMP_CHECKS = new Set(["pending", "passing", "failing"]);

function parseBumpLatest(v: unknown): BumpLatest | null {
	const o = rec(v);
	if (o === null) return null;
	const version = plain(o.version);
	const branch = str(o.branch);
	const state = str(o.state);
	const checks = o.checks;
	const pr = o.pr_number;
	if (
		version === null ||
		branch === null ||
		branch.length > 100 ||
		state === null ||
		!NAME.test(state) ||
		!(
			checks === null ||
			(typeof checks === "string" && BUMP_CHECKS.has(checks))
		) ||
		!(
			pr === null ||
			(typeof pr === "number" && Number.isSafeInteger(pr) && pr > 0)
		) ||
		typeof o.head_changed !== "boolean" ||
		typeof o.branch_left !== "boolean"
	) {
		return null;
	}
	return {
		version,
		branch,
		state,
		checks: checks as BumpLatest["checks"],
		headChanged: o.head_changed,
		prNumber: pr,
		branchLeft: o.branch_left,
	};
}

// The preview's `bump` object. `message` is never read. Malformed `files`
// entries are dropped, and a malformed `latest` becomes null on its own.
export function parseBump(v: unknown): Bump | null {
	const o = rec(v);
	if (o === null) return null;
	const from = plain(o.from);
	const offers = rec(o.offers);
	const patch = plain(offers?.patch);
	const minor = plain(offers?.minor);
	const major = plain(offers?.major);
	const refusal = o.refusal;
	if (
		from === null ||
		patch === null ||
		minor === null ||
		major === null ||
		typeof o.can_ask !== "boolean" ||
		!(refusal === null || (typeof refusal === "string" && NAME.test(refusal)))
	) {
		return null;
	}
	const files: BumpFile[] = [];
	if (Array.isArray(o.files)) {
		for (const e of o.files) {
			const f = rec(e);
			const path = str(f?.path);
			const kind = str(f?.kind);
			if (
				path !== null &&
				path.length <= 200 &&
				kind !== null &&
				NAME_KIND.test(kind)
			) {
				files.push({ path, kind });
			}
		}
	}
	return {
		files,
		from,
		offers: { patch, minor, major },
		canAsk: o.can_ask,
		refusal: refusal as string | null,
		latest: parseBumpLatest(o.latest),
	};
}

const NAME_KIND = /^[a-z][a-z0-9_-]{0,39}$/;

// The hub's preview, checked field by field. A malformed top level gives null,
// and a malformed entry in a list is dropped.
export function parsePreview(raw: unknown): Preview | null {
	const o = rec(raw);
	if (o === null) return null;
	const service = str(o.service);
	const repo = str(o.repo);
	const branch = str(o.default_branch);
	const commit = str(o.commit);
	if (
		service === null ||
		repo === null ||
		branch === null ||
		commit === null ||
		!COMMIT.test(commit) ||
		typeof o.signing_set !== "boolean"
	) {
		return null;
	}
	const latest = o.latest_stable;
	if (latest !== null && typeof latest !== "string") return null;
	const checks = rec(o.checks);
	const vf = rec(o.version_file);
	const props = rec(o.proposals);
	if (checks === null || vf === null || props === null) return null;
	const path = str(vf.path);
	const kind = str(vf.kind);
	const value = vf.value;
	const refusal = vf.refusal;
	const patch = tagStr(props.patch);
	const minor = tagStr(props.minor);
	const major = tagStr(props.major);
	// A malformed `file` is left out; the preview is kept.
	const file = tagStr(props.file);
	if (
		path === null ||
		kind === null ||
		(value !== null && typeof value !== "string") ||
		(refusal !== null &&
			(typeof refusal !== "string" || !NAME.test(refusal))) ||
		patch === null ||
		minor === null ||
		major === null
	) {
		return null;
	}
	const total = o.commits_total;
	return {
		service,
		repo,
		signingSet: o.signing_set,
		defaultBranch: branch,
		commit,
		latestStable: latest,
		commits: parseCommits(o.commits),
		commitsTotal:
			typeof total === "number" && Number.isSafeInteger(total) ? total : null,
		commitsCut: o.commits_cut === true,
		notGreen: parseNotGreen(checks.not_green),
		notGreenCut: checks.not_green_cut === true,
		versionFile: {
			path,
			kind,
			value,
			valueCut: vf.value_cut === true,
			refusal,
		},
		proposals:
			file === null ? { patch, minor, major } : { patch, minor, major, file },
		results: parseResults(o.results),
		latestRequest: parseLatest(o.latest_request),
		prerelease: parsePrerelease(o.prerelease),
		bump: parseBump(o.bump),
		follow: parseFollow(o.follow),
	};
}

export const SIGNING_NOT_SET_TEXT =
	'The hub\'s release signing key is not set up yet. See "Releases from the panel" in docs/DEPLOY.md.';

// What the hub can answer, by name. A Map, so a name such as `__proto__` is
// not found and shows as itself.
export const RELEASE_REFUSAL_TEXT: ReadonlyMap<string, string> = new Map([
	// The rules (release_rules.rs).
	[
		"no_release",
		"This service is not switched on for releases from the panel.",
	],
	[
		"version",
		"The version is not the tag pattern's prefix followed by MAJOR.MINOR.PATCH.",
	],
	["tag_exists", "A tag of that name already exists."],
	["not_higher", "The version must be higher than the latest stable tag."],
	["commit", "The commit must be a full commit id, with its own statuses."],
	["not_on_default_branch", "The commit is not on the default branch."],
	["checks_failed", "A check on the commit has failed."],
	["checks_pending", "A check on the commit has not finished."],
	["checks_missing", "A required check has not reported, or no check has run."],
	// The version file (version_file.rs).
	[
		"version_file_missing",
		"The version file, the commit or the repository was not found.",
	],
	["version_file_too_large", "The version file is too large to read."],
	["version_file_not_utf8", "The version file is not UTF-8 text."],
	["version_file_unparseable", "The version file could not be parsed."],
	["version_file_no_version", "The version file has no usable version."],
	[
		"version_file_ambiguous",
		"The version file holds two different versions, so it is not clear which one counts.",
	],
	[
		"version_mismatch",
		"The version does not match the version in the version file.",
	],
	// The routes' own answers.
	["bad_request", "The hub did not accept the request. No tag was made."],
	[
		"step_up_required",
		"The hub asks for a fresh passkey check. No tag was made.",
	],
	[
		"request_id_reused",
		"That request id was used for a different release. No tag was made.",
	],
	[
		"under_way",
		"The first request for this release is still under way on GitHub.",
	],
	[
		"rate_limited",
		"The hub is asking GitHub too often. Wait a minute and try again.",
	],
	["signing_not_set", SIGNING_NOT_SET_TEXT],
	["github_not_set", "The hub has no GitHub access set up."],
	["unknown_service", "The hub does not know this service."],
	["github_unavailable", "GitHub did not answer. No tag was made."],
	[
		"version_file_unread",
		"The version file could not be read just now. No tag was made.",
	],
	[
		"app_cannot_tag",
		"The hub's GitHub App cannot create tags yet. No tag was made.",
	],
	[
		"token_refused",
		"GitHub refused the hub's short-lived token. No tag was made.",
	],
	["tag_refused", "GitHub refused to create the tag. No tag was made."],
	[
		"tag_not_verified",
		"GitHub did not verify the tag's signature. No tag was made.",
	],
	[
		"ref_refused",
		"GitHub refused to create the tag's reference. If the repository has a tag ruleset, add the hub's GitHub App to its bypass list.",
	],
	[
		"ref_unknown",
		"GitHub did not say whether the tag was made. The hub is looking.",
	],
	["tag_lost", "No tag was found on GitHub for this request."],
	["unavailable", "The hub's database is not available. Try again."],
]);

export const REF_REFUSED_RULESET_TEXT =
	"GitHub refused the tag: a ruleset blocks it. Add the hub's GitHub App to the ruleset's bypass list.";

// The text for a ref_refused answer: the ruleset one only for exactly `ruleset`.
export function refRefusedText(reason: string | undefined): string {
	return reason === "ruleset"
		? REF_REFUSED_RULESET_TEXT
		: releaseReasonText("ref_refused");
}

// A name the page does not know shows as itself, as text.
export function releaseReasonText(name: string): string {
	return RELEASE_REFUSAL_TEXT.get(name) ?? name;
}

// What a failed preview read says. The POST keeps its own texts.
export const PREVIEW_READ_TEXT: ReadonlyMap<string, string> = new Map([
	["github_unavailable", "GitHub did not answer in time. Try Refresh."],
	["rate_limited", "Too many checks in the last minute. Try again shortly."],
]);

export function previewReasonText(name: string): string {
	return PREVIEW_READ_TEXT.get(name) ?? releaseReasonText(name);
}

// HH:MM:SS in local time.
export function clockTime(d: Date): string {
	const two = (n: number) => String(n).padStart(2, "0");
	return `${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
}

// A failed re-read of a card that has data: when the data was read.
export function lastReadText(at: Date, text: string): string {
	return `Last read ${clockTime(at)}. ${text}`;
}

// The fixed `reason` the hub gives with tag_not_verified.
export const TAG_NOT_VERIFIED_REASON_TEXT: ReadonlyMap<string, string> =
	new Map([
		[
			"unknown_key",
			"The signing key is not registered on GitHub as a Signing key. No tag was made.",
		],
		[
			"bad_email",
			"The tagger email is not a verified email of the account that holds the signing key. No tag was made.",
		],
		[
			"unverified_email",
			"The tagger email is not a verified email of the account that holds the signing key. No tag was made.",
		],
		[
			"no_user",
			"The tagger email is not a verified email of the account that holds the signing key. No tag was made.",
		],
		[
			"gpgverify_error",
			"GitHub could not check the signature just now. No tag was made. Try again.",
		],
		[
			"gpgverify_unavailable",
			"GitHub could not check the signature just now. No tag was made. Try again.",
		],
	]);

export function notVerifiedText(reason: string | undefined): string {
	return (
		(reason === undefined
			? undefined
			: TAG_NOT_VERIFIED_REASON_TEXT.get(reason)) ??
		releaseReasonText("tag_not_verified")
	);
}

// The same keys as STEP_UP_TEXT, for a release.
export const RELEASE_STEP_UP_TEXT = {
	refused: "The passkey check was refused. No tag was made.",
	cancelled: "The passkey request was cancelled or timed out. No tag was made.",
	limited:
		"Too many attempts. Wait a few minutes and try again. No tag was made.",
	failed: "The passkey check failed. No tag was made.",
	still_needed: "The hub still asks for a passkey check. No tag was made.",
} as const;

export const REQUEST_STATE_TEXT: ReadonlyMap<string, string> = new Map([
	["tagging", "The tag is being made on GitHub."],
	["tagged", "Tag created on GitHub."],
	["refused", "The release was refused. No tag was made."],
	[
		"unconfirmed",
		"GitHub did not say whether the tag was made. The hub is looking.",
	],
	["lost", "No tag was found on GitHub for this request."],
]);

export const NOTES_STATE_TEXT: ReadonlyMap<string, string> = new Map([
	["none", "No notes."],
	["pending", "The notes will be added to the GitHub release once it exists."],
	["added", "The notes were added to the GitHub release."],
	["given_up", "The hub gave up adding the notes to the GitHub release."],
]);

export const requestStateText = (state: string): string =>
	REQUEST_STATE_TEXT.get(state) ?? state;
export const notesStateText = (state: string): string =>
	NOTES_STATE_TEXT.get(state) ?? state;

export const FOLLOWING = new Set(["tagging", "unconfirmed"]);

const REPO = /^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
// A prefix of 0 to 32 of letters, digits, - and _, then MAJOR.MINOR.PATCH.
const TAG =
	/^[A-Za-z0-9_-]{0,32}(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/;

const ALPHA_TAG =
	/^[A-Za-z0-9_-]{0,32}(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)-[A-Za-z]{1,20}\.(?:0|[1-9][0-9]*)$/;

// The link to a tag, built for this repository only. The hub's own `tag_url`
// is never used.
function goodRepo(repo: string | null): repo is string {
	if (repo === null || !REPO.test(repo)) return false;
	return !repo.split("/").some((p) => p === "." || p === "..");
}

export function tagLink(repo: string | null, tag: string): string | null {
	if (!goodRepo(repo)) return null;
	if (tag.length < 1 || tag.length > 64 || !TAG.test(tag)) return null;
	return `https://github.com/${repo}/releases/tag/${tag}`;
}

// The link to a run: a whole run id above 0 only.
export function runLink(repo: string | null, runId: number): string | null {
	if (!goodRepo(repo)) return null;
	if (!Number.isSafeInteger(runId) || runId <= 0) return null;
	return `https://github.com/${repo}/actions/runs/${runId}`;
}

// The link to an alpha's release: the prefix, MAJOR.MINOR.PATCH, a dash, a
// label of letters, a dot and a number. Stable tags have their own link.
export function alphaTagLink(repo: string | null, tag: string): string | null {
	if (!goodRepo(repo)) return null;
	if (tag.length < 1 || tag.length > 64 || !ALPHA_TAG.test(tag)) return null;
	return `https://github.com/${repo}/releases/tag/${tag}`;
}

// The link to a pull request: a whole number above 0 only, never text GitHub
// sent.
export function pullLink(repo: string | null, n: number | null): string | null {
	if (!goodRepo(repo)) return null;
	if (n === null || !Number.isSafeInteger(n) || n <= 0) return null;
	return `https://github.com/${repo}/pull/${n}`;
}

export function alphaConfirmText(
	version: string,
	branch: string,
	commit: string,
): string {
	return `alpha of ${version} from ${branch} at ${commit.slice(0, 12)}`;
}

export type CleanNotes = {
	ok: boolean;
	// The exact text to send, or null for no notes.
	text: string | null;
	// Code points of the text after cleaning.
	count: number;
};

// The text the page sends, as the hub will accept it: every carriage return
// goes, any other control character but a line feed and a tab is refused, the
// white space at the end goes, and the code points are counted.
export function cleanNotes(raw: string): CleanNotes {
	const noCr = raw.replace(/\r/g, "");
	if (/(?![\n\t])\p{Cc}/u.test(noCr)) {
		return { ok: false, text: null, count: [...noCr].length };
	}
	const text = noCr.replace(/\p{White_Space}+$/u, "");
	const count = [...text].length;
	if (count > NOTES_MAX) return { ok: false, text: null, count };
	return { ok: true, text: text === "" ? null : text, count };
}

export const NOTES_REFUSED_TEXT =
	"The notes hold a control character other than a line feed or a tab, or are over 8000 characters.";

// ---- alpha builds from the panel (crates/hub/src/prerelease.rs) ----

const NO_RUN = "No run was started.";

// What the alpha POST and the preview's `outcome` can say, by name.
export const PRERELEASE_REFUSAL_TEXT: ReadonlyMap<string, string> = new Map([
	[
		"no_prerelease",
		"This service is not switched on for alpha builds from the panel.",
	],
	[
		"version",
		"The declared version is not three plain numbers, such as 0.1.0.",
	],
	["already_released", "Declare the next version to publish alphas."],
	[
		"commit",
		"The head of the default branch is not the commit the checks are for.",
	],
	["head_moved", `The default branch moved. ${NO_RUN} Refresh and try again.`],
	["checks_failed", "A check on the commit has failed."],
	["checks_pending", "A check on the commit has not finished."],
	["checks_missing", "A required check has not reported, or no check has run."],
	["version_file_missing", releaseReasonText("version_file_missing")],
	["version_file_too_large", releaseReasonText("version_file_too_large")],
	["version_file_not_utf8", releaseReasonText("version_file_not_utf8")],
	["version_file_unparseable", releaseReasonText("version_file_unparseable")],
	["version_file_no_version", releaseReasonText("version_file_no_version")],
	["version_file_ambiguous", releaseReasonText("version_file_ambiguous")],
	["bad_request", `The hub did not accept the request. ${NO_RUN}`],
	["step_up_required", `The hub asks for a fresh passkey check. ${NO_RUN}`],
	[
		"request_id_reused",
		`That request id was used for a different alpha. ${NO_RUN}`,
	],
	[
		"under_way",
		`An alpha run for this service is already under way. ${NO_RUN}`,
	],
	[
		"rate_limited",
		`The hub is asking GitHub too often. ${NO_RUN} Wait a minute and try again.`,
	],
	["github_not_set", `The hub has no GitHub access set up. ${NO_RUN}`],
	["unknown_service", `The hub does not know this service. ${NO_RUN}`],
	["github_unavailable", `GitHub did not answer. ${NO_RUN}`],
	["unavailable", `The hub's database is not available. ${NO_RUN} Try again.`],
	[
		"app_cannot_dispatch",
		`The hub's GitHub App cannot start workflows yet. ${NO_RUN}`,
	],
	["token_refused", `GitHub refused the hub's short-lived token. ${NO_RUN}`],
	[
		"dispatch_refused",
		`GitHub refused to start the workflow. ${NO_RUN} Nothing was retried.`,
	],
	[
		"dispatch_unknown",
		"GitHub did not say whether the run was started. A run may have started: look at the Actions page.",
	],
]);

export function alphaReasonText(name: string): string {
	return PRERELEASE_REFUSAL_TEXT.get(name) ?? name;
}

// The same keys as STEP_UP_TEXT, for an alpha.
export const ALPHA_STEP_UP_TEXT = {
	refused: `The passkey check was refused. ${NO_RUN}`,
	cancelled: `The passkey request was cancelled or timed out. ${NO_RUN}`,
	limited: `Too many attempts. Wait a few minutes and try again. ${NO_RUN}`,
	failed: `The passkey check failed. ${NO_RUN}`,
	still_needed: `The hub still asks for a passkey check. ${NO_RUN}`,
} as const;

export const PRERELEASE_STATE_TEXT: ReadonlyMap<string, string> = new Map([
	["dispatching", "The hub is asking GitHub to start the run."],
	["queued", "The run is queued on GitHub."],
	["waiting", "The run is waiting for an approval on GitHub."],
	["running", "The run is running on GitHub."],
	["published", "The alpha is published."],
	[
		"not_published",
		"The run finished without publishing an alpha. Open the run.",
	],
	[
		"failed",
		"The run failed. Re-run its failed jobs on GitHub, or land a commit: until then this commit's checks count as failed.",
	],
	["refused", `The alpha was refused. ${NO_RUN}`],
	[
		"lost",
		"The hub lost track of the run. A run may have started: look at the Actions page.",
	],
]);

export const prereleaseStateText = (state: string): string =>
	PRERELEASE_STATE_TEXT.get(state) ?? state;

export const ALPHA_LIVE = new Set([
	"dispatching",
	"queued",
	"waiting",
	"running",
]);

export const PUBLISHED_AGAIN_TEXT =
	"Built again; no new files were published. This commit already had this alpha.";

export function builtOtherText(branch: string, runCommit: string): string {
	return `${branch} moved before the run started; CI built ${runCommit.slice(0, 12)}`;
}

export const ALPHA_WAITING_TEXT =
	"Still waiting for the run. Press Refresh to look again.";

// ---- the version bump pull request (crates/hub/src/bump.rs) ----

const NO_BUMP = "No pull request was opened.";

// What the bump POST and the preview's `refusal` can say, by name.
export const BUMP_REFUSAL_TEXT: ReadonlyMap<string, string> = new Map([
	["bad_request", `The hub did not accept the request. ${NO_BUMP}`],
	["step_up_required", `The hub asks for a fresh passkey check. ${NO_BUMP}`],
	["github_not_set", `The hub has no GitHub access set up. ${NO_BUMP}`],
	["unknown_service", `The hub does not know this service. ${NO_BUMP}`],
	[
		"no_release",
		`This service is not switched on for releases from the panel. ${NO_BUMP}`,
	],
	[
		"under_way",
		`A bump request for this service is already under way. ${NO_BUMP}`,
	],
	[
		"request_id_reused",
		`That request id was used for a different bump. ${NO_BUMP}`,
	],
	["github_unavailable", `GitHub did not answer. ${NO_BUMP}`],
	["head_moved", `The default branch moved. ${NO_BUMP} Refresh and try again.`],
	[
		"version",
		"The version file cannot be edited to a higher plain version, so no bump can be asked for.",
	],
	[
		"bump_file",
		"A bump file is missing, too large or cannot be edited, so no bump can be asked for.",
	],
	[
		"bump_open",
		"A version bump pull request is already open for this service. Merge or close it on GitHub first.",
	],
	["not_offered", `That version is not one of the offers. ${NO_BUMP}`],
	[
		"branch_exists",
		"The bump branch already exists on GitHub. Delete it on GitHub, or open the pull request from it by hand, before trying again.",
	],
	[
		"rate_limited",
		`The hub is asking GitHub too often. ${NO_BUMP} Wait a minute and try again.`,
	],
	["unavailable", `The hub's database is not available. ${NO_BUMP} Try again.`],
	[
		"app_cannot_bump",
		`The hub's GitHub App cannot write contents and pull requests yet. ${NO_BUMP} Accept the pending permission request on the App's installation (GitHub, Settings, Applications).`,
	],
	["token_refused", `GitHub refused the hub's short-lived token. ${NO_BUMP}`],
	["bump_refused", `GitHub refused a write. No branch was made.`],
	[
		"commit_not_verified",
		"GitHub did not verify the commit, or it was not as sent. Nothing was made. Tell the planning thread.",
	],
	["branch_refused", "GitHub refused to make the branch. Nothing was retried."],
	[
		"bump_unknown",
		"GitHub did not say whether the branch or pull request was made. It may exist: look on GitHub.",
	],
	[
		"bump_mismatch",
		"The commit is not what was sent. No pull request was opened.",
	],
	["pr_refused", "GitHub refused the pull request. The branch is left."],
]);

export function bumpReasonText(name: string): string {
	return BUMP_REFUSAL_TEXT.get(name) ?? name;
}

export const BRANCH_REFUSED_RULESET_TEXT =
	"GitHub refused the branch: a ruleset blocks it. Add the hub's GitHub App to the ruleset's bypass list.";

// The ruleset text only for exactly `ruleset`.
export function branchRefusedText(reason: string | undefined): string {
	return reason === "ruleset"
		? BRANCH_REFUSED_RULESET_TEXT
		: bumpReasonText("branch_refused");
}

export const BUMP_STATE_TEXT: ReadonlyMap<string, string> = new Map([
	["opening", "The hub is opening the pull request."],
	["open", "The pull request is open. Merge it on GitHub."],
	[
		"merged",
		"The pull request was merged. The version can be released from this card once it shows as a choice.",
	],
	["closed", "The pull request was closed without merging."],
	["failed", "The bump failed. No pull request was opened."],
	[
		"lost",
		"The hub lost track of this bump. A branch or pull request may exist: look on GitHub.",
	],
]);

export const bumpStateText = (state: string): string =>
	BUMP_STATE_TEXT.get(state) ?? state;

export const BUMP_CHECKS_TEXT: ReadonlyMap<string, string> = new Map([
	["pending", "Checks: pending"],
	["passing", "Checks: passing"],
	["failing", "Checks: failing"],
]);

// The same keys as STEP_UP_TEXT, for a bump.
export const BUMP_STEP_UP_TEXT = {
	refused: `The passkey check was refused. ${NO_BUMP}`,
	cancelled: `The passkey request was cancelled or timed out. ${NO_BUMP}`,
	limited: `Too many attempts. Wait a few minutes and try again. ${NO_BUMP}`,
	failed: `The passkey check failed. ${NO_BUMP}`,
	still_needed: `The hub still asks for a passkey check. ${NO_BUMP}`,
} as const;

export const BUMP_LIVE = new Set(["opening", "open"]);

export const HEAD_CHANGED_TEXT =
	"The pull request's head is no longer the hub's commit: someone pushed or pressed Update branch.";

export const BUMP_WAITING_TEXT =
	"Still waiting for the pull request. Press Refresh to look again.";

// A bare 429 from the guard, with no error body.
export const TOO_MANY_TEXT = "Too many requests. Try again shortly.";

export const BUMP_NO_ANSWER_TEXT =
	"No answer from the hub. A pull request may or may not have been opened. Try again sends the same request.";
export const BUMP_FOLLOWING_TEXT =
	"The first request is still under way. The page is following it.";
export const BUMP_OPENED_TEXT = "Pull request opened.";

const BUMP_BRANCH = /^release-bump\/v[0-9]+\.[0-9]+\.[0-9]+$/;

// The branch is named only when it has the hub's own shape; otherwise the line
// says "the bump branch".
export function bumpBranchName(branch: string | null | undefined): string {
	return typeof branch === "string" && BUMP_BRANCH.test(branch)
		? branch
		: "the bump branch";
}

export function bumpBranchLeftText(branch: string | null | undefined): string {
	const named = bumpBranchName(branch);
	const subject =
		named === "the bump branch" ? "The bump branch" : `The branch ${named}`;
	return `${subject} is left on GitHub. Delete it on GitHub, or open the pull request from it by hand, before trying again.`;
}

export function bumpConfirmText(
	service: string,
	version: string,
	branch: string,
	commit: string,
): string {
	return `Open a pull request that bumps ${service} to ${version} from ${branch} at ${commit.slice(0, 12)}?`;
}

// The per-service state of the page. It lives in ReleaseDeploy.svelte, and the
// panels only read it.
export type Kind = "patch" | "minor" | "major" | "file";
export const KINDS: Kind[] = ["patch", "minor", "major"];

// The choices this preview offers: `file` only when the hub gave it.
export function kindsOf(p: Preview): Kind[] {
	return p.proposals.file === undefined ? KINDS : [...KINDS, "file"];
}

// The version a choice stands for: the whole tag. A `file` choice the preview
// no longer offers falls back to patch rather than sending nothing.
export function versionFor(p: Preview, k: Kind): string {
	if (k === "file") return p.proposals.file ?? p.proposals.patch;
	return p.proposals[k];
}

export function stableButtonText(tag: string): string {
	return `Publish stable ${tag}`;
}

export function stableConfirmText(
	service: string,
	version: string,
	commit: string,
): string {
	return `Publish stable ${version} of ${service} at commit ${commit}?`;
}

export const NOT_ALPHA_TEXT = "This is a stable release, not an alpha.";

export type ReleaseCard = {
	status: "loading" | "ready" | "hidden" | "failed";
	preview: Preview | null;
	// The fixed text of the last failed read, or null.
	text: string | null;
};

// One attempt for each service. It holds the version, commit and notes the
// confirm showed, and the body built once for that attempt: every send of the
// attempt uses the same request id and the same text, byte for byte.
export type ReleaseAttempt = {
	service: string;
	repo: string;
	version: string;
	commit: string;
	notes: string | null;
	phase: "panel" | "sending" | "no_answer" | "tagged" | "ended";
	requestId: string | null;
	body: ReleaseBody | null;
	json: string | null;
	retried: boolean;
	tag: string | null;
	note: string | null;
};

// The attempt for an alpha, kept apart from the stable one. Its body is built
// once: every send uses the same request id and the same text.
export type AlphaAttempt = {
	service: string;
	repo: string;
	version: string;
	branch: string;
	commit: string;
	// The newest alpha's tag when it is already on this commit.
	existing: string | null;
	phase: "panel" | "sending" | "no_answer" | "started" | "ended";
	requestId: string | null;
	body: PrereleaseBody | null;
	json: string | null;
	retried: boolean;
	runId: number | null;
	note: string | null;
};

// The attempt for a bump, kept apart from the others. Its body is built once
// when Confirm is pressed: every send uses the same request id and text.
export type BumpAttempt = {
	service: string;
	repo: string;
	branch: string;
	commit: string;
	version: string;
	phase: "choose" | "panel" | "sending" | "no_answer" | "opened" | "ended";
	requestId: string | null;
	body: BumpBody | null;
	json: string | null;
	retried: boolean;
	prNumber: number | null;
	note: string | null;
	// A pull request the note points to, a number checked by pullLink.
	noteLink: number | null;
	// A line added to the note, shown as text.
	noteBranchLeft: string | null;
};

// ---- Following a release (P3-04) ----

// The preview's `follow` object: the stages of the newest panel release, in
// the hub's order. Every name and every text here is fixed. A state the page
// does not know is shown as "unknown", and a stage it does not know is dropped.
export type FollowStageName =
	| "build"
	| "published"
	| "staging"
	| "smoke"
	| "production";

export type FollowStage = {
	name: FollowStageName;
	state: string;
	// The run's link as the hub sent it. The page passes it through the deploy
	// page's `runLink` before it is a link.
	runUrl: string | null;
	files: string[] | null;
	filesCut: boolean;
	version: string | null;
	refusal: string | null;
};

export type Follow = { tag: string; commit: string; stages: FollowStage[] };

const FOLLOW_STATES: Record<FollowStageName, Set<string>> = {
	build: new Set([
		"not_found_yet",
		"queued",
		"running",
		"success",
		"failed",
		"unknown",
		"skipped",
	]),
	published: new Set([
		"not_found_yet",
		"draft",
		"no_assets",
		"published",
		"unknown",
		"skipped",
	]),
	staging: new Set([
		"live",
		"deploying",
		"waiting",
		"failed",
		"unknown",
		"skipped",
	]),
	smoke: new Set([
		"waiting",
		"running",
		"passed",
		"failed",
		"unknown",
		"skipped",
	]),
	production: new Set([
		"waiting",
		"ready",
		"live",
		"refused",
		"unknown",
		"skipped",
	]),
};

// The states that are still moving. The page reads the preview again while
// any stage has one of them.
export const FOLLOW_LIVE = new Set([
	"not_found_yet",
	"queued",
	"running",
	"waiting",
	"deploying",
	"draft",
	"no_assets",
]);

export function parseFollow(v: unknown): Follow | null {
	const o = rec(v);
	if (o === null || !Array.isArray(o.stages)) return null;
	const tag = tagStr(o.tag);
	if (tag === null || typeof o.commit !== "string" || !COMMIT.test(o.commit)) {
		return null;
	}
	const stages: FollowStage[] = [];
	for (const raw of o.stages.slice(0, 5)) {
		const s = rec(raw);
		if (s === null || typeof s.name !== "string") continue;
		if (!Object.hasOwn(FOLLOW_STATES, s.name)) continue;
		const name = s.name as FollowStageName;
		if (stages.some((x) => x.name === name)) continue;
		const state =
			typeof s.state === "string" && FOLLOW_STATES[name].has(s.state)
				? s.state
				: "unknown";
		const files = Array.isArray(s.files)
			? s.files.filter((f): f is string => typeof f === "string").slice(0, 20)
			: null;
		stages.push({
			name,
			state,
			runUrl: typeof s.run_url === "string" ? s.run_url : null,
			files,
			filesCut: s.files_cut === true,
			version: tagStr(s.version),
			refusal:
				typeof s.refusal === "string" && NAME.test(s.refusal)
					? s.refusal
					: null,
		});
	}
	return { tag, commit: o.commit, stages };
}

export const followLive = (f: Follow | null): boolean =>
	f?.stages.some((s) => FOLLOW_LIVE.has(s.state)) ?? false;

// The id of a service's Deploy button in the Environments panel, which the
// follow's "ready to deploy" moves focus to. Service names are [a-z0-9-].
export const deployButtonId = (service: string, environment: string): string =>
	`deploy-${service}-${environment}`;

const FOLLOW_TEXT: Record<FollowStageName, Record<string, string>> = {
	build: {
		not_found_yet: "Build: not started yet",
		queued: "Build: queued",
		running: "Build: running",
		success: "Build: success",
		failed: "Build failed",
		unknown: "Build: unknown",
		skipped: "Build: skipped",
	},
	published: {
		not_found_yet: "Published: not yet",
		draft: "Published: draft",
		no_assets: "Published: no files yet",
		unknown: "Published: unknown",
		skipped: "Published: skipped",
	},
	staging: {
		waiting: "Staging: waiting",
		failed: "Staging failed",
		unknown: "Staging: unknown",
		skipped: "Staging: skipped",
	},
	smoke: {
		waiting: "Smoke: waiting",
		running: "Smoke: running",
		passed: "Smoke: passed",
		failed: "Smoke failed",
		unknown: "Smoke: unknown",
		skipped: "Smoke: skipped",
	},
	production: {
		waiting: "Production: waiting",
		ready: "Production: ready to deploy",
		refused: "Production: not offered",
		unknown: "Production: unknown",
		skipped: "Production: skipped",
	},
};

// The fixed line of one stage. `tag` is the release's own tag, which the hub
// checked against its tag pattern.
export function followText(stage: FollowStage, tag: string): string {
	if (stage.name === "published" && stage.state === "published") {
		const n = stage.files?.length ?? 0;
		if (stage.filesCut) return `Published: ${n}+ files`;
		return `Published: ${n} ${n === 1 ? "file" : "files"}`;
	}
	if (stage.name === "staging" && stage.state === "live") {
		return `Staging: ${tag} live`;
	}
	if (stage.name === "staging" && stage.state === "deploying") {
		return `Staging: deploying ${tag}`;
	}
	if (stage.name === "production" && stage.state === "live") {
		return `Production: ${tag} live`;
	}
	return FOLLOW_TEXT[stage.name][stage.state] ?? `${stage.name}: unknown`;
}

export const FOLLOW_RUN_TEXT = "Open the run";
