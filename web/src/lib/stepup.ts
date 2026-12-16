// The passkey step-up check, shared by every screen that starts something the
// hub asks a fresh check for. No DOM, so node tests can run it. Every text is
// fixed. Nothing from an answer body, a status line or an exception is
// returned, shown or logged: the only thing read from an error is its
// DOMException name. One passkey check for each call: a failed or cancelled
// one is never tried again, because failures count toward the sign-in lockout.

import { type FetchLike, realFetch, stepUpFinish, stepUpStart } from "./auth";
import {
	type CredentialsLike,
	type Problem,
	problemFor,
	problemFromError,
} from "./signin";
import { assertionJson, toRequestOptions } from "./webauthn";

export type StepUpProblem = Problem | "signed_out" | "still_needed";

export const STEP_UP_TEXT: Record<
	Exclude<StepUpProblem, "signed_out">,
	string
> = {
	refused: "The passkey check was refused. The deploy was not started.",
	cancelled:
		"The passkey request was cancelled or timed out. The deploy was not started.",
	limited:
		"Too many attempts. Wait a few minutes and try again. The deploy was not started.",
	failed: "The passkey check failed. The deploy was not started.",
	still_needed:
		"The hub still asks for a passkey check. The deploy was not started.",
};

function failure(status: number): StepUpProblem {
	return status === 401 ? "signed_out" : problemFor(status);
}

// Runs the passkey ceremony once. Null means the check passed.
export async function stepUp(
	creds: CredentialsLike,
	f: FetchLike = realFetch,
): Promise<StepUpProblem | null> {
	try {
		const start = await stepUpStart(f);
		if (!start.ok) return failure(start.status);
		const publicKey = toRequestOptions(start.body);
		const cred = await creds.get({ publicKey });
		if (cred === null) return "cancelled";
		const json = assertionJson(cred);
		if (json === null) return "failed";
		const done = await stepUpFinish(json, f);
		return done.ok ? null : failure(done.status);
	} catch (e) {
		return problemFromError(e);
	}
}

export type WithStepUp<R> =
	| { kind: "result"; result: R }
	| { kind: "problem"; problem: StepUpProblem };

// Sends once. If `needsStepUp` holds for the answer, runs one passkey check and
// sends the same request once more. A second step-up answer, a failed check or
// a cancelled one ends it with a problem and sends nothing more. `alive` is
// asked before the prompt and before the second send, so a screen that went
// away neither prompts nor sends.
export async function withStepUp<R>(
	send: () => Promise<R>,
	needsStepUp: (r: R) => boolean,
	creds: CredentialsLike,
	f: FetchLike,
	alive: () => boolean = () => true,
): Promise<WithStepUp<R>> {
	const first = await send();
	if (!needsStepUp(first)) return { kind: "result", result: first };
	if (!alive()) return { kind: "problem", problem: "failed" };
	const problem = await stepUp(creds, f);
	if (problem !== null) return { kind: "problem", problem };
	if (!alive()) return { kind: "problem", problem: "failed" };
	const second = await send();
	if (needsStepUp(second)) {
		return { kind: "problem", problem: "still_needed" };
	}
	return { kind: "result", result: second };
}
