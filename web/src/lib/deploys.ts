// The deploy board: turns the stream's `deploys` items from the hub's board
// (source `board`, key `deploys/<service>`) into one row per service. Pure
// functions: no Date, Intl or locale call, so the output never depends on the
// time zone. Anything missing or malformed shows as "—", never as a mark.
import type { StreamItem } from "./stream";

export type Tone = "ok" | "warn" | "loss" | "muted" | "plain";

export type DeployRow = {
	key: string;
	service: string;
	stale: boolean;
	latest: string;
	staging: string;
	smoke: string;
	smokeTone: Tone;
	production: string;
	inProgress: string[];
	marks: string;
	marksTone: Tone;
};

const NONE = "—";

type Obj = Record<string, unknown>;

function obj(v: unknown): Obj | null {
	return typeof v === "object" && v !== null && !Array.isArray(v)
		? (v as Obj)
		: null;
}

function text(v: unknown): string | null {
	return typeof v === "string" && v !== "" ? v : null;
}

function smokeOf(v: unknown): { text: string; tone: Tone } {
	switch (v) {
		case "success":
			return { text: "passed", tone: "ok" };
		case "failure":
		case "error":
			return { text: "failed", tone: "loss" };
		case "pending":
			return { text: "pending", tone: "warn" };
		default:
			return { text: NONE, tone: "muted" };
	}
}

const RUN_STATES = new Map([
	["queued", "queued"],
	["waiting", "waiting"],
	["pending", "pending"],
	["in_progress", "in progress"],
]);

function runsOf(v: unknown): string[] {
	if (!Array.isArray(v)) return [];
	const out: string[] = [];
	for (const e of v) {
		const o = obj(e);
		const env = text(o?.environment);
		const state =
			typeof o?.state === "string" ? RUN_STATES.get(o.state) : undefined;
		if (!o || !env || !state) continue;
		const version = text(o.version);
		out.push(version ? `${env} ${version} (${state})` : `${env} (${state})`);
	}
	return out;
}

export function deployRows(
	items: ReadonlyMap<string, StreamItem>,
): DeployRow[] {
	const rows: DeployRow[] = [];
	for (const it of items.values()) {
		if (
			it.topic !== "deploys" ||
			it.source !== "board" ||
			!it.key.startsWith("deploys/")
		) {
			continue;
		}
		const b = obj(it.body);
		const service = text(b?.service);
		if (!b || !service) continue;
		const smoke = smokeOf(obj(b.staging)?.smoke);
		const marks: string[] = [];
		if (b.behind === true) marks.push("behind");
		if (b.mismatch === true) {
			const reported = text(b.contract_version);
			marks.push(reported ? `mismatch (reports ${reported})` : "mismatch");
		}
		let marksTone: Tone = "muted";
		if (marks.length > 0 && !it.stale) {
			marksTone = b.mismatch === true ? "loss" : "warn";
		}
		rows.push({
			key: it.key,
			service,
			stale: it.stale,
			latest: text(obj(b.latest_release)?.tag) ?? NONE,
			staging: text(obj(b.staging)?.version) ?? NONE,
			smoke: smoke.text,
			smokeTone: smoke.tone,
			production: text(obj(b.production)?.version) ?? NONE,
			inProgress: runsOf(b.in_progress),
			marks: marks.length > 0 ? marks.join(", ") : NONE,
			marksTone,
		});
	}
	rows.sort((a, b) =>
		a.service < b.service
			? -1
			: a.service > b.service
				? 1
				: a.key < b.key
					? -1
					: a.key > b.key
						? 1
						: 0,
	);
	return rows;
}
