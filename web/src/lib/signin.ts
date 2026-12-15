// The logic of the sign-in screen, with no DOM so node tests can run it.
// Every message is a fixed text. Nothing from an answer body, a status line or
// an exception is returned, shown or logged: the only thing read from an error
// is its DOMException name, to tell a cancelled prompt from a failure.

import {
	type FetchLike,
	getState,
	loginFinish,
	loginStart,
	realFetch,
	registerFinish,
	registerStart,
} from "./auth";
import {
	assertionJson,
	attestationJson,
	toCreationOptions,
	toRequestOptions,
} from "./webauthn";

// The one button style, shared by the sign-in screen and the app.
export const BUTTON_CLASS =
	"flex h-8 items-center rounded-md border border-border-strong bg-raised px-3 text-13 text-text disabled:opacity-50";

export type Screen =
	| "loading"
	| "not_configured"
	| "unsupported"
	| "setup"
	| "no_setup_code"
	| "sign_in"
	| "unreachable";

export type Problem = "refused" | "cancelled" | "limited" | "failed";

export type CredentialsLike = Pick<CredentialsContainer, "create" | "get">;

export const PROBLEM_TEXT: Record<Problem, string> = {
	refused: "The hub refused this. Try again.",
	cancelled: "The passkey request was cancelled or timed out.",
	limited: "Too many attempts. Wait a few minutes and try again.",
	failed: "Something went wrong. Try again.",
};

export const SCREEN_TEXT = {
	loading: "Checking sign-in…",
	not_configured: "Sign-in is not configured on this hub.",
	unsupported:
		"This browser cannot use passkeys here. Open the hub over HTTPS in a browser that supports passkeys.",
	no_setup_code:
		"No passkey is registered yet. The owner must set NINJA_ADMIN_HUB_SETUP_CODE_SHA256 on the hub and restart it.",
	unreachable: "Cannot reach the hub.",
} as const;

export function passkeysUsable(
	g: { PublicKeyCredential?: unknown; isSecureContext?: boolean } = globalThis,
): boolean {
	return g.PublicKeyCredential !== undefined && g.isSecureContext === true;
}

export async function loadScreen(
	usable: boolean,
	f: FetchLike = realFetch,
): Promise<Screen> {
	const s = await getState(f);
	if (!s.ok) return s.status === 404 ? "not_configured" : "unreachable";
	if (!usable) return "unsupported";
	if (s.body.first_run)
		return s.body.setup_code_set ? "setup" : "no_setup_code";
	return "sign_in";
}

export function problemFor(status: number): Problem {
	if (status === 403) return "refused";
	if (status === 429) return "limited";
	return "failed";
}

export function problemFromError(e: unknown): Problem {
	if (
		typeof DOMException !== "undefined" &&
		e instanceof DOMException &&
		(e.name === "NotAllowedError" || e.name === "AbortError")
	) {
		return "cancelled";
	}
	return "failed";
}

export async function signIn(
	creds: CredentialsLike,
	f: FetchLike = realFetch,
): Promise<Problem | null> {
	try {
		const start = await loginStart(f);
		if (!start.ok) return problemFor(start.status);
		const publicKey = toRequestOptions(start.body);
		const cred = await creds.get({ publicKey });
		if (cred === null) return "cancelled";
		const json = assertionJson(cred);
		if (json === null) return "failed";
		const done = await loginFinish(json, f);
		return done.ok ? null : problemFor(done.status);
	} catch (e) {
		return problemFromError(e);
	}
}

export type Registration = { registered: boolean; problem: Problem | null };

// Registering does not sign in, so after the hub accepts it this runs the
// sign-in ceremony straight away.
export async function registerThenSignIn(
	code: string,
	creds: CredentialsLike,
	f: FetchLike = realFetch,
): Promise<Registration> {
	try {
		const start = await registerStart(code, f);
		if (!start.ok)
			return { registered: false, problem: problemFor(start.status) };
		const publicKey = toCreationOptions(start.body);
		const cred = await creds.create({ publicKey });
		if (cred === null) return { registered: false, problem: "cancelled" };
		const json = attestationJson(cred);
		if (json === null) return { registered: false, problem: "failed" };
		const done = await registerFinish(code, json, f);
		if (!done.ok)
			return { registered: false, problem: problemFor(done.status) };
	} catch (e) {
		return { registered: false, problem: problemFromError(e) };
	}
	return { registered: true, problem: await signIn(creds, f) };
}
