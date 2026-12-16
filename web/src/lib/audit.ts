// The Audit screen's answer from GET /api/audit: a parser that refuses
// anything off-shape, and formatters that return plain text. Nothing from an
// answer body is logged or kept beyond its checked fields.

import { type FetchLike, realFetch } from "./auth";

export type Outcome = "allowed" | "refused" | "unfinished";
export type SummaryValue = string | number | boolean;

export type AuditItem = {
	id: number;
	at_ms: number;
	who: number | null;
	route: string;
	action: string;
	outcome: Outcome;
	reason: string | null;
	// null on an `unfinished` row: the hub reserves it before any status exists.
	status: number | null;
	// Ordered pairs, so a key such as "__proto__" stays data. Null when the
	// summary was not readable: that row alone shows "(unreadable)".
	summary: SummaryPairs | null;
};

export type SummaryPairs = [string, SummaryValue][];

export type AuditPage = { items: AuditItem[]; next_before: number | null };

export const AUDIT_TEXT = {
	loading: "Loading the audit log…",
	empty: "No audit rows yet.",
	failed: "Cannot read the audit log. Try again.",
} as const;

const OUTCOMES: readonly string[] = ["allowed", "refused", "unfinished"];

const isPlain = (v: unknown): v is Record<string, unknown> =>
	typeof v === "object" && v !== null && !Array.isArray(v);
const isInt = (v: unknown): v is number => Number.isSafeInteger(v);

function parseSummary(v: unknown): SummaryPairs | null {
	// The hub sends null when a stored summary cannot be read: show it empty.
	if (v === null) return [];
	if (!isPlain(v)) return null;
	const out: SummaryPairs = [];
	for (const [k, x] of Object.entries(v)) {
		if (typeof x === "string" || typeof x === "boolean" || isInt(x)) {
			out.push([k, x]);
		} else {
			return null;
		}
	}
	return out;
}

function parseItem(v: unknown): AuditItem | null {
	if (!isPlain(v)) return null;
	const { id, at_ms, who, route, action, outcome, reason, status } = v;
	if (!isInt(id) || id < 1) return null;
	if (!isInt(at_ms) || at_ms < 0) return null;
	if (who !== null && !isInt(who)) return null;
	if (typeof route !== "string" || typeof action !== "string") return null;
	if (typeof outcome !== "string" || !OUTCOMES.includes(outcome)) return null;
	if (reason !== null && typeof reason !== "string") return null;
	if (status !== null && (!isInt(status) || status < 100 || status > 599)) {
		return null;
	}
	const summary = parseSummary(v.summary);
	return {
		id,
		at_ms,
		who,
		route,
		action,
		outcome: outcome as Outcome,
		reason,
		status,
		summary,
	};
}

export function parseAuditPage(v: unknown): AuditPage | null {
	if (!isPlain(v) || !Array.isArray(v.items)) return null;
	const nb = v.next_before;
	if (nb !== null && (!isInt(nb) || nb < 1)) return null;
	const items: AuditItem[] = [];
	const seen = new Set<number>();
	for (const raw of v.items) {
		const item = parseItem(raw);
		if (item === null || seen.has(item.id)) return null;
		seen.add(item.id);
		items.push(item);
	}
	return { items, next_before: nb };
}

const pad = (n: number) => String(n).padStart(2, "0");

// Local time, built by hand: YYYY-MM-DD HH:MM:SS.
export function formatLocalTime(ms: number): string {
	const d = new Date(ms);
	if (Number.isNaN(d.getTime())) return String(ms);
	return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export const formatWho = (who: number | null): string =>
	who === null ? "no session" : `passkey ${who}`;

export function formatSummary(summary: SummaryPairs | null): string {
	if (summary === null) return "(unreadable)";
	const parts = summary.map(([k, v]) => `${k}: ${String(v)}`);
	return parts.length === 0 ? "—" : parts.join(", ");
}

export type AuditRow = {
	key: number;
	time: string;
	who: string;
	action: string;
	route: string;
	outcome: Outcome;
	tone: "ok" | "loss" | "warn";
	reason: string;
	status: string;
	summary: string;
};

const TONE: Record<Outcome, AuditRow["tone"]> = {
	allowed: "ok",
	refused: "loss",
	unfinished: "warn",
};

export const auditRow = (item: AuditItem): AuditRow => ({
	key: item.id,
	time: formatLocalTime(item.at_ms),
	who: formatWho(item.who),
	action: item.action,
	route: item.route,
	outcome: item.outcome,
	tone: TONE[item.outcome],
	reason: item.reason ?? "—",
	status: item.status === null ? "—" : String(item.status),
	summary: formatSummary(item.summary),
});

export type LoadResult =
	| { kind: "ok"; page: AuditPage }
	| { kind: "signed_out" }
	| { kind: "failed" };

export async function loadAuditPage(
	f: FetchLike = realFetch,
	before?: number,
): Promise<LoadResult> {
	const path =
		before === undefined ? "/api/audit" : `/api/audit?before=${before}`;
	let res: Response;
	try {
		res = await f(path, { method: "GET", credentials: "same-origin" });
	} catch {
		return { kind: "failed" };
	}
	if (res.status === 401) return { kind: "signed_out" };
	if (res.status !== 200) return { kind: "failed" };
	try {
		const page = parseAuditPage(await res.json());
		return page === null ? { kind: "failed" } : { kind: "ok", page };
	} catch {
		return { kind: "failed" };
	}
}

export function appendPage(rows: AuditItem[], page: AuditPage): AuditItem[] {
	const shown = new Set(rows.map((r) => r.id));
	return [...rows, ...page.items.filter((i) => !shown.has(i.id))];
}
