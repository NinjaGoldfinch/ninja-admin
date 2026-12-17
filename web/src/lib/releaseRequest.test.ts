import { expect, test } from "vitest";
import { getPreview, postRelease, releaseBody } from "./releaseRequest";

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
