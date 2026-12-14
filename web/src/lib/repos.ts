// The repository view: joins the stream's `repos`, `ci/<repo>`, `pulls/<repo>`
// and `release/<repo>` items into one row per repository. Pure functions.
import { itemId, type StreamItem } from "./stream";

export type CiState = "passing" | "failing" | "pending" | "none" | "unknown";

export type RepoRow = {
	fullName: string;
	name: string;
	visibility: string;
	archived: boolean;
	ci: CiState;
	openPulls: number | null;
	release: string | null;
	lastPush: string;
	stale: boolean;
};

export type RepoView = {
	rows: RepoRow[];
	hiddenArchived: number;
	listed: boolean;
};

type Items = ReadonlyMap<string, StreamItem>;

const CI_STATES = ["passing", "failing", "pending", "none"];

function get(items: Items, key: string): StreamItem | undefined {
	return items.get(itemId("github", key));
}

export function formatPush(iso: string | null): string {
	if (iso === null) return "never";
	const d = new Date(iso);
	if (Number.isNaN(d.getTime())) return iso;
	return formatUtc(d);
}

// An absolute UTC time, built by hand so it never depends on a locale or a
// time zone.
export function formatUtc(d: Date): string {
	const p = (n: number, w = 2) => String(n).padStart(w, "0");
	return `${p(d.getUTCFullYear(), 4)}-${p(d.getUTCMonth() + 1)}-${p(d.getUTCDate())} ${p(d.getUTCHours())}:${p(d.getUTCMinutes())} UTC`;
}

export function repoRows(
	items: Items,
	opts: { showArchived: boolean },
): RepoView {
	const list = get(items, "repos");
	if (!list || !Array.isArray(list.body)) {
		return { rows: [], hiddenArchived: 0, listed: false };
	}
	const rows: RepoRow[] = [];
	let hiddenArchived = 0;
	for (const raw of list.body as unknown[]) {
		if (typeof raw !== "object" || raw === null) continue;
		const r = raw as Record<string, unknown>;
		if (
			typeof r.full_name !== "string" ||
			typeof r.name !== "string" ||
			typeof r.archived !== "boolean"
		) {
			continue;
		}
		if (r.archived && !opts.showArchived) {
			hiddenArchived += 1;
			continue;
		}
		const ci = get(items, `ci/${r.full_name}`);
		const pulls = get(items, `pulls/${r.full_name}`);
		const rel = get(items, `release/${r.full_name}`);
		let release: string | null = null;
		if (rel) {
			const b = rel.body as { tag?: unknown } | null;
			release = b && typeof b.tag === "string" ? b.tag : "none";
		}
		rows.push({
			fullName: r.full_name,
			name: r.name,
			visibility: typeof r.visibility === "string" ? r.visibility : "other",
			archived: r.archived,
			ci:
				ci && typeof ci.body === "string" && CI_STATES.includes(ci.body)
					? (ci.body as CiState)
					: "unknown",
			openPulls: pulls && Array.isArray(pulls.body) ? pulls.body.length : null,
			release,
			lastPush: formatPush(
				typeof r.pushed_at === "string" ? r.pushed_at : null,
			),
			stale: [list, ci, pulls, rel].some((i) => i?.stale === true),
		});
	}
	rows.sort((a, b) =>
		a.fullName < b.fullName ? -1 : a.fullName > b.fullName ? 1 : 0,
	);
	return { rows, hiddenArchived, listed: true };
}
