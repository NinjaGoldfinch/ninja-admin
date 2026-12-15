import { describe, expect, test, vi } from "vitest";
import {
	checkSession,
	getState,
	loginFinish,
	loginStart,
	registerFinish,
	registerStart,
	SIGN_OUT_FAILED,
	signOut,
	signOutThenCheck,
} from "./auth";

type Call = { path: string; init: RequestInit };

function fake(status = 200, body: unknown = {}) {
	const calls: Call[] = [];
	const f = async (path: string, init: RequestInit = {}) => {
		calls.push({ path, init });
		return new Response(JSON.stringify(body), { status });
	};
	return { f, calls };
}

const spies = (["log", "info", "warn", "error", "debug"] as const).map((k) =>
	vi.spyOn(console, k).mockImplementation(() => {}),
);
const JSON_HEADERS = { "Content-Type": "application/json" };

describe("auth calls", () => {
	test("getState is a GET with same-origin credentials", async () => {
		const { f, calls } = fake(200, { first_run: true, setup_code_set: false });
		expect(await getState(f)).toEqual({
			ok: true,
			body: { first_run: true, setup_code_set: false },
		});
		expect(calls).toEqual([
			{
				path: "/auth/state",
				init: { method: "GET", credentials: "same-origin" },
			},
		]);
	});

	test("getState refuses a badly shaped body and reports statuses", async () => {
		expect(await getState(fake(200, { first_run: 1 }).f)).toEqual({
			ok: false,
			status: 0,
		});
		expect(await getState(fake(404, {}).f)).toEqual({ ok: false, status: 404 });
		expect(
			await getState(async () => {
				throw new Error("boom");
			}),
		).toEqual({ ok: false, status: 0 });
	});

	test("registerStart and registerFinish carry the code in the body only", async () => {
		const { f, calls } = fake();
		await registerStart("S3CRET", f);
		await registerFinish("S3CRET", { id: "a", response: { x: "y" } }, f);
		expect(calls[0].path).toBe("/auth/register/start");
		expect(calls[0].init).toEqual({
			method: "POST",
			credentials: "same-origin",
			headers: JSON_HEADERS,
			body: '{"setup_code":"S3CRET"}',
		});
		expect(calls[1].path).toBe("/auth/register/finish");
		expect(JSON.parse(String(calls[1].init.body))).toEqual({
			setup_code: "S3CRET",
			id: "a",
			response: { x: "y" },
		});
		for (const c of calls) {
			expect(c.path).not.toContain("S3CRET");
			expect(JSON.stringify(c.init.headers)).not.toContain("S3CRET");
		}
	});

	test("login calls are POSTs and carry no setup code", async () => {
		const { f, calls } = fake();
		await loginStart(f);
		await loginFinish({ rawId: "AQ" }, f);
		expect(calls[0]).toEqual({
			path: "/auth/login/start",
			init: {
				method: "POST",
				credentials: "same-origin",
				headers: JSON_HEADERS,
				body: "{}",
			},
		});
		expect(calls[1].path).toBe("/auth/login/finish");
		expect(calls[1].init.body).toBe('{"rawId":"AQ"}');
	});

	test("signOut posts {} and answers a boolean", async () => {
		const { f, calls } = fake();
		expect(await signOut(f)).toBe(true);
		expect(calls[0].path).toBe("/api/sign-out");
		expect(calls[0].init.method).toBe("POST");
		expect(calls[0].init.headers).toEqual(JSON_HEADERS);
		expect(await signOut(fake(401).f)).toBe(false);
	});

	test.each([
		[200, "ok"],
		[401, "signed_out"],
		[403, "unknown"],
		[500, "unknown"],
		[503, "unknown"],
	])("checkSession %i is %s", async (status, result) => {
		const { f, calls } = fake(status);
		expect(await checkSession(f)).toBe(result);
		expect(calls[0]).toEqual({
			path: "/api/session",
			init: { method: "GET", credentials: "same-origin" },
		});
	});

	test("checkSession on a network failure is unknown", async () => {
		expect(
			await checkSession(async () => {
				throw new TypeError("network");
			}),
		).toBe("unknown");
	});

	describe("signOutThenCheck", () => {
		const routes = (signOutStatus: number | "net", session: number) => {
			const calls: string[] = [];
			const f = async (path: string) => {
				calls.push(path);
				if (path === "/api/sign-out") {
					if (signOutStatus === "net") throw new TypeError("network");
					return new Response("{}", { status: signOutStatus });
				}
				return new Response("{}", { status: session });
			};
			return { f, calls };
		};

		test("200 is signed_out with one call", async () => {
			const { f, calls } = routes(200, 200);
			expect(await signOutThenCheck(f)).toBe("signed_out");
			expect(calls).toEqual(["/api/sign-out"]);
		});

		test("503 with a live session is failed, after a session check", async () => {
			const { f, calls } = routes(503, 200);
			expect(await signOutThenCheck(f)).toBe("failed");
			expect(calls).toEqual(["/api/sign-out", "/api/session"]);
		});

		test("503 with a gone session is signed_out", async () => {
			const { f } = routes(503, 401);
			expect(await signOutThenCheck(f)).toBe("signed_out");
		});

		test("a network error with an unknown session is failed", async () => {
			const { f } = routes("net", 503);
			expect(await signOutThenCheck(f)).toBe("failed");
		});

		test("the failure text is fixed", () => {
			expect(SIGN_OUT_FAILED).toBe("Could not sign out. Try again.");
		});
	});

	test("nothing reaches the console", () => {
		for (const s of spies) expect(s).not.toHaveBeenCalled();
	});
});
