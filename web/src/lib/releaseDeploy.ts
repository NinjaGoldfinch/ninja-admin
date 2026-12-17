// The list of the Release and deploy page, with no DOM so node tests can run
// it. Every text is fixed and keyed by name. Proposed in docs/ARCHITECTURE.md.
// The list is the board's services in the board's order: the hub has no list
// of services that have release rules, so one with rules but no board row
// cannot be shown.

import {
	type DeployAttempt,
	type DeployRow,
	LIVE_RUN_STATES,
	type Offer,
	type RollbackVersion,
	type Run,
	type Tone,
} from "./deploys";
import {
	type AlphaAttempt,
	BUMP_LIVE,
	type Bump,
	type BumpAttempt,
	type Kind,
	kindsOf,
	type Prerelease,
	type Preview,
	type ReleaseAttempt,
	type ReleaseCard,
} from "./releases";

export const NOT_RELEASED_TEXT = "Not released from the panel.";
export const NO_SERVICE_TEXT = "No service with this name.";
export const NO_ENVIRONMENTS_TEXT =
	"No environments: this service is released only.";
export const LOADING_TEXT = "Loading…";
export const NO_RELEASE_READY_TEXT = "No release ready.";
export const DEPLOYING_TEXT = "deploying";

export type StatusLine = { text: string; tone: Tone };

export type ShipEntry = {
	service: string;
	stale: boolean;
	repo: string | null;
	staging: string;
	production: string;
	marks: string;
	marksTone: DeployRow["marksTone"];
	deploying: boolean;
	status: StatusLine;
};

// The one line a list entry shows, from the first rule that applies.
export function statusLine(card: ReleaseCard | undefined): StatusLine {
	if (card === undefined || (card.status === "loading" && !card.preview)) {
		return { text: LOADING_TEXT, tone: "muted" };
	}
	if (card.status === "hidden") {
		return { text: NOT_RELEASED_TEXT, tone: "muted" };
	}
	if (card.text) return { text: card.text, tone: "warn" };
	const p = card.preview;
	if (p === null) return { text: LOADING_TEXT, tone: "muted" };
	if (p.signingSet) {
		for (const k of kindsOf(p)) {
			const version = k === "file" ? p.proposals.file : p.proposals[k];
			if (
				version !== undefined &&
				p.results.find((x) => x.version === version)?.outcome === "allowed"
			) {
				return { text: `${version} can be released`, tone: "ok" };
			}
		}
	}
	const latest = p.bump?.latest;
	if (latest !== null && latest !== undefined && BUMP_LIVE.has(latest.state)) {
		return {
			text: `Bump pull request open: ${latest.version}`,
			tone: "plain",
		};
	}
	const newest = p.prerelease?.newest;
	if (newest !== null && newest !== undefined) {
		return { text: `Newest alpha: ${newest.tag}`, tone: "plain" };
	}
	return { text: NO_RELEASE_READY_TEXT, tone: "muted" };
}

export function shipEntries(
	rows: DeployRow[],
	cards: Record<string, ReleaseCard | undefined>,
	runs: ReadonlyMap<string, Run>,
): ShipEntry[] {
	const seen = new Set<string>();
	const out: ShipEntry[] = [];
	for (const r of rows) {
		if (seen.has(r.service)) continue;
		seen.add(r.service);
		out.push({
			service: r.service,
			stale: r.stale,
			repo: r.repo,
			staging: r.staging,
			production: r.production,
			marks: r.marks,
			marksTone: r.marksTone,
			deploying: [...runs.values()].some(
				(x) => x.service === r.service && LIVE_RUN_STATES.includes(x.state),
			),
			status: statusLine(cards[r.service]),
		});
	}
	return out;
}

// The entry the detail shows: the first when the route names none, the named
// one when it exists, else "unknown".
export function chosen(
	entries: ShipEntry[],
	routeService: string | null,
): ShipEntry | "unknown" | null {
	if (entries.length === 0) return null;
	if (routeService === null) return entries[0];
	return entries.find((e) => e.service === routeService) ?? "unknown";
}

// What the page gives the release panel. The panel keeps no state: it reads
// through these and every change goes through a handler that writes the page's
// state.
export type ReleaseCtl = {
	card(s: string): ReleaseCard | undefined;
	attempt(s: string): ReleaseAttempt | undefined;
	alphaAttempt(s: string): AlphaAttempt | undefined;
	bumpAttempt(s: string): BumpAttempt | undefined;
	checking(s: string): boolean;
	gaveUp(s: string): boolean;
	alphaGaveUp(s: string): boolean;
	bumpGaveUp(s: string): boolean;
	followGaveUp(s: string): boolean;
	notes(s: string): string;
	setNotes(s: string, v: string): void;
	choiceOf(s: string): Kind;
	choose(s: string, k: Kind): void;
	outcomeOf(p: Preview, version: string): string | null;
	blocked(p: Preview): string | null;
	alphaBlocked(p: Preview, pr: Prerelease): string | null;
	bumpBlocked(p: Preview, b: Bump): string | null;
	bumpPending(s: string): boolean;
	refresh(s: string): void;
	openConfirm(p: Preview): void;
	cancel(s: string): void;
	confirm(s: string): void;
	tryAgain(s: string): void;
	dismiss(s: string): void;
	openAlpha(p: Preview): void;
	cancelAlpha(s: string): void;
	confirmAlpha(s: string): void;
	tryAgainAlpha(s: string): void;
	dismissAlpha(s: string): void;
	openBump(p: Preview): void;
	chooseBump(s: string, version: string): void;
	cancelBump(s: string): void;
	confirmBump(s: string): void;
	tryAgainBump(s: string): void;
	dismissBump(s: string): void;
};

// What the page gives the environments panel, with the same rule.
export type EnvCtl = {
	attempt(key: string): DeployAttempt | undefined;
	run(key: string): Run | undefined;
	blocked(r: DeployRow, o: Offer, ignoreRefusal?: boolean): string | null;
	listed(r: DeployRow, env: Offer["environment"]): RollbackVersion[];
	chosenVersion(
		r: DeployRow,
		env: Offer["environment"],
	): RollbackVersion | null;
	rollbackBlocked(
		r: DeployRow,
		env: Offer["environment"],
		v: RollbackVersion | null,
	): string | null;
	pick(key: string, version: string): void;
	deployStaging(r: DeployRow, o: Offer): void;
	openPanel(r: DeployRow, o: Offer, breakGlass: boolean): void;
	openRollback(r: DeployRow, env: Offer["environment"]): void;
	setReason(key: string, v: string): void;
	cancel(key: string): void;
	confirm(key: string): void;
	tryAgain(key: string): void;
	dismiss(key: string): void;
};
