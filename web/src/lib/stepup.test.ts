import { describe, expect, test } from "vitest";
import { type DeployAnswer, deployBody, postDeploy } from "./deployRequest";
import type { CredentialsLike } from "./signin";
import { STEP_UP_TEXT, stepUp, withStepUp } from "./stepup";

const buf = (...n: number[]) => new Uint8Array(n).buffer;

const requestJson = {
	challenge: "AQI",
	rpId: "h.example",
	userVerification: "required",
	allowCredentials: [],
};

type Route = Record<string, { status: number; body?: unknown }>;

const okRoutes: Route = {
	"/auth/step-up/start": { status: 200, body: requestJson },
	"/auth/step-up/finish": { status: 200, body: { ok: true } },
};

function hub(
	routes: Route,
	deploys: { status: number; body?: unknown }[] = [],
) {
	const calls: { path: string; body: string }[] = [];
	let n = 0;
	const f = async (path: string, init: RequestInit = {}) => {
		calls.push({ path, body: String(init.body ?? "") });
		const r =
			path === "/api/deploys"
				? (deploys[Math.min(n++, deploys.length - 1)] ?? { status: 500 })
				: (routes[path] ?? { status: 500 });
		return new Response(r.body === undefined ? null : JSON.stringify(r.body), {
			status: r.status,
		});
	};
	return { f, calls };
}

function creds(get?: () => unknown) {
	let gets = 0;
	const c = {
		get: async () => {
			gets += 1;
			if (get) return get();
			return {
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
		create: async () => null,
	} as unknown as CredentialsLike;
	return { c, gets: () => gets };
}

const STEP = { status: 403, body: { error: "step_up_required" } };
const STARTED = {
	status: 202,
	body: { run_id: 7, run_url: "https://github.com/o/a/actions/runs/7" },
};
const BODY = deployBody("a", "prod", "v1.0.0", "0123456789abcdef0123");
const needs = (r: DeployAnswer) => r.kind === "step_up";

const posts = (calls: { path: string }[]) =>
	calls.filter((c) => c.path === "/api/deploys").length;

describe("withStepUp", () => {
	test("a plain answer sends once and opens no prompt", async () => {
		const h = hub(okRoutes, [STARTED]);
		const k = creds();
		const out = await withStepUp(() => postDeploy(BODY, h.f), needs, k.c, h.f);
		expect(out.kind).toBe("result");
		expect(posts(h.calls)).toBe(1);
		expect(k.gets()).toBe(0);
		expect(h.calls.length).toBe(1);
	});

	test("after a step-up it sends the same body once more", async () => {
		const h = hub(okRoutes, [STEP, STARTED]);
		const k = creds();
		const out = await withStepUp(() => postDeploy(BODY, h.f), needs, k.c, h.f);
		expect(out).toEqual({
			kind: "result",
			result: {
				kind: "started",
				runId: 7,
				runUrl: "https://github.com/o/a/actions/runs/7",
			},
		});
		expect(h.calls.map((c) => c.path)).toEqual([
			"/api/deploys",
			"/auth/step-up/start",
			"/auth/step-up/finish",
			"/api/deploys",
		]);
		expect(h.calls[0].body).toBe(h.calls[3].body);
		expect(k.gets()).toBe(1);
	});

	test("a second step-up answer stops with a fixed text: two posts, one check", async () => {
		const h = hub(okRoutes, [STEP, STEP, STEP]);
		const k = creds();
		const out = await withStepUp(() => postDeploy(BODY, h.f), needs, k.c, h.f);
		expect(out).toEqual({ kind: "problem", problem: "still_needed" });
		expect(posts(h.calls)).toBe(2);
		expect(h.calls.filter((c) => c.path.endsWith("/start")).length).toBe(1);
		expect(h.calls.filter((c) => c.path.endsWith("/finish")).length).toBe(1);
	});

	test("a cancelled passkey sends nothing more", async () => {
		const h = hub(okRoutes, [STEP, STARTED]);
		const k = creds(() => {
			throw new DOMException("x", "NotAllowedError");
		});
		const out = await withStepUp(() => postDeploy(BODY, h.f), needs, k.c, h.f);
		expect(out).toEqual({ kind: "problem", problem: "cancelled" });
		expect(posts(h.calls)).toBe(1);
		expect(h.calls.some((c) => c.path.endsWith("/finish"))).toBe(false);
	});

	test("a null credential is a cancel", async () => {
		const h = hub(okRoutes, [STEP, STARTED]);
		const k = creds(() => null);
		const out = await withStepUp(() => postDeploy(BODY, h.f), needs, k.c, h.f);
		expect(out).toEqual({ kind: "problem", problem: "cancelled" });
		expect(posts(h.calls)).toBe(1);
	});

	test("a failed check sends nothing more and is not tried again", async () => {
		const h = hub({ ...okRoutes, "/auth/step-up/finish": { status: 403 } }, [
			STEP,
			STARTED,
		]);
		const k = creds();
		const out = await withStepUp(() => postDeploy(BODY, h.f), needs, k.c, h.f);
		expect(out).toEqual({ kind: "problem", problem: "refused" });
		expect(posts(h.calls)).toBe(1);
		expect(k.gets()).toBe(1);
	});

	test("429 is limited, 401 is signed out", async () => {
		const a = hub({ ...okRoutes, "/auth/step-up/start": { status: 429 } }, [
			STEP,
		]);
		expect(
			await withStepUp(() => postDeploy(BODY, a.f), needs, creds().c, a.f),
		).toEqual({ kind: "problem", problem: "limited" });
		for (const path of ["/auth/step-up/start", "/auth/step-up/finish"]) {
			const b = hub({ ...okRoutes, [path]: { status: 401 } }, [STEP]);
			expect(
				await withStepUp(() => postDeploy(BODY, b.f), needs, creds().c, b.f),
			).toEqual({ kind: "problem", problem: "signed_out" });
		}
	});

	test("a 403 with no body or another body never opens the prompt", async () => {
		for (const r of [
			{ status: 403 },
			{ status: 403, body: { error: "other" } },
			{ status: 403, body: "step_up_required" },
		]) {
			const h = hub(okRoutes, [r]);
			const k = creds();
			const out = await withStepUp(
				() => postDeploy(BODY, h.f),
				needs,
				k.c,
				h.f,
			);
			expect(out.kind).toBe("result");
			expect(k.gets()).toBe(0);
			expect(h.calls.length).toBe(1);
		}
	});

	test("a screen that went away neither prompts nor sends again", async () => {
		const h = hub(okRoutes, [STEP, STARTED]);
		const k = creds();
		let alive = true;
		const out = await withStepUp(
			async () => {
				const r = await postDeploy(BODY, h.f);
				alive = false;
				return r;
			},
			needs,
			k.c,
			h.f,
			() => alive,
		);
		expect(out.kind).toBe("problem");
		expect(k.gets()).toBe(0);
		expect(posts(h.calls)).toBe(1);
	});
});

describe("stepUp", () => {
	test("a good ceremony is null; the texts are fixed and say nothing was started", async () => {
		const h = hub(okRoutes);
		expect(await stepUp(creds().c, h.f)).toBeNull();
		expect(h.calls[0].body).toBe("{}");
		for (const t of Object.values(STEP_UP_TEXT)) {
			expect(t).toContain("The deploy was not started.");
		}
	});

	test("a start with a bad body is a failure, never shown", async () => {
		const h = hub({ ...okRoutes, "/auth/step-up/start": { status: 500 } });
		expect(await stepUp(creds().c, h.f)).toBe("failed");
	});
});
