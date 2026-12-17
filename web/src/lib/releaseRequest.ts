// The release requests: POST /api/releases and the preview, GET
// /api/releases?service=. Each answer is reduced to a few checked fields. The
// answer's `message` and `tag_url` are never read, and nothing from a body is
// logged or kept beyond what is returned here.

import { type FetchLike, realFetch } from "./auth";
import { type Preview, parsePreview } from "./releases";

// Exactly these keys. `notes` is present only when there are notes.
export type ReleaseBody = {
	service: string;
	version: string;
	commit: string;
	request_id: string;
	notes?: string;
};

export function releaseBody(
	service: string,
	version: string,
	commit: string,
	requestId: string,
	notes: string | null,
): ReleaseBody {
	const body: ReleaseBody = {
		service,
		version,
		commit,
		request_id: requestId,
	};
	if (notes !== null) body.notes = notes;
	return body;
}

export type ReleaseAnswer =
	// The tag and commit are the answer's own, when it could be read.
	| { kind: "tagged"; tag: string | null; commit: string | null }
	| { kind: "step_up" }
	| { kind: "signed_out" }
	| {
			kind: "refused";
			error: string;
			// Only for tag_not_verified (a fixed-looking name) and ref_refused
			// (exactly `ruleset`).
			reason?: string;
			maybeCreated: boolean;
	  }
	| { kind: "limited" }
	| { kind: "no_answer" };

const ERROR_NAME = /^[a-z][a-z0-9_]{0,39}$/;

// An answer with no error name that can be read. A bare 429 is the guard's (or
// something in front of the hub): the request was most likely not served, but
// it is not proved, so a POST keeps its request id.
const unanswered = (
	res: Response,
): { kind: "limited" } | { kind: "no_answer" } =>
	res.status === 429 ? { kind: "limited" } : { kind: "no_answer" };

const rec = (v: unknown): Record<string, unknown> | null =>
	typeof v === "object" && v !== null && !Array.isArray(v)
		? (v as Record<string, unknown>)
		: null;

export async function postRelease(
	body: ReleaseBody,
	f: FetchLike = realFetch,
	// The exact text to send. A retry sends the same text, byte for byte.
	text: string = JSON.stringify(body),
): Promise<ReleaseAnswer> {
	let res: Response;
	try {
		res = await f("/api/releases", {
			method: "POST",
			credentials: "same-origin",
			headers: { "Content-Type": "application/json" },
			body: text,
		});
	} catch {
		return { kind: "no_answer" };
	}
	if (res.status === 401) return { kind: "signed_out" };
	let parsed: unknown;
	try {
		parsed = await res.json();
	} catch {
		// Any 201 is a tag, even with a body that cannot be read.
		return res.status === 201
			? { kind: "tagged", tag: null, commit: null }
			: unanswered(res);
	}
	const o = rec(parsed);
	if (res.status === 201) {
		const tag = o?.tag;
		const commit = o?.commit;
		return {
			kind: "tagged",
			tag: typeof tag === "string" ? tag : null,
			commit: typeof commit === "string" ? commit : null,
		};
	}
	const error = o?.error;
	if (typeof error !== "string" || !ERROR_NAME.test(error)) {
		return unanswered(res);
	}
	if (res.status === 403 && error === "step_up_required") {
		return { kind: "step_up" };
	}
	const reason = o?.reason;
	return {
		kind: "refused",
		error,
		...((error === "tag_not_verified" &&
			typeof reason === "string" &&
			ERROR_NAME.test(reason)) ||
		(error === "ref_refused" && reason === "ruleset")
			? { reason: reason as string }
			: {}),
		maybeCreated: o?.maybe_created === true,
	};
}

// Exactly these keys.
export type PrereleaseBody = {
	service: string;
	commit: string;
	request_id: string;
};

export function prereleaseBody(
	service: string,
	commit: string,
	requestId: string,
): PrereleaseBody {
	return { service, commit, request_id: requestId };
}

export type PrereleaseAnswer =
	| { kind: "started"; runId: number | null }
	| { kind: "step_up" }
	| { kind: "signed_out" }
	// maybeStarted: the hub says a run may have started.
	| { kind: "refused"; error: string; maybeStarted: boolean }
	| { kind: "limited" }
	| { kind: "no_answer" };

// POST /api/releases/prerelease. The answer's `run_url` and `message` are never
// read.
export async function postPrerelease(
	body: PrereleaseBody,
	f: FetchLike = realFetch,
	// The exact text to send. A retry sends the same text, byte for byte.
	text: string = JSON.stringify(body),
): Promise<PrereleaseAnswer> {
	let res: Response;
	try {
		res = await f("/api/releases/prerelease", {
			method: "POST",
			credentials: "same-origin",
			headers: { "Content-Type": "application/json" },
			body: text,
		});
	} catch {
		return { kind: "no_answer" };
	}
	if (res.status === 401) return { kind: "signed_out" };
	let parsed: unknown;
	try {
		parsed = await res.json();
	} catch {
		return res.status === 202
			? { kind: "started", runId: null }
			: unanswered(res);
	}
	const o = rec(parsed);
	if (res.status === 202) {
		const id = o?.run_id;
		return {
			kind: "started",
			runId:
				typeof id === "number" && Number.isSafeInteger(id) && id > 0
					? id
					: null,
		};
	}
	const error = o?.error;
	if (typeof error !== "string" || !ERROR_NAME.test(error)) {
		return unanswered(res);
	}
	if (res.status === 403 && error === "step_up_required") {
		return { kind: "step_up" };
	}
	return { kind: "refused", error, maybeStarted: o?.maybe_started === true };
}

// Exactly these keys.
export type BumpBody = {
	service: string;
	version: string;
	commit: string;
	request_id: string;
};

export function bumpBody(
	service: string,
	version: string,
	commit: string,
	requestId: string,
): BumpBody {
	return { service, version, commit, request_id: requestId };
}

export type BumpAnswer =
	| { kind: "opened"; prNumber: number | null }
	| { kind: "step_up" }
	| { kind: "signed_out" }
	| {
			kind: "refused";
			error: string;
			branchLeft: boolean;
			branch?: string;
			// Only exactly "ruleset".
			reason?: string;
			// Only for bump_open, a whole number above 0.
			prNumber?: number;
			// Only for bump_file, at most 200 characters.
			path?: string;
	  }
	| { kind: "limited" }
	| { kind: "no_answer" };

const wholeNumber = (v: unknown): v is number =>
	typeof v === "number" && Number.isSafeInteger(v) && v > 0;

// POST /api/releases/bump. The answer's pr_url, message, bump_commit and step
// are never read.
export async function postBump(
	body: BumpBody,
	f: FetchLike = realFetch,
	// The exact text to send. A retry sends the same text, byte for byte.
	text: string = JSON.stringify(body),
): Promise<BumpAnswer> {
	let res: Response;
	try {
		res = await f("/api/releases/bump", {
			method: "POST",
			credentials: "same-origin",
			headers: { "Content-Type": "application/json" },
			body: text,
		});
	} catch {
		return { kind: "no_answer" };
	}
	if (res.status === 401) return { kind: "signed_out" };
	let parsed: unknown;
	try {
		parsed = await res.json();
	} catch {
		return res.status === 201
			? { kind: "opened", prNumber: null }
			: unanswered(res);
	}
	const o = rec(parsed);
	if (res.status === 201) {
		const n = o?.pr_number;
		return { kind: "opened", prNumber: wholeNumber(n) ? n : null };
	}
	const error = o?.error;
	if (typeof error !== "string" || !ERROR_NAME.test(error)) {
		return unanswered(res);
	}
	if (res.status === 403 && error === "step_up_required") {
		return { kind: "step_up" };
	}
	const branch = o?.branch;
	const pr = o?.pr_number;
	const path = o?.path;
	return {
		kind: "refused",
		error,
		branchLeft: o?.branch_left === true,
		...(typeof branch === "string" && branch.length <= 100 ? { branch } : {}),
		...(o?.reason === "ruleset" ? { reason: "ruleset" } : {}),
		...(error === "bump_open" && wholeNumber(pr) ? { prNumber: pr } : {}),
		...(error === "bump_file" && typeof path === "string" && path.length <= 200
			? { path }
			: {}),
	};
}

export type PreviewAnswer =
	| { kind: "ok"; preview: Preview }
	| { kind: "signed_out" }
	| { kind: "refused"; error: string }
	| { kind: "limited" }
	| { kind: "no_answer" };

export async function getPreview(
	service: string,
	f: FetchLike = realFetch,
	opts: { fresh?: boolean } = {},
): Promise<PreviewAnswer> {
	let res: Response;
	try {
		// `fresh=1` skips the hub's short cache: only a Refresh asks for it.
		const fresh = opts.fresh === true ? "&fresh=1" : "";
		res = await f(
			`/api/releases?service=${encodeURIComponent(service)}${fresh}`,
			{
				credentials: "same-origin",
				headers: { Accept: "application/json" },
			},
		);
	} catch {
		return { kind: "no_answer" };
	}
	if (res.status === 401) return { kind: "signed_out" };
	let parsed: unknown;
	try {
		parsed = await res.json();
	} catch {
		return unanswered(res);
	}
	if (res.status === 200) {
		const preview = parsePreview(parsed);
		return preview === null ? { kind: "no_answer" } : { kind: "ok", preview };
	}
	const error = rec(parsed)?.error;
	if (typeof error !== "string" || !ERROR_NAME.test(error)) {
		return unanswered(res);
	}
	return { kind: "refused", error };
}
