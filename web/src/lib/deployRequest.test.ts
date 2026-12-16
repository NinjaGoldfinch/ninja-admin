import { describe, expect, test } from "vitest";
import { deployBody, postDeploy } from "./deployRequest";

const BODY = deployBody("svc", "staging", "v1.2.3", "0123456789abcdef0123");

const answer = (status: number, body?: unknown, raw?: string) => {
	const calls: { path: string; init: RequestInit }[] = [];
	const f = async (path: string, init: RequestInit = {}) => {
		calls.push({ path, init });
		return new Response(
			raw ?? (body === undefined ? null : JSON.stringify(body)),
			{
				status,
			},
		);
	};
	return { f, calls };
};

describe("deployBody", () => {
	test("a staging and a production deploy have exactly four keys", () => {
		expect(
			Object.keys(deployBody("a", "staging", "v1.0.0", "id")).sort(),
		).toEqual(["env", "request_id", "service", "version"]);
		expect(Object.keys(deployBody("a", "prod", "v1.0.0", "id")).sort()).toEqual(
			["env", "request_id", "service", "version"],
		);
	});

	test("a break-glass deploy adds the trimmed reason, and no other does", () => {
		const b = deployBody("a", "prod", "v1.0.0", "id", "a real reason");
		expect(Object.keys(b).sort()).toEqual([
			"break_glass_reason",
			"env",
			"request_id",
			"service",
			"version",
		]);
		expect(JSON.stringify(deployBody("a", "prod", "v1", "id"))).not.toContain(
			"break_glass",
		);
	});
});

describe("postDeploy", () => {
	test("posts JSON to /api/deploys with the session cookie", async () => {
		const h = answer(202, { run_id: 7, run_url: "u" });
		await postDeploy(BODY, h.f);
		expect(h.calls[0].path).toBe("/api/deploys");
		expect(h.calls[0].init.method).toBe("POST");
		expect(h.calls[0].init.credentials).toBe("same-origin");
		expect(JSON.parse(String(h.calls[0].init.body))).toEqual(BODY);
	});

	test("202 is started with the checked fields", async () => {
		expect(
			await postDeploy(
				BODY,
				answer(202, {
					request_id: "x",
					run_id: 7,
					run_url: "https://github.com/o/a/actions/runs/7",
				}).f,
			),
		).toEqual({
			kind: "started",
			runId: 7,
			runUrl: "https://github.com/o/a/actions/runs/7",
		});
	});

	test("a 202 with odd or no fields is still started, with no link", async () => {
		const none = { kind: "started", runId: null, runUrl: null };
		expect(
			await postDeploy(BODY, answer(202, { run_id: "7", run_url: 5 }).f),
		).toEqual(none);
		expect(await postDeploy(BODY, answer(202, {}).f)).toEqual(none);
		expect(await postDeploy(BODY, answer(202, [1]).f)).toEqual(none);
		expect(
			await postDeploy(BODY, answer(202, undefined, "not json").f),
		).toEqual(none);
	});

	test("403 with the step_up_required body is step_up; other 403s are not", async () => {
		expect(
			await postDeploy(BODY, answer(403, { error: "step_up_required" }).f),
		).toEqual({ kind: "step_up" });
		expect(await postDeploy(BODY, answer(403).f)).toEqual({
			kind: "no_answer",
		});
		expect(await postDeploy(BODY, answer(403, { error: "other" }).f)).toEqual({
			kind: "refused",
			error: "other",
		});
	});

	test("a non-403 answer with error step_up_required is a plain refusal", async () => {
		for (const status of [400, 409, 422, 500]) {
			expect(
				await postDeploy(BODY, answer(status, { error: "step_up_required" }).f),
			).toEqual({ kind: "refused", error: "step_up_required" });
		}
	});

	test("401 is signed out", async () => {
		expect(await postDeploy(BODY, answer(401).f)).toEqual({
			kind: "signed_out",
		});
	});

	test("a JSON answer with an error name is refused, whatever its status", async () => {
		for (const [status, error] of [
			[409, "under_way"],
			[422, "no_deploy"],
			[429, "rate_limited"],
			[502, "dispatch_unknown"],
			[503, "board_stale"],
		] as const) {
			expect(
				await postDeploy(BODY, answer(status, { error, message: "x" }).f),
			).toEqual({
				kind: "refused",
				error,
			});
		}
	});

	test("the message is never read or returned", async () => {
		const r = await postDeploy(
			BODY,
			answer(502, { error: "dispatch_unknown", message: "secret-marker" }).f,
		);
		expect(JSON.stringify(r)).not.toContain("secret-marker");
	});

	test("no JSON, no error name or a network failure is no answer", async () => {
		expect(await postDeploy(BODY, answer(502, undefined, "<html>").f)).toEqual({
			kind: "no_answer",
		});
		expect(await postDeploy(BODY, answer(500, { error: 5 }).f)).toEqual({
			kind: "no_answer",
		});
		expect(
			await postDeploy(BODY, answer(500, { error: "<b>x</b>" }).f),
		).toEqual({
			kind: "no_answer",
		});
		expect(await postDeploy(BODY, answer(500, [1]).f)).toEqual({
			kind: "no_answer",
		});
		const f = async () => {
			throw new TypeError("network down");
		};
		expect(await postDeploy(BODY, f)).toEqual({ kind: "no_answer" });
	});
});
