export const SECTIONS = [
	{ id: "repositories", label: "Repositories" },
	{ id: "services", label: "Services" },
	{ id: "deploys", label: "Deploys" },
	{ id: "releases", label: "Releases" },
	{ id: "hosts", label: "Hosts" },
	{ id: "storage", label: "Storage" },
	{ id: "traffic", label: "Traffic" },
	{ id: "audit", label: "Audit" },
] as const;

export type Section = (typeof SECTIONS)[number];
export type SectionId = Section["id"];

/** `#/<id>` maps to its section; anything else is Repositories. */
export function sectionFromHash(hash: string): Section {
	const match = /^#\/([a-z]+)$/.exec(hash);
	return SECTIONS.find((s) => s.id === match?.[1]) ?? SECTIONS[0];
}
