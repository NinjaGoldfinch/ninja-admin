// The host view: turns the stream's `hosts` items (source `ingest`, key
// `host/<name>`) into one row per host, with a sub-row for each of its
// services. Pure functions: every value is plain text, and no locale or
// time-zone dependent call is made.
import { formatUtc } from "./repos";
import type { StreamItem } from "./stream";

export type Tone = "ok" | "warn" | "loss" | "muted" | "plain";

export type ServiceSubRow = {
	name: string;
	stateText: string;
	tone: Tone;
	cpu: string;
	ram: string;
	disk: string;
};

export type HostRow = {
	key: string;
	name: string;
	stateText: string;
	tone: Tone;
	lastHeard: string;
	cpu: string;
	ram: string;
	disks: string[];
	alerts: string;
	services: ServiceSubRow[];
};

const NONE = "—";

const UNITS = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];

// Binary units, built by hand: no toLocaleString and no Intl.
export function formatBytes(n: number): string {
	let v = n;
	let i = 0;
	while (v >= 1024 && i < UNITS.length - 1) {
		v /= 1024;
		i++;
	}
	return i === 0 ? `${Math.round(v)} B` : `${v.toFixed(1)} ${UNITS[i]}`;
}

export function formatPercent(n: number | null, digits = 1): string {
	return n === null ? NONE : `${n.toFixed(digits)}%`;
}

const num = (v: unknown): number | null =>
	typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null;

const isObject = (v: unknown): v is Record<string, unknown> =>
	typeof v === "object" && v !== null && !Array.isArray(v);

function when(ms: number | null): string {
	if (ms === null) return "never";
	const t = new Date(ms);
	return Number.isNaN(t.getTime()) ? String(ms) : formatUtc(t);
}

function describe(status: string, stats: string): { text: string; tone: Tone } {
	if (status === "silent") return { text: "silent", tone: "loss" };
	if (stats === "failed") return { text: "fetch failed", tone: "warn" };
	if (stats === "no_samples") return { text: "no samples yet", tone: "muted" };
	if (stats === "unknown_host") {
		return { text: "unknown to ingest", tone: "muted" };
	}
	if (status === "unknown") return { text: "not seen yet", tone: "muted" };
	if (status === "reporting") return { text: "reporting", tone: "ok" };
	return { text: "not listed", tone: "muted" };
}

function serviceRows(list: unknown): ServiceSubRow[] {
	if (!Array.isArray(list)) return [];
	const out: ServiceSubRow[] = [];
	for (const s of list) {
		if (!isObject(s) || typeof s.name !== "string") continue;
		const mem = num(s.mem_current_bytes);
		const disk = num(s.disk_bytes);
		out.push({
			name: s.name,
			stateText: s.running === true ? "running" : "down",
			tone: s.running === true ? "ok" : "loss",
			cpu: formatPercent(num(s.cpu_percent)),
			ram: mem === null ? NONE : formatBytes(mem),
			disk: disk === null ? NONE : formatBytes(disk),
		});
	}
	return out;
}

function diskText(d: unknown): string | null {
	if (!isObject(d) || typeof d.mount !== "string") return null;
	const pct = num(d.used_percent);
	const total = num(d.total_bytes);
	let text = d.mount;
	if (pct !== null) text += ` ${Math.round(pct)}%`;
	if (total !== null) text += ` of ${formatBytes(total)}`;
	return text;
}

export function hostRows(items: ReadonlyMap<string, StreamItem>): HostRow[] {
	const rows: HostRow[] = [];
	for (const it of items.values()) {
		if (
			it.topic !== "hosts" ||
			it.source !== "ingest" ||
			!it.key.startsWith("host/")
		) {
			continue;
		}
		const o = it.body;
		if (
			!isObject(o) ||
			typeof o.name !== "string" ||
			typeof o.status !== "string" ||
			typeof o.stats_state !== "string"
		) {
			continue;
		}
		const d = describe(o.status, o.stats_state);
		const stale = it.stale || o.fresh === false;
		const sample = isObject(o.sample) ? o.sample : null;
		const lastSeen = num(o.last_seen_ms) ?? num(sample?.timestamp_ms);
		let lastHeard = when(lastSeen);
		if (o.status === "reporting" && o.stats_state === "ok" && !stale) {
			lastHeard = "now";
		}
		let ram = NONE;
		if (sample) {
			const total = num(sample.mem_total);
			const avail = num(sample.mem_available);
			let used = num(sample.mem_used);
			if (used === null && total !== null && avail !== null) {
				used = Math.max(0, total - avail);
			}
			if (used !== null && total !== null) {
				ram = `${formatBytes(used)} / ${formatBytes(total)}`;
			}
		}
		const disks: string[] = [];
		if (sample && Array.isArray(sample.disks)) {
			for (const x of sample.disks) {
				const t = diskText(x);
				if (t !== null) disks.push(t);
			}
		}
		const firing = Array.isArray(o.firing)
			? o.firing.filter((f) => isObject(f)).length
			: 0;
		rows.push({
			key: it.key,
			name: o.name,
			stateText: stale ? `${d.text} (stale)` : d.text,
			tone: stale && d.tone === "ok" ? "warn" : d.tone,
			lastHeard,
			cpu: sample ? formatPercent(num(sample.cpu_percent)) : NONE,
			ram,
			disks,
			alerts: firing === 0 ? "none" : `${firing} firing`,
			services: sample ? serviceRows(sample.services) : [],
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
