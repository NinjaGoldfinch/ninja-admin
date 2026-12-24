// The Storage screen: the stream's `storage` item (source `cloudflare`, key
// `r2`) and the answer of GET /api/storage/trend, turned into one row per
// bucket. Pure functions: every value is plain text, and no locale or
// time-zone dependent call is made.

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
	type TrendPoint,
} from "./trend";

export const STORAGE_TEXT = {
	connecting: "Connecting to the hub…",
	empty: "No buckets yet.",
	noSize: "no size yet",
	trendFailed: "Cannot read the trend.",
	truncated: "Showing the first 64 buckets.",
	closed: "The stream has closed. Reload the page to try again.",
} as const;

const NONE = "—";
const TOP_ACTIONS = 3;

export type StoragePoint = {
	start_ms: number;
	hours: number;
	bytes: number | null;
	objects: number | null;
	operations_total: number;
	download_bytes: number;
	upload_bytes: number;
};

export type BucketTrend = {
	bucket: string;
	day: StoragePoint[];
	hour: StoragePoint[];
};

export type StorageTrend = { truncated: boolean; buckets: BucketTrend[] };

export type SnapshotBucket = {
	bucket: string;
	bytes: number | null;
	objects: number | null;
	operations: [string, number][];
	operations_total: number;
	download_bytes: number;
	upload_bytes: number;
};

export type Snapshot = {
	start_ms: number;
	end_ms: number;
	buckets: SnapshotBucket[];
};

const nullableCount = (v: unknown): v is number | null =>
	v === null || isCount(v);

function parsePoint(v: unknown): StoragePoint | null {
	if (!isPlain(v)) return null;
	const {
		start_ms,
		hours,
		bytes,
		objects,
		operations_total,
		download_bytes,
		upload_bytes,
	} = v;
	if (
		!isCount(start_ms) ||
		!isCount(hours) ||
		!nullableCount(bytes) ||
		!nullableCount(objects) ||
		!isCount(operations_total) ||
		!isCount(download_bytes) ||
		!isCount(upload_bytes)
	) {
		return null;
	}
	return {
		start_ms,
		hours,
		bytes,
		objects,
		operations_total,
		download_bytes,
		upload_bytes,
	};
}

function parsePoints(v: unknown): StoragePoint[] | null {
	if (!Array.isArray(v)) return null;
	const out: StoragePoint[] = [];
	for (const raw of v) {
		const p = parsePoint(raw);
		if (p === null) return null;
		out.push(p);
	}
	return out;
}

/** The answer of GET /api/storage/trend, or null if it is off-shape. */
export function parseStorageTrend(v: unknown): StorageTrend | null {
	if (!isPlain(v) || typeof v.truncated !== "boolean") return null;
	if (!Array.isArray(v.buckets)) return null;
	const buckets: BucketTrend[] = [];
	for (const raw of v.buckets) {
		if (!isPlain(raw) || typeof raw.bucket !== "string") return null;
		const day = parsePoints(raw.day);
		const hour = parsePoints(raw.hour);
		if (day === null || hour === null) return null;
		buckets.push({ bucket: raw.bucket, day, hour });
	}
	return { truncated: v.truncated, buckets };
}

export const loadStorageTrend = (
	f?: FetchLike,
): Promise<TrendLoad<StorageTrend>> =>
	loadTrend("/api/storage/trend", parseStorageTrend, f);

/** The body of the `cloudflare`/`r2` item, or null if it is off-shape. */
export function parseSnapshot(body: unknown): Snapshot | null {
	if (!isPlain(body) || !Array.isArray(body.buckets)) return null;
	if (!isCount(body.start_ms) || !isCount(body.end_ms)) return null;
	const buckets: SnapshotBucket[] = [];
	for (const raw of body.buckets) {
		if (!isPlain(raw) || typeof raw.bucket !== "string") return null;
		if (!nullableCount(raw.bytes) || !nullableCount(raw.objects)) return null;
		if (
			!isCount(raw.operations_total) ||
			!isCount(raw.download_bytes) ||
			!isCount(raw.upload_bytes) ||
			!isPlain(raw.operations)
		) {
			return null;
		}
		const operations: [string, number][] = [];
		for (const [k, n] of Object.entries(raw.operations)) {
			if (!isCount(n)) return null;
			operations.push([k, n]);
		}
		buckets.push({
			bucket: raw.bucket,
			bytes: raw.bytes,
			objects: raw.objects,
			operations,
			operations_total: raw.operations_total,
			download_bytes: raw.download_bytes,
			upload_bytes: raw.upload_bytes,
		});
	}
	return { start_ms: body.start_ms, end_ms: body.end_ms, buckets };
}

/** The `cloudflare`/`r2` item of the stream, if there is one. */
export function storageItem(
	items: ReadonlyMap<string, StreamItem>,
): StreamItem | undefined {
	for (const it of items.values()) {
		if (
			it.topic === "storage" &&
			it.source === "cloudflare" &&
			it.key === "r2"
		) {
			return it;
		}
	}
	return undefined;
}

const p2 = (n: number) => String(n).padStart(2, "0");
const hourText = (d: Date) => `${p2(d.getUTCHours())}:00`;
const dateText = (d: Date) => formatUtc(d).slice(0, 10);

/** "Hour 08:00–09:00 UTC, 2026-12-16", built by hand. */
export function captionOf(s: Snapshot): string {
	const a = new Date(s.start_ms);
	const b = new Date(s.end_ms);
	if (Number.isNaN(a.getTime()) || Number.isNaN(b.getTime())) {
		return `Hour ${s.start_ms}`;
	}
	return `Hour ${hourText(a)}–${hourText(b)} UTC, ${dateText(a)}`;
}

/** A value and, on a second line, when it was last known. */
export type Level = { text: string; note: string };

export type StorageRow = {
	bucket: string;
	size: Level;
	objects: Level;
	/** The total for the newest hour. */
	operations: string;
	/** The top action types; empty when there is none. */
	actions: string;
	downloaded: string;
	uploaded: string;
	/** Day sizes for the line (30 days); a level, so the partial day stays. */
	sizeLine: TrendPoint[];
	/** Hour operation totals for the line (48 hours). */
	operationsLine: TrendPoint[];
};

export type StorageView = {
	rows: StorageRow[];
	caption: string | null;
	stale: boolean;
	truncated: boolean;
	/** The item is there but its body is not readable. */
	unreadable: boolean;
};

type Last = { value: number; at: string };

// The newest known value: the hour points first, then the day points.
function lastKnown(
	trend: BucketTrend | undefined,
	pick: (p: StoragePoint) => number | null,
): Last | null {
	if (!trend) return null;
	for (let i = trend.hour.length - 1; i >= 0; i--) {
		const v = pick(trend.hour[i]);
		if (v !== null) {
			const d = new Date(trend.hour[i].start_ms);
			return { value: v, at: `${dateText(d)} ${hourText(d)} UTC` };
		}
	}
	for (let i = trend.day.length - 1; i >= 0; i--) {
		const v = pick(trend.day[i]);
		if (v !== null) {
			return {
				value: v,
				at: `${dateText(new Date(trend.day[i].start_ms))} UTC`,
			};
		}
	}
	return null;
}

function level(
	now: number | null,
	trend: BucketTrend | undefined,
	pick: (p: StoragePoint) => number | null,
	show: (n: number) => string,
	none: string,
): Level {
	if (now !== null) return { text: show(now), note: "" };
	const last = lastKnown(trend, pick);
	return last === null
		? { text: none, note: "" }
		: { text: show(last.value), note: `(last known ${last.at})` };
}

function topActions(ops: [string, number][]): string {
	const top = [...ops]
		.sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))
		.slice(0, TOP_ACTIONS);
	return top.map(([k, n]) => `${k} ${formatCount(n)}`).join(", ");
}

/**
 * One row for each bucket in the snapshot or the trend, sorted by name. A
 * bucket only in the trend is quiet this hour: its operations, downloaded and
 * uploaded show a dash.
 */
export function storageView(
	item: StreamItem | undefined,
	trend: StorageTrend | null,
): StorageView {
	const snap = item ? parseSnapshot(item.body) : null;
	const byTrend = new Map<string, BucketTrend>();
	for (const b of trend?.buckets ?? []) byTrend.set(b.bucket, b);
	const bySnap = new Map<string, SnapshotBucket>();
	for (const b of snap?.buckets ?? []) bySnap.set(b.bucket, b);
	const names = [...new Set([...bySnap.keys(), ...byTrend.keys()])].sort(
		(a, b) => (a < b ? -1 : a > b ? 1 : 0),
	);
	const rows = names.map((name): StorageRow => {
		const s = bySnap.get(name);
		const t = byTrend.get(name);
		return {
			bucket: name,
			size: level(
				s?.bytes ?? null,
				t,
				(p) => p.bytes,
				formatBytes,
				STORAGE_TEXT.noSize,
			),
			objects: level(
				s?.objects ?? null,
				t,
				(p) => p.objects,
				formatCount,
				NONE,
			),
			operations: s ? formatCount(s.operations_total) : NONE,
			actions: s && s.operations_total > 0 ? topActions(s.operations) : "",
			downloaded: s ? formatBytes(s.download_bytes) : NONE,
			uploaded: s ? formatBytes(s.upload_bytes) : NONE,
			sizeLine: (t?.day ?? []).map((p) => ({
				start_ms: p.start_ms,
				value: p.bytes,
			})),
			operationsLine: (t?.hour ?? []).map((p) => ({
				start_ms: p.start_ms,
				value: p.operations_total,
			})),
		};
	});
	return {
		rows,
		caption: snap ? captionOf(snap) : null,
		stale: item?.stale === true,
		truncated: trend?.truncated === true,
		unreadable: item !== undefined && snap === null,
	};
}
