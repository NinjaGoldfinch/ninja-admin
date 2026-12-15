import { describe, expect, test } from "vitest";
import {
	BUTTON_CLASS,
	type CredentialsLike,
	loadScreen,
	PROBLEM_TEXT,
	passkeysUsable,
	problemFor,
	problemFromError,
	registerThenSignIn,
	signIn,
} from "./signin";

const buf = (...n: number[]) => new Uint8Array(n).buffer;

const creationJson = {
	rp: { id: "h.example", name: "ninja-admin" },
	user: { id: "AQID", name: "owner", displayName: "owner" },
	challenge: "AQI",
	pubKeyCredParams: [{ type: "public-key", alg: -7 }],
	excludeCredentials: [],
};
const requestJson = {
	challenge: "AQI",
	rpId: "h.example",
	userVerification: "required",
	allowCredentials: [],
};

type Route = Record<string, { status: number; body?: unknown }>;

function hub(routes: Route) {
	const calls: { path: string; body: string }[] = [];
	const f = async (path: string, init: RequestInit = {}) => {
		calls.push({ path, body: String(init.body ?? "") });
		const r = routes[path] ?? { status: 500 };
		return new Response(JSON.stringify(r.body ?? {}), { status: r.status });
	};
	return { f, calls };
}

const okRoutes: Route = {
	"/auth/register/start": { status: 200, body: creationJson },
	"/auth/register/finish": { status: 200, body: { ok: true } },
	"/auth/login/start": { status: 200, body: requestJson },
	"/auth/login/finish": { status: 200, body: { ok: true } },
};

function creds(over: Partial<Record<"create" | "get", () => unknown>> = {}) {
	const order: string[] = [];
	const c = {
		create: async () => {
			order.push("create");
			return "create" in over
				? over.create?.()
				: {
						id: "a",
						rawId: buf(1),
						type: "public-key",
						response: { clientDataJSON: buf(1), attestationObject: buf(2) },
					};
		},
		get: async () => {
			order.push("get");
			return "get" in over
				? over.get?.()
				: {
						id: "a",
						rawId: buf(1),
						type: "public-key",
						response: {
							clientDataJSON: buf(1),
							authenticatorData: buf(2),
							signature: buf(3),
							userHandle: null,
						},
					};
		},
	} as unknown as CredentialsLike;
	return { c, order };
}

describe("loadScreen", () => {
	const state = (first_run: boolean, setup_code_set: boolean) =>
		hub({ "/auth/state": { status: 200, body: { first_run, setup_code_set } } })
			.f;
	test("each screen", async () => {
		expect(
			await loadScreen(true, hub({ "/auth/state": { status: 404 } }).f),
		).toBe("not_configured");
		expect(
			await loadScreen(true, hub({ "/auth/state": { status: 503 } }).f),
		).toBe("unreachable");
		expect(
			await loadScreen(
				true,
				hub({ "/auth/state": { status: 200, body: "<b>x</b>" } }).f,
			),
		).toBe("unreachable");
		expect(await loadScreen(false, state(true, true))).toBe("unsupported");
		expect(await loadScreen(true, state(true, true))).toBe("setup");
		expect(await loadScreen(true, state(true, false))).toBe("no_setup_code");
		expect(await loadScreen(true, state(false, false))).toBe("sign_in");
	});
	test("not configured wins over unsupported", async () => {
		expect(
			await loadScreen(false, hub({ "/auth/state": { status: 404 } }).f),
		).toBe("not_configured");
	});
	test("passkeysUsable needs the API and a secure context", () => {
		expect(
			passkeysUsable({ PublicKeyCredential: {}, isSecureContext: true }),
		).toBe(true);
		expect(passkeysUsable({ isSecureContext: true })).toBe(false);
		expect(
			passkeysUsable({ PublicKeyCredential: {}, isSecureContext: false }),
		).toBe(false);
	});
});

describe("problems", () => {
	test("statuses", () => {
		expect(problemFor(403)).toBe("refused");
		expect(problemFor(429)).toBe("limited");
		expect(problemFor(421)).toBe("failed");
		expect(problemFor(0)).toBe("failed");
	});
	test("only a DOMException name is read", () => {
		expect(
			problemFromError(new DOMException("secret", "NotAllowedError")),
		).toBe("cancelled");
		expect(problemFromError(new DOMException("secret", "AbortError"))).toBe(
			"cancelled",
		);
		expect(problemFromError(new DOMException("secret", "SecurityError"))).toBe(
			"failed",
		);
		const e = new Error("<b>hostile</b>");
		e.name = "NotAllowedError";
		expect(problemFromError(e)).toBe("failed");
	});
	test("texts are fixed", () => {
		expect(Object.values(PROBLEM_TEXT)).toEqual([
			"The hub refused this. Try again.",
			"The passkey request was cancelled or timed out.",
			"Too many attempts. Wait a few minutes and try again.",
			"Something went wrong. Try again.",
		]);
	});
});

describe("registerThenSignIn", () => {
	test("runs the six calls in order, with the code only in the register bodies", async () => {
		const h = hub(okRoutes);
		const { c, order } = creds();
		const r = await registerThenSignIn("S3CRET", c, h.f);
		expect(r).toEqual({ registered: true, problem: null });
		expect(h.calls.map((x) => x.path)).toEqual([
			"/auth/register/start",
			"/auth/register/finish",
			"/auth/login/start",
			"/auth/login/finish",
		]);
		expect(order).toEqual(["create", "get"]);
		for (const x of h.calls) {
			expect(x.path).not.toContain("S3CRET");
			expect(x.body.includes("S3CRET")).toBe(
				x.path.startsWith("/auth/register"),
			);
		}
	});

	test.each([
		[403, "refused"],
		[429, "limited"],
	] as const)("%i at each step", async (status, problem) => {
		for (const step of ["/auth/register/start", "/auth/register/finish"]) {
			const h = hub({ ...okRoutes, [step]: { status } });
			expect(await registerThenSignIn("c", creds().c, h.f)).toEqual({
				registered: false,
				problem,
			});
		}
		for (const step of ["/auth/login/start", "/auth/login/finish"]) {
			const h = hub({ ...okRoutes, [step]: { status } });
			expect(await registerThenSignIn("c", creds().c, h.f)).toEqual({
				registered: true,
				problem,
			});
		}
	});

	test("a cancelled create stops before register/finish", async () => {
		const h = hub(okRoutes);
		const c = {
			create: async () => {
				throw new DOMException("x", "NotAllowedError");
			},
		} as unknown as CredentialsLike;
		expect(await registerThenSignIn("c", c, h.f)).toEqual({
			registered: false,
			problem: "cancelled",
		});
		expect(h.calls.map((x) => x.path)).toEqual(["/auth/register/start"]);
	});

	test("a null create is cancelled", async () => {
		const { c } = creds({ create: () => null });
		const r = await registerThenSignIn("c", c, hub(okRoutes).f);
		expect(r.problem).toBe("cancelled");
	});
});

describe("signIn", () => {
	test("success", async () => {
		expect(await signIn(creds().c, hub(okRoutes).f)).toBeNull();
	});
	test("a null get is cancelled and a malformed result fails", async () => {
		expect(await signIn(creds({ get: () => null }).c, hub(okRoutes).f)).toBe(
			"cancelled",
		);
		expect(
			await signIn(creds({ get: () => ({ id: 1 }) }).c, hub(okRoutes).f),
		).toBe("failed");
	});
	test("an error with a hostile message is only failed", async () => {
		const c = {
			get: async () => {
				throw new Error("<img src=x onerror=alert(1)>");
			},
		} as unknown as CredentialsLike;
		const p = await signIn(c, hub(okRoutes).f);
		expect(p).toBe("failed");
		expect(JSON.stringify(PROBLEM_TEXT[p ?? "failed"])).not.toContain("img");
	});
	test("hostile options in an answer fail without being surfaced", async () => {
		const h = hub({
			...okRoutes,
			"/auth/login/start": { status: 200, body: "<b>x</b>" },
		});
		expect(await signIn(creds().c, h.f)).toBe("failed");
	});
	test("a hostile body on a refusal is ignored", async () => {
		const h = hub({
			...okRoutes,
			"/auth/login/finish": { status: 403, body: "<b>pwned</b>" },
		});
		expect(await signIn(creds().c, h.f)).toBe("refused");
	});
});

describe("BUTTON_CLASS", () => {
	test("is the one shared button style", () => {
		expect(BUTTON_CLASS).toBe(
			"flex h-8 items-center rounded-md border border-border-strong bg-raised px-3 text-13 text-text disabled:opacity-50",
		);
	});
});
