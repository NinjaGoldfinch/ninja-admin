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
