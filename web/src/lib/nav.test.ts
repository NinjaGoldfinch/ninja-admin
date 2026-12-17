import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
import {
	routeFromHash,
	SECTIONS,
	sectionFromHash,
	validServiceName,
} from "./nav";

test("there are seven sections in a fixed order", () => {
	expect(SECTIONS.map((s) => s.label)).toEqual([
		"Repositories",
		"Services",
		"Release and deploy",
		"Hosts",
		"Storage",
		"Traffic",
		"Audit",
	]);
	expect(SECTIONS.map((s) => s.id)).toEqual([
		"repositories",
		"services",
		"ship",
		"hosts",
		"storage",
		"traffic",
		"audit",
	]);
});

test("a hash route picks its section", () => {
	for (const s of SECTIONS) expect(sectionFromHash(`#/${s.id}`).id).toBe(s.id);
	expect(routeFromHash("#/ship").service).toBeNull();
});

test("the old #/deploys and #/releases open Release and deploy", () => {
	expect(routeFromHash("#/deploys")).toEqual({
		section: SECTIONS[2],
		service: null,
	});
	expect(sectionFromHash("#/releases").id).toBe("ship");
});

test("#/ship/<service> opens it with that service chosen", () => {
	expect(routeFromHash("#/ship/ninja-admin")).toEqual({
		section: SECTIONS[2],
		service: "ninja-admin",
	});
	expect(routeFromHash(`#/ship/a${"b".repeat(62)}`).service).toBe(
		`a${"b".repeat(62)}`,
	);
	expect(routeFromHash("#/ship/a1-").service).toBe("a1-");
});

test("a bad service name falls back to Repositories", () => {
	for (const bad of [
		"",
		"Bad",
		"1abc",
		"-abc",
		"a_b",
		`a${"b".repeat(63)}`,
		"a/b",
		"a b",
	]) {
		const r = routeFromHash(`#/ship/${bad}`);
		expect(r.section.id).toBe("repositories");
		expect(r.service).toBeNull();
	}
	expect(sectionFromHash("#/deploys/x").id).toBe("repositories");
	expect(sectionFromHash("#/releases/x").id).toBe("repositories");
});

test("an empty or unknown hash falls back to Repositories", () => {
	expect(sectionFromHash("").id).toBe("repositories");
	expect(sectionFromHash("#").id).toBe("repositories");
	expect(sectionFromHash("#/nope").id).toBe("repositories");
	expect(sectionFromHash("#/services/extra").id).toBe("repositories");
});

test("a path is not a route", () => {
	expect(sectionFromHash("/services").id).toBe("repositories");
	expect(sectionFromHash("services").id).toBe("repositories");
});

// The web keeps its own copy of the hub's rule. If this fails, update
// SERVICE_NAME in nav.ts to match crates/hub/src/registry.rs, then update the
// text below.
test("the service name rule is the hub's valid_name", () => {
	const rust = readFileSync("../crates/hub/src/registry.rs", "utf8");
	const start = rust.indexOf("fn valid_name(");
	const end = rust.indexOf("\n}\n", start) + 2;
	expect(
		rust.slice(start, end),
		"valid_name in crates/hub/src/registry.rs changed: update SERVICE_NAME in web/src/lib/nav.ts too, then this text",
	).toBe(
		[
			"fn valid_name(name: &str) -> bool {",
			"    let mut chars = name.chars();",
			"    name.len() <= 63",
			"        && chars.next().is_some_and(|c| c.is_ascii_lowercase())",
			"        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')",
			"}",
		].join("\n"),
	);
	expect(validServiceName("a-1")).toBe(true);
});
