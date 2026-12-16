// Helpers for the trend lines of the Storage and Traffic screens: a pure
// sparkline, a count formatter and one fetch of a trend route. No locale call
// and no clock is used, so a picture of it is the same on every machine.

import { type FetchLike, realFetch } from "./auth";

export type Spark = { segments: string[] };

const PAD = 2;

const round = (v: number): string => String(Math.round(v * 10) / 10);

/**
 * Turns a series into polyline `points` strings. A null breaks the line, so
 * each run of numbers is one segment. One value, or a flat series, is drawn at
 * mid-height. An empty series, or one of nulls, gives no segment.
 */
export function sparkline(
	values: readonly (number | null)[],
	width: number,
	height: number,
): Spark {
	const known = values.filter((v): v is number => v !== null);
	if (known.length === 0) return { segments: [] };
	const lo = Math.min(...known);
	const hi = Math.max(...known);
	const flat = lo === hi;
	const last = values.length - 1;
	const x = (i: number) =>
		last === 0 ? width / 2 : PAD + (i * (width - 2 * PAD)) / last;
	const y = (v: number) =>
		flat
			? height / 2
			: height - PAD - ((v - lo) * (height - 2 * PAD)) / (hi - lo);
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
	if (values.length === 1) {
		// One point: a short mid-height line, not a dot.
		return {
			segments: [
				`${round(PAD)},${round(height / 2)} ${round(width - PAD)},${round(height / 2)}`,
			],
		};
	}
	values.forEach((v, i) => {
		if (v === null) {
			flush();
			return;
		}
		run.push(`${round(x(i))},${round(y(v))}`);
	});
	flush();
	return { segments };
}

/** Whether a series has at least one number to draw. */
export const hasPoints = (values: readonly (number | null)[]): boolean =>
	values.some((v) => v !== null);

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
