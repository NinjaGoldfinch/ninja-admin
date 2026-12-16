// The deploy request: POST /api/deploys. The answer is reduced to a few
// checked fields. The answer's `message` is never read, and nothing from a
// body is logged or kept beyond what is returned here.

import { type FetchLike, realFetch } from "./auth";

// Exactly these keys. `break_glass_reason` is present only on a break-glass
// deploy, and holds the trimmed text.
export type DeployBody = {
	service: string;
	env: string;
	version: string;
	request_id: string;
	break_glass_reason?: string;
};

export function deployBody(
	service: string,
	env: string,
	version: string,
	requestId: string,
	breakGlassReason?: string,
): DeployBody {
	const body: DeployBody = {
		service,
		env,
		version,
		request_id: requestId,
	};
	if (breakGlassReason !== undefined) {
		body.break_glass_reason = breakGlassReason;
	}
	return body;
}

export type DeployAnswer =
	| { kind: "started"; runId: number | null; runUrl: string | null }
	| { kind: "step_up" }
	| { kind: "signed_out" }
	| { kind: "refused"; error: string }
	| { kind: "no_answer" };

const ERROR_NAME = /^[a-z][a-z0-9_]{0,39}$/;

export async function postDeploy(
	body: DeployBody,
	f: FetchLike = realFetch,
): Promise<DeployAnswer> {
	let res: Response;
	try {
		res = await f("/api/deploys", {
			method: "POST",
			credentials: "same-origin",
			headers: { "Content-Type": "application/json" },
			body: JSON.stringify(body),
		});
	} catch {
		return { kind: "no_answer" };
	}
	if (res.status === 401) return { kind: "signed_out" };
	let parsed: unknown;
	try {
		parsed = await res.json();
	} catch {
		// Any 202 is a start, even with a body that cannot be read.
		return res.status === 202
			? { kind: "started", runId: null, runUrl: null }
			: { kind: "no_answer" };
	}
	const o =
		typeof parsed === "object" && parsed !== null
			? (parsed as Record<string, unknown>)
			: null;
	if (res.status === 202) {
		const id = o?.run_id;
		const url = o?.run_url;
		return {
			kind: "started",
			runId: typeof id === "number" && Number.isSafeInteger(id) ? id : null,
			runUrl: typeof url === "string" ? url : null,
		};
	}
	const error = o?.error;
	if (typeof error !== "string" || !ERROR_NAME.test(error)) {
		return { kind: "no_answer" };
	}
	if (res.status === 403 && error === "step_up_required") {
		return { kind: "step_up" };
	}
	return { kind: "refused", error };
}
