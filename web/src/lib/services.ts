// The service view: turns the stream's `services` items (source `contract`,
// key `service/<name>`) into one row per service. Pure functions.
import { formatUtc } from "./repos";
import type { StreamItem } from "./stream";

export type Tone = "ok" | "warn" | "loss" | "muted" | "plain";

export type ServiceRow = {
	key: string;
	name: string;
	state: string;
	stateText: string;
	tone: Tone;
	version: string | null;
	lastSeen: string;
};

function describe(
	state: string,
	contract: boolean,
	stale: boolean,
): { state: string; text: string; tone: Tone } {
	if (state === "no_contract" || !contract) {
		return { state: "no_contract", text: "no contract yet", tone: "muted" };
	}
	switch (state) {
		case "unknown":
			return { state, text: "not seen yet", tone: "muted" };
		case "fresh":
			return stale
				? { state: "stale", text: "stale", tone: "warn" }
				: { state, text: "fresh", tone: "ok" };
		case "stale":
			return { state, text: "stale", tone: "warn" };
		case "down":
			return { state, text: "down", tone: "loss" };
		default:
			return { state, text: state, tone: "plain" };
	}
}

export function serviceRows(
	items: ReadonlyMap<string, StreamItem>,
): ServiceRow[] {
	const rows: ServiceRow[] = [];
	for (const it of items.values()) {
		if (
			it.topic !== "services" ||
			it.source !== "contract" ||
			!it.key.startsWith("service/")
		) {
			continue;
		}
		const b = it.body;
		if (typeof b !== "object" || b === null || Array.isArray(b)) continue;
		const o = b as Record<string, unknown>;
		if (typeof o.name !== "string" || typeof o.state !== "string") continue;
		const d = describe(o.state, o.contract !== false, it.stale);
		const hasStatus = typeof o.status === "object" && o.status !== null;
		let lastSeen = "never";
		if (d.state === "fresh") {
			lastSeen = "now";
		} else if (hasStatus) {
			const t = new Date(it.fetched_at_ms);
			lastSeen = Number.isNaN(t.getTime())
				? String(it.fetched_at_ms)
				: formatUtc(t);
		}
		rows.push({
			key: it.key,
			name: o.name,
			state: d.state,
			stateText: d.text,
			tone: d.tone,
			version: typeof o.version === "string" ? o.version : null,
			lastSeen,
		});
	}
	rows.sort((a, b) =>
		a.name < b.name
			? -1
			: a.name > b.name
				? 1
				: a.key < b.key
					? -1
					: a.key > b.key
						? 1
						: 0,
	);
	return rows;
}
