// The deploy board: turns the stream's `deploys` items from the hub's board
// (source `board`, key `deploys/<service>`) into one row per service. Pure
// functions: no Date, Intl or locale call, so the output never depends on the
// time zone. Anything missing or malformed shows as "—", never as a mark.
import type { DeployBody } from "./deployRequest";
import type { StreamItem } from "./stream";

export type Tone = "ok" | "warn" | "loss" | "muted" | "plain";

// What the hub says one environment offers: a deploy of the latest release,
// or the refusal name. The UI never works out the rules itself.
export type Offer = {
	environment: "staging" | "prod";
	version: string | null;
	refusal: string | null;
};

// One earlier version the hub lists for a rollback, with the refusal name the
// hub's checks give it now, or null.
export type RollbackVersion = { version: string; refusal: string | null };

// The earlier versions of one environment, newest first.
export type Rollback = {
	environment: "staging" | "prod";
	versions: RollbackVersion[];
};

export type DeployRow = {
	key: string;
	service: string;
	repo: string | null;
	offers: Offer[];
	rollback: Rollback[];
	stale: boolean;
	latest: string;
	staging: string;
	smoke: string;
	smokeTone: Tone;
	production: string;
	inProgress: string[];
	marks: string;
	marksTone: Tone;
};

export const NONE = "—";

type Obj = Record<string, unknown>;

function obj(v: unknown): Obj | null {
	return typeof v === "object" && v !== null && !Array.isArray(v)
		? (v as Obj)
		: null;
}

function text(v: unknown): string | null {
	return typeof v === "string" && v !== "" ? v : null;
}

function smokeOf(v: unknown): { text: string; tone: Tone } {
	switch (v) {
		case "success":
			return { text: "passed", tone: "ok" };
		case "failure":
		case "error":
			return { text: "failed", tone: "loss" };
		case "pending":
			return { text: "pending", tone: "warn" };
		default:
			return { text: NONE, tone: "muted" };
	}
}

const RUN_STATES = new Map([
	["queued", "queued"],
	["waiting", "waiting"],
	["pending", "pending"],
	["in_progress", "in progress"],
]);

function runsOf(v: unknown): string[] {
	if (!Array.isArray(v)) return [];
	const out: string[] = [];
	for (const e of v) {
		const o = obj(e);
		const env = text(o?.environment);
		const state =
			typeof o?.state === "string" ? RUN_STATES.get(o.state) : undefined;
		if (!o || !env || !state) continue;
		const version = text(o.version);
		out.push(version ? `${env} ${version} (${state})` : `${env} (${state})`);
	}
	return out;
}

function offersOf(v: unknown): Offer[] {
	if (!Array.isArray(v)) return [];
	const out: Offer[] = [];
	for (const e of v) {
		const o = obj(e);
		if (
			!o ||
			(o.environment !== "staging" && o.environment !== "prod") ||
			(o.version !== null && text(o.version) === null) ||
			(o.refusal !== null && text(o.refusal) === null) ||
			out.some((x) => x.environment === o.environment)
		) {
			continue;
		}
		out.push({
			environment: o.environment,
			version: o.version as string | null,
			refusal: o.refusal as string | null,
		});
	}
	return out;
}

// The most versions the hub lists for one environment.
export const ROLLBACK_MAX = 4;

// A release tag as the hub reads it: `v`, three runs of digits separated by
// dots, then optionally `-` and letters, digits and dots; at most 64 bytes.
const RELEASE_TAG = /^v[0-9]+[.][0-9]+[.][0-9]+(?:-[A-Za-z0-9.]+)?$/;
const isReleaseTag = (v: string): boolean =>
	v.length <= 64 && RELEASE_TAG.test(v);

// What the screen says under the list. It is the hub's best knowledge, not a
// limit.
export const ROLLBACK_NOTE =
	"This list is the hub's best knowledge of what is still on the host. An older version is uploaded again if it is gone.";

// One entry that is whole, or null: an entry with any bad part is dropped
// whole, so a malformed entry gives no list.
function rollbackEntry(v: unknown): Rollback | null {
	const o = obj(v);
	if (
		!o ||
		(o.environment !== "staging" && o.environment !== "prod") ||
		!Array.isArray(o.versions) ||
		o.versions.length > ROLLBACK_MAX
	) {
		return null;
	}
	const versions: RollbackVersion[] = [];
	for (const e of o.versions) {
		const x = obj(e);
		const version = text(x?.version);
		if (
			!x ||
			version === null ||
			!isReleaseTag(version) ||
			versions.some((y) => y.version === version) ||
			(x.refusal !== null && text(x.refusal) === null)
		) {
			return null;
		}
		versions.push({ version, refusal: x.refusal as string | null });
	}
	return { environment: o.environment, versions };
}

function rollbackOf(v: unknown): Rollback[] {
	if (!Array.isArray(v)) return [];
	const out: Rollback[] = [];
	for (const e of v) {
		const r = rollbackEntry(e);
		if (r !== null && !out.some((x) => x.environment === r.environment)) {
			out.push(r);
		}
	}
	return out;
}

export function deployRows(
	items: ReadonlyMap<string, StreamItem>,
): DeployRow[] {
	const rows: DeployRow[] = [];
	for (const it of items.values()) {
		if (
			it.topic !== "deploys" ||
			it.source !== "board" ||
			!it.key.startsWith("deploys/")
		) {
			continue;
		}
		const b = obj(it.body);
		const service = text(b?.service);
		if (!b || !service) continue;
		const smoke = smokeOf(obj(b.staging)?.smoke);
		const marks: string[] = [];
		if (b.behind === true) marks.push("behind");
		if (b.mismatch === true) {
			const reported = text(b.contract_version);
			marks.push(reported ? `mismatch (reports ${reported})` : "mismatch");
		}
		let marksTone: Tone = "muted";
		if (marks.length > 0 && !it.stale) {
			marksTone = b.mismatch === true ? "loss" : "warn";
		}
		rows.push({
			key: it.key,
			service,
			repo: text(b.repo),
			offers: offersOf(b.offers),
			rollback: rollbackOf(b.rollback),
			stale: it.stale,
			latest: text(obj(b.latest_release)?.tag) ?? NONE,
			staging: text(obj(b.staging)?.version) ?? NONE,
			smoke: smoke.text,
			smokeTone: smoke.tone,
			production: text(obj(b.production)?.version) ?? NONE,
			inProgress: runsOf(b.in_progress),
			marks: marks.length > 0 ? marks.join(", ") : NONE,
			marksTone,
		});
	}
	rows.sort((a, b) =>
		a.service < b.service
			? -1
			: a.service > b.service
				? 1
				: a.key < b.key
					? -1
					: a.key > b.key
						? 1
						: 0,
	);
	return rows;
}

// ---- P2-04: refusals, runs, links and the break-glass reason ----

// One fixed text for each refusal name: the names of deploy_checks and the
// POST's own. A name that is not here shows as itself (see `reasonText`).
export const REFUSAL_TEXT: ReadonlyMap<string, string> = new Map([
	["no_deploy", "This service has no deploy workflow."],
	["environment", "This service does not deploy to this environment."],
	["version", "There is no release tag the hub can deploy."],
	["already_live", "This version is already live here."],
	["under_way", "A deploy to this environment is already under way."],
	[
		"not_passed_staging",
		"This version has not passed staging, and has not been live in production before.",
	],
	["statuses_unknown", "The hub has not read this version's statuses yet."],
	[
		"no_gate",
		"A break-glass reason is only for production on a service with staging.",
	],
	[
		"break_glass_reason",
		"The break-glass reason is not accepted. Use 10 to 300 printable characters on one line.",
	],
	["step_up_required", "A fresh passkey check is needed."],
	[
		"board_stale",
		"The board is out of date. Wait for the hub to read GitHub again.",
	],
	[
		"statuses_unread",
		"The hub could not read this version's statuses from GitHub. Nothing was started.",
	],
	[
		"request_id_reused",
		"That request id was already used for another deploy. Click again.",
	],
	["app_cannot_dispatch", "The GitHub App cannot start workflows yet."],
	[
		"dispatch_unknown",
		"GitHub did not say whether the run started. Check Actions on GitHub before trying again.",
	],
	["dispatch_refused", "GitHub refused to start the run. Nothing was started."],
	[
		"token_refused",
		"GitHub gave the hub a token that is too wide. Nothing was started.",
	],
	["github_unavailable", "GitHub is not answering. Nothing was started."],
	["rate_limited", "Too many deploy requests. Wait a minute and try again."],
	["github_not_set", "The hub has no GitHub App set."],
	["unknown_service", "The hub does not know this service."],
	["bad_request", "The hub did not accept the request."],
	["unavailable", "The hub cannot answer now."],
]);

// An unknown name shows as itself, as text.
export const reasonText = (name: string): string =>
	REFUSAL_TEXT.get(name) ?? name;

// The runs the hub follows (source `runs`, key `run/<service>/<env>`).
export type Run = {
	service: string;
	env: string;
	version: string;
	state: string;
	runId: number | null;
	runUrl: string | null;
	requestId: string;
	stale: boolean;
};

export const runKey = (service: string, env: string): string =>
	JSON.stringify([service, env]);

export function runsFor(
	items: ReadonlyMap<string, StreamItem>,
): Map<string, Run> {
	const out = new Map<string, Run>();
	for (const it of items.values()) {
		if (it.topic !== "deploys" || it.source !== "runs") continue;
		const b = obj(it.body);
		const service = text(b?.service);
		const env = text(b?.env);
		const version = text(b?.version);
		const state = text(b?.state);
		const requestId = text(b?.request_id);
		if (
			!b ||
			!service ||
			!env ||
			!version ||
			!state ||
			!requestId ||
			it.key !== `run/${service}/${env}`
		) {
			continue;
		}
		out.set(runKey(service, env), {
			service,
			env,
			version,
			state,
			runId:
				typeof b.run_id === "number" && Number.isSafeInteger(b.run_id)
					? b.run_id
					: null,
			runUrl: typeof b.run_url === "string" ? b.run_url : null,
			requestId,
			stale: it.stale,
		});
	}
	return out;
}

// The states in which a run is still going.
export const LIVE_RUN_STATES: readonly string[] = [
	"dispatching",
	"queued",
	"waiting",
	"deploying",
];

export const RUN_TEXT: ReadonlyMap<string, string> = new Map([
	["dispatching", "Starting"],
	["queued", "Queued"],
	["waiting", "Waiting for approval on GitHub"],
	["deploying", "Deploying"],
	["live", "Live"],
	["failed", "Failed"],
	["rolled_back", "Rolled back"],
	["refused", "Refused: nothing started"],
	[
		"lost",
		"Lost: the run may have started. Check Actions before trying again.",
	],
]);

// An unknown state shows as itself, as text.
export const runText = (state: string): string => RUN_TEXT.get(state) ?? state;

const REPO = /^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
const RUN_ID = /^[1-9][0-9]{0,17}$/;

// The URL itself, only when it is exactly
// https://github.com/<repo>/actions/runs/<positive integer> for this service's
// own repository. Anything else gives null, and the screen shows no link.
export function runLink(
	url: string | null,
	repo: string | null,
): string | null {
	if (url === null || repo === null || !REPO.test(repo)) return null;
	if (repo.split("/").some((p) => p === "." || p === "..")) return null;
	const prefix = `https://github.com/${repo}/actions/runs/`;
	if (!url.startsWith(prefix)) return null;
	return RUN_ID.test(url.slice(prefix.length)) ? url : null;
}

// Break-glass is for production on a service with staging, when the hub says
// the version has not passed staging.
export const breakGlassOffered = (offer: Offer, offers: Offer[]): boolean =>
	offer.environment === "prod" &&
	offer.refusal === "not_passed_staging" &&
	offers.some((o) => o.environment === "staging");

export const REASON_MIN = 10;
export const REASON_MAX = 300;

// The hub's rule (validate_reason), never looser: trimmed of White_Space, 10 to
// 300 code points, no control character, no white space but U+0020, none of the
// invisible code points. Returns the trimmed text, or null.
export function checkReason(raw: string): string | null {
	const t = raw.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
	const n = [...t].length;
	if (n < REASON_MIN || n > REASON_MAX) return null;
	if (/\p{Cc}|\p{Cs}/u.test(t)) return null;
	if (/(?! )\p{White_Space}/u.test(t)) return null;
	if (/[؜​-‏‪-‮⁠-⁤⁦-⁩﻿]/u.test(t)) {
		return null;
	}
	return t;
}

// One attempt for each service and environment. It holds the version the
// button or panel showed, and the body built once for that attempt: every send
// of the attempt uses the same body and the same request id.
export type DeployAttempt = {
	service: string;
	env: Offer["environment"];
	repo: string | null;
	version: string;
	breakGlass: boolean;
	// An earlier version chosen from the list. It is fixed when the panel opens.
	rollback: boolean;
	// The version live in that environment when the panel opened, if known.
	live: string | null;
	phase: "panel" | "sending" | "started" | "no_answer" | "ended";
	reason: string;
	requestId: string | null;
	body: DeployBody | null;
	runUrl: string | null;
	note: string | null;
};
