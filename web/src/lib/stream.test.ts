import { describe, expect, test } from "vitest";
import { FakeSource, item } from "./fakeSource";
import { connectStream } from "./stream";

function setup() {
	const src = new FakeSource();
	let opened = 0;
	const stream = connectStream("/api/stream", () => {
		opened += 1;
		return src;
	});
	return { src, stream, opened: () => opened };
}

describe("connectStream", () => {
	test("a snapshot fills the items", () => {
		const { src, stream } = setup();
		src.emit("snapshot", {
			items: [item("github", "a", 1), item("github", "b", 2)],
		});
		expect(stream.current().items.size).toBe(2);
		expect(stream.item("github", "a")?.body).toBe(1);
	});

	test("a second snapshot replaces everything", () => {
		const { src, stream } = setup();
		src.emit("snapshot", {
			items: [item("github", "a", 1), item("github", "b", 2)],
		});
		src.emit("snapshot", { items: [item("github", "b", 3)] });
		expect(stream.item("github", "a")).toBeUndefined();
		expect(stream.item("github", "b")?.body).toBe(3);
	});

	test("a topic event updates one item and a stale change shows", () => {
		const { src, stream } = setup();
		src.emit("snapshot", {
			items: [item("github", "a", 1), item("github", "b", 2)],
		});
		src.emit("repos", item("github", "a", 9, { stale: true }));
		expect(stream.item("github", "a")?.body).toBe(9);
		expect(stream.item("github", "a")?.stale).toBe(true);
		expect(stream.item("github", "b")?.body).toBe(2);
	});

	test("removed deletes the item, and a null body is kept", () => {
		const { src, stream } = setup();
		src.emit("repos", item("github", "a", null));
		expect(stream.item("github", "a")?.body).toBeNull();
		src.emit("repos", item("github", "a", null, { removed: true }));
		expect(stream.item("github", "a")).toBeUndefined();
	});

	test("bad JSON and badly shaped items are ignored", () => {
		const { src, stream } = setup();
		src.emit("repos", "{not json");
		src.emit("repos", { source: "github" });
		src.emit("snapshot", "nope");
		src.emit("snapshot", { items: [{ nope: 1 }, item("github", "a", 1)] });
		expect(stream.current().items.size).toBe(1);
	});

	test("it never reconnects by itself", () => {
		const { src, stream, opened } = setup();
		src.emit("error", "");
		expect(stream.current().status).toBe("connecting");
		src.emit("open", "");
		expect(stream.current().status).toBe("live");
		expect(opened()).toBe(1);
	});

	test("error with a closed source gives closed", () => {
		const { src, stream } = setup();
		src.readyState = 2;
		src.emit("error", "");
		expect(stream.current().status).toBe("closed");
	});

	test("subscribers are told and can unsubscribe", () => {
		const { src, stream } = setup();
		const seen: number[] = [];
		const off = stream.subscribe((s) => seen.push(s.items.size));
		src.emit("repos", item("github", "a", 1));
		off();
		src.emit("repos", item("github", "b", 1));
		expect(seen).toEqual([0, 1]);
	});

	test("close closes the source", () => {
		const { src, stream } = setup();
		stream.close();
		expect(src.closed).toBe(true);
	});
});

describe("connectStream with a session check", () => {
	function withCheck(result: () => Promise<"ok" | "signed_out" | "unknown">) {
		const src = new FakeSource();
		let opened = 0;
		let checks = 0;
		const stream = connectStream(
			"/api/stream",
			() => {
				opened += 1;
				return src;
			},
			() => {
				checks += 1;
				return result();
			},
		);
		return { src, stream, opened: () => opened, checks: () => checks };
	}
	const settle = () => new Promise((r) => setTimeout(r, 0));

	test("signed_out closes the source, sets the status and opens nothing more", async () => {
		const { src, stream, opened, checks } = withCheck(async () => "signed_out");
		src.emit("error", "");
		await settle();
		expect(src.closed).toBe(true);
		expect(stream.current().status).toBe("signed_out");
		expect(opened()).toBe(1);
		src.emit("error", "");
		await settle();
		expect(checks()).toBe(1);
		expect(opened()).toBe(1);
	});

	test("a burst of errors runs one check", async () => {
		let release: (v: "ok") => void = () => {};
		const { src, checks } = withCheck(
			() => new Promise((r) => (release = r as (v: "ok") => void)),
		);
		src.emit("error", "");
		src.emit("error", "");
		src.emit("error", "");
		expect(checks()).toBe(1);
		release("ok");
		await settle();
		src.emit("error", "");
		expect(checks()).toBe(2);
	});

	test.each(["ok", "unknown"] as const)("%s changes nothing", async (r) => {
		const { src, stream } = withCheck(async () => r);
		src.emit("error", "");
		await settle();
		expect(src.closed).toBe(false);
		expect(stream.current().status).toBe("connecting");
	});

	test("a rejected check counts as unknown", async () => {
		const { src, stream } = withCheck(() => Promise.reject(new Error("x")));
		src.emit("error", "");
		await settle();
		expect(src.closed).toBe(false);
		expect(stream.current().status).toBe("connecting");
	});

	test("close before the check settles leaves the status alone", async () => {
		let release: (v: "signed_out") => void = () => {};
		const { src, stream } = withCheck(
			() => new Promise((r) => (release = r as (v: "signed_out") => void)),
		);
		src.emit("error", "");
		stream.close();
		release("signed_out");
		await settle();
		expect(stream.current().status).not.toBe("signed_out");
	});

	test("an error dropped while a check runs is checked again once the source is closed", async () => {
		const answers: ((v: "unknown" | "signed_out") => void)[] = [];
		const { src, stream, checks } = withCheck(
			() => new Promise((r) => answers.push(r)),
		);
		src.emit("error", "");
		src.readyState = 2;
		src.emit("error", "");
		expect(checks()).toBe(1);
		answers[0]("unknown");
		await settle();
		expect(checks()).toBe(2);
		answers[1]("signed_out");
		await settle();
		expect(stream.current().status).toBe("signed_out");
		expect(src.closed).toBe(true);
	});

	test("a dropped error with the source still open runs no extra check", async () => {
		const answers: ((v: "unknown") => void)[] = [];
		const { src, checks } = withCheck(
			() => new Promise((r) => answers.push(r as (v: "unknown") => void)),
		);
		src.emit("error", "");
		src.emit("error", "");
		answers[0]("unknown");
		await settle();
		expect(checks()).toBe(1);
	});

	test("with no check an error does nothing more", () => {
		const { src, stream } = setup();
		src.emit("error", "");
		expect(stream.current().status).toBe("connecting");
	});
});
