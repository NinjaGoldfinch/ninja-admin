export const SECTIONS = [
	{ id: "repositories", label: "Repositories" },
	{ id: "services", label: "Services" },
	{ id: "ship", label: "Release and deploy" },
	{ id: "hosts", label: "Hosts" },
	{ id: "storage", label: "Storage" },
	{ id: "traffic", label: "Traffic" },
	{ id: "audit", label: "Audit" },
] as const;

export type Section = (typeof SECTIONS)[number];
export type SectionId = Section["id"];

// The hub's rule for a service name (`valid_name` in crates/hub/src/registry.rs):
// a lowercase letter, then lowercase letters, digits and dashes, at most 63
// characters. A test reads registry.rs and fails if that rule changes.
export const SERVICE_NAME = /^[a-z][a-z0-9-]{0,62}$/;

export const validServiceName = (name: string): boolean =>
	SERVICE_NAME.test(name);

export type Route = { section: Section; service: string | null };

const SHIP = SECTIONS.find((s) => s.id === "ship") ?? SECTIONS[0];

/**
 * `#/<id>` maps to its section. `#/deploys` and `#/releases` (the old sections)
 * open Release and deploy, and `#/ship/<service>` opens it with that service
 * chosen when the name is valid. Anything else is Repositories.
 */
export function routeFromHash(hash: string): Route {
	const named = /^#\/ship\/(.*)$/.exec(hash);
	if (named !== null) {
		return validServiceName(named[1])
			? { section: SHIP, service: named[1] }
			: { section: SECTIONS[0], service: null };
	}
	const match = /^#\/([a-z]+)$/.exec(hash);
	if (match?.[1] === "deploys" || match?.[1] === "releases") {
		return { section: SHIP, service: null };
	}
	return {
		section: SECTIONS.find((s) => s.id === match?.[1]) ?? SECTIONS[0],
		service: null,
	};
}

export const sectionFromHash = (hash: string): Section =>
	routeFromHash(hash).section;
