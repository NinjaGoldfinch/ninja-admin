// The Traffic screen: the stream's `traffic` item (source `cloudflare`, key
// `zones`) and the answer of GET /api/traffic/trend, turned into one row per
// zone. Pure functions: every value is plain text, and no locale or time-zone
// dependent call is made.

import type { FetchLike } from "./auth";
import { formatBytes } from "./hosts";
import { formatUtc } from "./repos";
import type { StreamItem } from "./stream";
import {
	formatCount,
	isCount,
	isPlain,
	loadTrend,
	type TrendLoad,
} from "./trend";

export const TRAFFIC_TEXT = {
	connecting: "Connecting to the hub…",
	empty: "No zones yet.",
	noTrend: "no trend yet",
	trendFailed: "Cannot read the trend.",
	zoneNote: "Zones are shown by the start of their id.",
	closed: "The stream has closed. Reload the page to try again.",
} as const;

export type Statuses = {
	"1xx": number;
	"2xx": number;
	"3xx": number;
	"4xx": number;
	"5xx": number;
	other: number;
};

const CLASSES = ["1xx", "2xx", "3xx", "4xx", "5xx"] as const;
const COUNT_KEYS = ["requests", "bytes", ...CLASSES, "other"] as const;

export type TrafficPoint = {
	start_ms: number;
	hours: number;
	requests: number;
	bytes: number;
} & Statuses;

export type ZoneTrend = {
	zone: string;
	day: TrafficPoint[];
	hour: TrafficPoint[];
};

export type TrafficTrend = { zones: ZoneTrend[] };

export type SnapshotZone = {
	zone: string;
	requests: number;
	bytes: number;
	statuses: Statuses;
};

export type Snapshot = {
	start_ms: number;
	end_ms: number;
	zones: SnapshotZone[];
};

function parsePoint(v: unknown): TrafficPoint | null {
	if (!isPlain(v) || !isCount(v.start_ms) || !isCount(v.hours)) return null;
	for (const k of COUNT_KEYS) if (!isCount(v[k])) return null;
	return v as TrafficPoint;
}

function parsePoints(v: unknown): TrafficPoint[] | null {
	if (!Array.isArray(v)) return null;
	const out: TrafficPoint[] = [];
	for (const raw of v) {
		const p = parsePoint(raw);
		if (p === null) return null;
		out.push(p);
	}
	return out;
}

/** The answer of GET /api/traffic/trend, or null if it is off-shape. */
export function parseTrafficTrend(v: unknown): TrafficTrend | null {
	if (!isPlain(v) || !Array.isArray(v.zones)) return null;
	const zones: ZoneTrend[] = [];
	for (const raw of v.zones) {
		if (!isPlain(raw) || typeof raw.zone !== "string") return null;
		const day = parsePoints(raw.day);
		const hour = parsePoints(raw.hour);
		if (day === null || hour === null) return null;
		zones.push({ zone: raw.zone, day, hour });
	}
	return { zones };
}

export const loadTrafficTrend = (
	f?: FetchLike,
): Promise<TrendLoad<TrafficTrend>> =>
	loadTrend("/api/traffic/trend", parseTrafficTrend, f);

/** The body of the `cloudflare`/`zones` item, or null if it is off-shape. */
export function parseSnapshot(body: unknown): Snapshot | null {
	if (!isPlain(body) || !Array.isArray(body.zones)) return null;
	if (!isCount(body.start_ms) || !isCount(body.end_ms)) return null;
	const zones: SnapshotZone[] = [];
	for (const raw of body.zones) {
		if (!isPlain(raw) || typeof raw.zone !== "string") return null;
		if (!isCount(raw.requests) || !isCount(raw.bytes)) return null;
		const s = raw.statuses;
		if (!isPlain(s)) return null;
		for (const k of [...CLASSES, "other"] as const) {
			if (!isCount(s[k])) return null;
		}
		zones.push({
			zone: raw.zone,
			requests: raw.requests,
			bytes: raw.bytes,
			statuses: {
				"1xx": s["1xx"] as number,
				"2xx": s["2xx"] as number,
				"3xx": s["3xx"] as number,
				"4xx": s["4xx"] as number,
				"5xx": s["5xx"] as number,
				other: s.other as number,
			},
		});
	}
	return { start_ms: body.start_ms, end_ms: body.end_ms, zones };
}

/** The `cloudflare`/`zones` item of the stream, if there is one. */
export function trafficItem(
	items: ReadonlyMap<string, StreamItem>,
): StreamItem | undefined {
	for (const it of items.values()) {
		if (
			it.topic === "traffic" &&
			it.source === "cloudflare" &&
			it.key === "zones"
		) {
			return it;
		}
	}
	return undefined;
}

/** The hub has only the id of a zone: its first 8 characters and an ellipsis. */
export const shortZone = (id: string): string => `${id.slice(0, 8)}…`;

const p2 = (n: number) => String(n).padStart(2, "0");

/** "Hour 08:00–09:00 UTC, 2026-12-16", built by hand. */
export function captionOf(s: Snapshot): string {
	const a = new Date(s.start_ms);
	const b = new Date(s.end_ms);
	if (Number.isNaN(a.getTime()) || Number.isNaN(b.getTime())) {
		return `Hour ${s.start_ms}`;
	}
	return `Hour ${p2(a.getUTCHours())}:00–${p2(b.getUTCHours())}:00 UTC, ${formatUtc(a).slice(0, 10)}`;
}

export type TrafficRow = {
	/** The full id, for the `title` attribute. */
	zone: string;
	name: string;
	requests: string;
	bytes: string;
	statuses: string;
	/** Requests for each of the last 48 hours. */
	hourLine: number[];
	/** Requests for each of the last 30 days, a partial newest day left out. */
	dayLine: number[];
};

export type TrafficView = {
	rows: TrafficRow[];
	caption: string | null;
	stale: boolean;
	unreadable: boolean;
};

/**
 * A flow over days: the newest day point is left out when it covers fewer
 * than 24 hours, because a part of a day would draw as a fall.
 */
export function completeDays(day: readonly TrafficPoint[]): TrafficPoint[] {
	const last = day[day.length - 1];
	return last !== undefined && last.hours < 24 ? day.slice(0, -1) : [...day];
}

function statusText(s: Statuses): string {
	const parts = CLASSES.map((k) => `${k} ${formatCount(s[k])}`);
	if (s.other > 0) parts.push(`other ${formatCount(s.other)}`);
	return parts.join(", ");
}

/** One row for each zone in the snapshot, sorted by id. */
export function trafficView(
	item: StreamItem | undefined,
	trend: TrafficTrend | null,
): TrafficView {
	const snap = item ? parseSnapshot(item.body) : null;
	const byZone = new Map<string, ZoneTrend>();
	for (const z of trend?.zones ?? []) byZone.set(z.zone, z);
	const rows = [...(snap?.zones ?? [])]
		.sort((a, b) => (a.zone < b.zone ? -1 : a.zone > b.zone ? 1 : 0))
		.map((z): TrafficRow => {
			const t = byZone.get(z.zone);
			return {
				zone: z.zone,
				name: shortZone(z.zone),
				requests: formatCount(z.requests),
				bytes: formatBytes(z.bytes),
				statuses: statusText(z.statuses),
				hourLine: (t?.hour ?? []).map((p) => p.requests),
				dayLine: completeDays(t?.day ?? []).map((p) => p.requests),
			};
		});
	return {
		rows,
		caption: snap ? captionOf(snap) : null,
		stale: item?.stale === true,
		unreadable: item !== undefined && snap === null,
	};
}
