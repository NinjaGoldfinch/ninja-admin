// Helpers for the trend lines of the Storage and Traffic screens: a pure
// sparkline and its range text, a count formatter and one fetch of a trend route. No locale call
// and no clock is used, so a picture of it is the same on every machine.

import { type FetchLike, realFetch } from "./auth";

export type Spark = { segments: string[] };

/** One hour or day of a series; `value` is null where nothing is known. */
export type TrendPoint = { start_ms: number; value: number | null };

/** "zero" for a flow, whose scale starts at 0; "own" for a level. */
export type Base = "zero" | "own";

export const NO_TREND = "no trend yet";

const PAD = 2;

const round = (v: number): string => String(Math.round(v * 10) / 10);

const knownValues = (points: readonly TrendPoint[]): number[] =>
	points
		.map((p) => p.value)
		.filter((v): v is number => v !== null && Number.isFinite(v));

/**
 * Turns a series into polyline `points` strings, placing each point by its
 * time between the first and the last. A null, or two neighbours more than
 * `stepMs` apart, breaks the line. Fewer than two known values is no trend,
 * and so are times that do not ascend: both give no segment.
 *
 * With base "zero" the scale runs from 0, so an all-zero series sits at the
 * bottom. With base "own" it runs from the lowest to the highest value, and a
 * series whose two ends read the same in `format` is drawn at mid-height.
 */
export function sparkline(
	points: readonly TrendPoint[],
	stepMs: number,
	width: number,
	height: number,
	base: Base,
	format: (n: number) => string = String,
): Spark {
	const known = knownValues(points);
	if (known.length < 2) return { segments: [] };
	const first = points[0].start_ms;
	const span = points[points.length - 1].start_ms - first;
	const ascending = points.every(
		(p, i) => i === 0 || p.start_ms > points[i - 1].start_ms,
	);
	if (!ascending || !Number.isFinite(span) || span <= 0) {
		return { segments: [] };
	}
	const lowest = known.reduce((a, b) => Math.min(a, b));
	const hi = known.reduce((a, b) => Math.max(a, b));
	const lo = base === "zero" ? 0 : lowest;
	const flat = base === "own" && format(lowest) === format(hi);
	const x = (t: number) => PAD + ((t - first) / span) * (width - 2 * PAD);
	const y = (v: number) => {
		if (flat) return height / 2;
		const part = hi === lo ? 0 : (v - lo) / (hi - lo);
		return height - PAD - part * (height - 2 * PAD);
	};
	const segments: string[] = [];
	let run: string[] = [];
	const flush = () => {
		if (run.length === 1) {
			// A lone point: a dot, drawn as a zero-length line with round caps.
			run.push(run[0]);
		}
		if (run.length > 0) segments.push(run.join(" "));
		run = [];
	};
	points.forEach((p, i) => {
		if (i > 0 && p.start_ms - points[i - 1].start_ms > stepMs) flush();
		if (p.value === null || !Number.isFinite(p.value)) {
			flush();
			return;
		}
		run.push(`${round(x(p.start_ms))},${round(y(p.value))}`);
	});
	flush();
	return { segments };
}

/**
 * The lowest and highest known value as "5 to 8,779", or the one value when
 * both read the same; empty when nothing is known.
 */
export function rangeText(
	points: readonly TrendPoint[],
	format: (n: number) => string,
): string {
	const known = knownValues(points);
	if (known.length === 0) return "";
	const lo = format(known.reduce((a, b) => Math.min(a, b)));
	const hi = format(known.reduce((a, b) => Math.max(a, b)));
	return lo === hi ? lo : `${lo} to ${hi}`;
}

/** A whole number with a comma between each three digits, by hand. */
export function formatCount(n: number): string {
	const digits = String(Math.round(n));
	let out = "";
	for (let i = 0; i < digits.length; i++) {
		if (i > 0 && (digits.length - i) % 3 === 0) out += ",";
		out += digits[i];
	}
	return out;
}

export const isPlain = (v: unknown): v is Record<string, unknown> =>
	typeof v === "object" && v !== null && !Array.isArray(v);

/** A whole number from 0 up to 2^53 - 1. */
export const isCount = (v: unknown): v is number =>
	typeof v === "number" && Number.isSafeInteger(v) && v >= 0;

export type TrendLoad<T> =
	| { kind: "ok"; trend: T }
	| { kind: "signed_out" }
	| { kind: "failed" };

/** GETs `path` and parses the answer; anything off-shape is "failed". */
export async function loadTrend<T>(
	path: string,
	parse: (v: unknown) => T | null,
	f: FetchLike = realFetch,
): Promise<TrendLoad<T>> {
	let res: Response;
	try {
		res = await f(path, { method: "GET", credentials: "same-origin" });
	} catch {
		return { kind: "failed" };
	}
	if (res.status === 401) return { kind: "signed_out" };
	if (res.status !== 200) return { kind: "failed" };
	try {
		const trend = parse(await res.json());
		return trend === null ? { kind: "failed" } : { kind: "ok", trend };
	} catch {
		return { kind: "failed" };
	}
}
