import { expect, test } from "vitest";
import {
	bumpBody,
	getPreview,
	postBump,
	postPrerelease,
	postRelease,
	prereleaseBody,
	releaseBody,
} from "./releaseRequest";

const SHA = "0123456789abcdef0123456789abcdef01234567";

const reply = (status: number, body?: unknown) => async () =>
	new Response(body === undefined ? null : JSON.stringify(body), { status });

test("the body has exactly its keys, and notes only when given", () => {
	expect(
		Object.keys(releaseBody("s", "v1.0.1", SHA, "id", null)).sort(),
	).toEqual(["commit", "request_id", "service", "version"]);
	expect(releaseBody("s", "v1.0.1", SHA, "id", "n\n2")).toEqual({
		service: "s",
		version: "v1.0.1",
		commit: SHA,
		request_id: "id",
		notes: "n\n2",
	});
});

test("the post sends the given text as it is", async () => {
	const seen: { path: string; init?: RequestInit }[] = [];
	const body = releaseBody("s", "v1.0.1", SHA, "id", null);
	const text = JSON.stringify(body);
	await postRelease(
		body,
		async (path, init) => {
			seen.push({ path, init });
			return new Response("{}", { status: 500 });
		},
		text,
	);
	expect(seen[0]?.path).toBe("/api/releases");
	expect(seen[0]?.init?.method).toBe("POST");
	expect(seen[0]?.init?.body).toBe(text);
});

const post = (status: number, body?: unknown) =>
	postRelease(releaseBody("s", "v1.0.1", SHA, "id", null), reply(status, body));

test("201 is tagged, with the checked tag and commit", async () => {
	expect(await post(201, { tag: "v1.0.1", commit: SHA, tag_url: "x" })).toEqual(
		{
			kind: "tagged",
			tag: "v1.0.1",
			commit: SHA,
		},
	);
	expect(await post(201, { tag: 3 })).toEqual({
		kind: "tagged",
		tag: null,
		commit: null,
	});
	const unreadable = async () => new Response("<html", { status: 201 });
	expect(
		await postRelease(releaseBody("s", "v", SHA, "id", null), unreadable),
	).toEqual({ kind: "tagged", tag: null, commit: null });
});

test("401, step-up, refusals and no answer map to their kinds", async () => {
	expect(await post(401, {})).toEqual({ kind: "signed_out" });
	expect(await post(403, { error: "step_up_required" })).toEqual({
		kind: "step_up",
	});
	expect(await post(409, { error: "under_way" })).toEqual({
		kind: "refused",
		error: "under_way",
		maybeCreated: false,
	});
	expect(
		await post(502, {
			error: "ref_unknown",
			maybe_created: true,
			message: "m",
		}),
	).toEqual({ kind: "refused", error: "ref_unknown", maybeCreated: true });
	expect(
		await post(502, { error: "tag_not_verified", reason: "unknown_key" }),
	).toEqual({
		kind: "refused",
		error: "tag_not_verified",
		reason: "unknown_key",
		maybeCreated: false,
	});
	// A reason is kept only for tag_not_verified, and only as a name.
	expect(
		await post(409, { error: "tag_exists", reason: "unknown_key" }),
	).toEqual({ kind: "refused", error: "tag_exists", maybeCreated: false });
	expect(
		await post(502, { error: "tag_not_verified", reason: "Bad <b>" }),
	).toEqual({
		kind: "refused",
		error: "tag_not_verified",
		maybeCreated: false,
	});
	expect(await post(500, { error: "Bad Name" })).toEqual({ kind: "no_answer" });
	expect(await post(500, {})).toEqual({ kind: "no_answer" });
	expect(await post(500)).toEqual({ kind: "no_answer" });
	const down = async () => {
		throw new TypeError("down");
	};
	expect(
		await postRelease(releaseBody("s", "v", SHA, "id", null), down),
	).toEqual({ kind: "no_answer" });
});

test("the preview url encodes the service", async () => {
	const urls: string[] = [];
	const f = async (path: string) => {
		urls.push(path);
		return new Response("{}", { status: 422 });
	};
	await getPreview("a b&c", f);
	expect(urls).toEqual(["/api/releases?service=a%20b%26c"]);
	await getPreview("s", f, { fresh: true });
	await getPreview("s", f, { fresh: false });
	expect(urls.slice(1)).toEqual([
		"/api/releases?service=s&fresh=1",
		"/api/releases?service=s",
	]);
});

test("the preview answers map to their kinds", async () => {
	const ok = {
		service: "s",
		repo: "o/s",
		signing_set: true,
		default_branch: "main",
		commit: SHA,
		latest_stable: null,
		commits: null,
		commits_total: null,
		commits_cut: false,
		checks: { not_green: [], not_green_cut: false },
		version_file: {
			path: "Cargo.toml",
			kind: "cargo",
			value: "0.1.0",
			value_cut: false,
			refusal: null,
		},
		proposals: { patch: "v0.0.1", minor: "v0.1.0", major: "v1.0.0" },
		results: [],
		latest_request: null,
	};
	expect((await getPreview("s", reply(200, ok))).kind).toBe("ok");
	expect(await getPreview("s", reply(200, { nope: 1 }))).toEqual({
		kind: "no_answer",
	});
	expect(await getPreview("s", reply(401, {}))).toEqual({ kind: "signed_out" });
	expect(await getPreview("s", reply(422, { error: "no_release" }))).toEqual({
		kind: "refused",
		error: "no_release",
	});
	expect(await getPreview("s", reply(429, { error: "rate_limited" }))).toEqual({
		kind: "refused",
		error: "rate_limited",
	});
	expect(await getPreview("s", reply(500))).toEqual({ kind: "no_answer" });
});

test("the alpha body has exactly three keys", () => {
	const b = prereleaseBody("s", SHA, "id");
	expect(Object.keys(b).sort()).toEqual(["commit", "request_id", "service"]);
	expect(b).toEqual({ service: "s", commit: SHA, request_id: "id" });
});

const alpha = (status: number, body?: unknown) =>
	postPrerelease(prereleaseBody("s", SHA, "id"), reply(status, body));

test("the alpha post goes to its own route with the given text", async () => {
	const seen: { path: string; init?: RequestInit }[] = [];
	const body = prereleaseBody("s", SHA, "id");
	const text = JSON.stringify(body);
	const f = async (path: string, init?: RequestInit) => {
		seen.push({ path, init });
		throw new TypeError("down");
	};
	expect((await postPrerelease(body, f, text)).kind).toBe("no_answer");
	await postPrerelease(body, f, text);
	expect(seen[0]?.path).toBe("/api/releases/prerelease");
	expect(seen[0]?.init?.method).toBe("POST");
	expect(seen[0]?.init?.body).toBe(text);
	expect(seen[1]?.init?.body).toBe(seen[0]?.init?.body);
});

test("202 is started, with a checked run id and never run_url", async () => {
	expect(
		await alpha(202, { run_id: 55, run_url: "https://evil.example" }),
	).toEqual({ kind: "started", runId: 55 });
	for (const id of [0, -1, 1.5, "7", 2 ** 53, null]) {
		expect(await alpha(202, { run_id: id }), String(id)).toEqual({
			kind: "started",
			runId: null,
		});
	}
	const unreadable = async () => new Response("<html", { status: 202 });
	expect(
		await postPrerelease(prereleaseBody("s", SHA, "id"), unreadable),
	).toEqual({ kind: "started", runId: null });
});

test("alpha answers: step_up, signed_out, refused and no_answer", async () => {
	expect(await alpha(403, { error: "step_up_required" })).toEqual({
		kind: "step_up",
	});
	expect(await alpha(401, { error: "step_up_required" })).toEqual({
		kind: "signed_out",
	});
	expect(await alpha(409, { error: "head_moved", message: "evil" })).toEqual({
		kind: "refused",
		error: "head_moved",
		maybeStarted: false,
	});
	expect(
		await alpha(502, { error: "dispatch_unknown", maybe_started: true }),
	).toEqual({ kind: "refused", error: "dispatch_unknown", maybeStarted: true });
	expect(await alpha(502, { error: "x", maybe_started: "true" })).toEqual({
		kind: "refused",
		error: "x",
		maybeStarted: false,
	});
	expect(await alpha(500, { error: "Bad Name" })).toEqual({
		kind: "no_answer",
	});
	expect(await alpha(500, {})).toEqual({ kind: "no_answer" });
	expect(await alpha(500)).toEqual({ kind: "no_answer" });
	expect(await alpha(200, { error: "step_up_required" })).toEqual({
		kind: "refused",
		error: "step_up_required",
		maybeStarted: false,
	});
});

test("postRelease keeps reason for ref_refused only when exactly ruleset", async () => {
	expect(await post(502, { error: "ref_refused", reason: "ruleset" })).toEqual({
		kind: "refused",
		error: "ref_refused",
		reason: "ruleset",
		maybeCreated: false,
	});
	for (const r of ["Ruleset", "ruleset ", "other", 5, null]) {
		expect(
			await post(502, { error: "ref_refused", reason: r }),
			String(r),
		).toEqual({ kind: "refused", error: "ref_refused", maybeCreated: false });
	}
	expect(await post(502, { error: "ref_refused" })).toEqual({
		kind: "refused",
		error: "ref_refused",
		maybeCreated: false,
	});
	// A ruleset reason on another error is dropped.
	expect(await post(502, { error: "tag_refused", reason: "ruleset" })).toEqual({
		kind: "refused",
		error: "tag_refused",
		maybeCreated: false,
	});
	expect(
		await post(502, { error: "tag_not_verified", reason: "unknown_key" }),
	).toMatchObject({ reason: "unknown_key" });
});

test("bumpBody has exactly four keys", () => {
	expect(Object.keys(bumpBody("s", "1.2.4", SHA, "id")).sort()).toEqual([
		"commit",
		"request_id",
		"service",
		"version",
	]);
});

test("postBump sends the given text to its path", async () => {
	const seen: { path: string; init?: RequestInit }[] = [];
	const body = bumpBody("s", "1.2.4", SHA, "id");
	const text = JSON.stringify(body);
	await postBump(
		body,
		async (path, init) => {
			seen.push({ path, init });
			return new Response("{}", { status: 500 });
		},
		text,
	);
	expect(seen[0]?.path).toBe("/api/releases/bump");
	expect(seen[0]?.init?.method).toBe("POST");
	expect(seen[0]?.init?.body).toBe(text);
});

const bump = (status: number, body?: unknown) =>
	postBump(bumpBody("s", "1.2.4", SHA, "id"), reply(status, body));

test("postBump reads pr_number from a 201 and ignores pr_url", async () => {
	expect(
		await bump(201, { pr_number: 7, pr_url: "https://evil.example/x" }),
	).toEqual({ kind: "opened", prNumber: 7 });
	for (const n of [0, -1, 1.5, "7", null]) {
		expect(await bump(201, { pr_number: n }), String(n)).toEqual({
			kind: "opened",
			prNumber: null,
		});
	}
	// An unreadable 201 is still opened.
	expect(
		await postBump(bumpBody("s", "1.2.4", SHA, "id"), async () => {
			return new Response("not json", { status: 201 });
		}),
	).toEqual({ kind: "opened", prNumber: null });
});

test("postBump answers step-up, signed-out and no answer", async () => {
	expect(await bump(403, { error: "step_up_required" })).toEqual({
		kind: "step_up",
	});
	expect(await bump(401, {})).toEqual({ kind: "signed_out" });
	expect(
		await postBump(bumpBody("s", "1.2.4", SHA, "id"), async () => {
			throw new Error("net");
		}),
	).toEqual({ kind: "no_answer" });
	expect(await bump(502, { error: "Bad Name" })).toEqual({ kind: "no_answer" });
	expect(await bump(502, "x")).toEqual({ kind: "no_answer" });
});

test("postBump keeps only the checked extras of a refusal", async () => {
	expect(
		await bump(409, { error: "branch_exists", branch: "release-bump/v1.2.4" }),
	).toEqual({
		kind: "refused",
		error: "branch_exists",
		branchLeft: false,
		branch: "release-bump/v1.2.4",
	});
	expect(
		await bump(502, { error: "branch_refused", reason: "ruleset" }),
	).toMatchObject({ reason: "ruleset" });
	expect(
		await bump(502, { error: "branch_refused", reason: "Ruleset" }),
	).not.toHaveProperty("reason");
	expect(await bump(409, { error: "bump_open", pr_number: 5 })).toMatchObject({
		prNumber: 5,
	});
	expect(
		await bump(409, { error: "bump_open", pr_number: 0 }),
	).not.toHaveProperty("prNumber");
	expect(
		await bump(422, { error: "bump_file", path: "uv.lock" }),
	).toMatchObject({ path: "uv.lock" });
	expect(
		await bump(422, { error: "bump_file", path: "x".repeat(201) }),
	).not.toHaveProperty("path");
	// No step, branch left.
	expect(
		await bump(502, {
			error: "bump_unknown",
			message: "evil",
			branch_left: true,
		}),
	).toEqual({
		kind: "refused",
		error: "bump_unknown",
		branchLeft: true,
	});
});

test("a bare 429 is limited, a 429 with an error name is refused, a bare 403 is no answer", async () => {
	const bare = (status: number, text: string) => async () =>
		new Response(text, { status });
	const calls: Array<
		(f: () => Promise<Response>) => Promise<{ kind: string }>
	> = [
		(f) => postRelease(releaseBody("s", "v1.0.1", SHA, "id", null), f),
		(f) => postPrerelease(prereleaseBody("s", SHA, "id"), f),
		(f) => postBump(bumpBody("s", "v1.0.1", SHA, "id"), f),
		(f) => getPreview("s", f),
	];
	for (const call of calls) {
		expect((await call(bare(429, ""))).kind).toBe("limited");
		expect((await call(bare(429, "<html>Too many</html>"))).kind).toBe(
			"limited",
		);
		expect((await call(bare(429, "{}"))).kind).toBe("limited");
		expect((await call(bare(403, ""))).kind).toBe("no_answer");
		expect((await call(bare(429, '{"error":"rate_limited"}'))).kind).toBe(
			"refused",
		);
	}
});
