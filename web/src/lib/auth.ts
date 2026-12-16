// The calls to the hub's /auth and /api session routes. The setup code goes
// only in a POST body: never in a URL, in storage or in the console. Nothing
// from an answer body is logged or kept beyond its checked fields.

export type FetchLike = (
	input: string,
	init?: RequestInit,
) => Promise<Response>;

export const realFetch: FetchLike = (input, init) =>
	globalThis.fetch(input, init);

export type SessionResult = "ok" | "signed_out" | "unknown";

// status 0: a network failure, or a body that is not the expected JSON.
export type Answer<T> = { ok: true; body: T } | { ok: false; status: number };

export type AuthState = { first_run: boolean; setup_code_set: boolean };

async function send<T>(
	f: FetchLike,
	path: string,
	body: unknown | undefined,
	check: (v: unknown) => v is T,
): Promise<Answer<T>> {
	let res: Response;
	try {
		res =
			body === undefined
				? await f(path, { method: "GET", credentials: "same-origin" })
				: await f(path, {
						method: "POST",
						credentials: "same-origin",
						headers: { "Content-Type": "application/json" },
						body: JSON.stringify(body),
					});
	} catch {
		return { ok: false, status: 0 };
	}
	if (res.status !== 200) return { ok: false, status: res.status };
	try {
		const parsed: unknown = await res.json();
		return check(parsed)
			? { ok: true, body: parsed }
			: { ok: false, status: 0 };
	} catch {
		return { ok: false, status: 0 };
	}
}

const anyJson = (v: unknown): v is unknown => v !== undefined;
const isObject = (v: unknown): v is Record<string, unknown> =>
	typeof v === "object" && v !== null;
const isState = (v: unknown): v is AuthState =>
	isObject(v) &&
	typeof v.first_run === "boolean" &&
	typeof v.setup_code_set === "boolean";

export const getState = (f: FetchLike = realFetch) =>
	send(f, "/auth/state", undefined, isState);

export const registerStart = (setupCode: string, f: FetchLike = realFetch) =>
	send(f, "/auth/register/start", { setup_code: setupCode }, anyJson);

export const registerFinish = (
	setupCode: string,
	credential: object,
	f: FetchLike = realFetch,
) =>
	send(
		f,
		"/auth/register/finish",
		{ setup_code: setupCode, ...credential },
		anyJson,
	);

export const loginStart = (f: FetchLike = realFetch) =>
	send(f, "/auth/login/start", {}, anyJson);

export const loginFinish = (credential: object, f: FetchLike = realFetch) =>
	send(f, "/auth/login/finish", credential, anyJson);

// Step-up: a fresh passkey check for a signed-in session. The same ceremony
// as sign-in, on its own two routes.
export const stepUpStart = (f: FetchLike = realFetch) =>
	send(f, "/auth/step-up/start", {}, anyJson);

export const stepUpFinish = (credential: object, f: FetchLike = realFetch) =>
	send(f, "/auth/step-up/finish", credential, anyJson);

export async function checkSession(
	f: FetchLike = realFetch,
): Promise<SessionResult> {
	try {
		const res = await f("/api/session", {
			method: "GET",
			credentials: "same-origin",
		});
		if (res.status === 200) return "ok";
		if (res.status === 401) return "signed_out";
		return "unknown";
	} catch {
		return "unknown";
	}
}

export async function signOut(f: FetchLike = realFetch): Promise<boolean> {
	const a = await send(f, "/api/sign-out", {}, anyJson);
	return a.ok;
}

export const SIGN_OUT_FAILED = "Could not sign out. Try again.";

// Signs out. If that fails, asks the session route whether the session is
// already gone. Nothing from an answer is returned or logged.
export async function signOutThenCheck(
	f: FetchLike = realFetch,
): Promise<"signed_out" | "failed"> {
	if (await signOut(f)) return "signed_out";
	return (await checkSession(f)) === "signed_out" ? "signed_out" : "failed";
}
