import { expect, test } from "vitest";
import { SECTIONS, sectionFromHash } from "./nav";

test("there are eight sections in a fixed order", () => {
	expect(SECTIONS.map((s) => s.label)).toEqual([
		"Repositories",
		"Services",
		"Deploys",
		"Releases",
		"Hosts",
		"Storage",
		"Traffic",
		"Audit",
	]);
	expect(SECTIONS.map((s) => s.id)).toEqual([
		"repositories",
		"services",
		"deploys",
		"releases",
		"hosts",
		"storage",
		"traffic",
		"audit",
	]);
});

test("a hash route picks its section", () => {
	for (const s of SECTIONS) expect(sectionFromHash(`#/${s.id}`).id).toBe(s.id);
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
