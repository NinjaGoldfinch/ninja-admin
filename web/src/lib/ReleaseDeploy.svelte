<script lang="ts">
import { type FetchLike, realFetch } from "./auth";
import { deployBody, postDeploy } from "./deployRequest";
import {
	checkReason,
	type DeployAttempt,
	type DeployRow,
	deployRows,
	LIVE_RUN_STATES,
	NONE,
	type Offer,
	REFUSAL_TEXT,
	type RollbackVersion,
	type Run,
	reasonText,
	runKey,
	runsFor,
} from "./deploys";
import EnvironmentsPanel from "./EnvironmentsPanel.svelte";
import { routeFromHash } from "./nav";
import ReleasePanel from "./ReleasePanel.svelte";
import {
	chosen as chosenEntry,
	type EnvCtl,
	NO_SERVICE_TEXT,
	type ReleaseCtl,
	shipEntries,
} from "./releaseDeploy";
import {
	bumpBody,
	getPreview,
	postBump,
	postPrerelease,
	postRelease,
	prereleaseBody,
	releaseBody,
} from "./releaseRequest";
import {
	ALPHA_LIVE,
	ALPHA_STEP_UP_TEXT,
	type AlphaAttempt,
	alphaReasonText,
	BUMP_FOLLOWING_TEXT,
	BUMP_LIVE,
	BUMP_NO_ANSWER_TEXT,
	BUMP_REFUSAL_TEXT,
	BUMP_STEP_UP_TEXT,
	type Bump,
	type BumpAttempt,
	branchRefusedText,
	bumpBranchLeftText,
	bumpBranchName,
	bumpReasonText,
	cleanNotes,
	FOLLOWING,
	followLive,
	type Kind,
	lastReadText,
	NOTES_REFUSED_TEXT,
	notVerifiedText,
	type Prerelease,
	type Preview,
	previewReasonText,
	RELEASE_STEP_UP_TEXT,
	type ReleaseAttempt,
	type ReleaseCard,
	refRefusedText,
	releaseReasonText,
	TOO_MANY_TEXT,
	versionFor,
} from "./releases";
import type { CredentialsLike } from "./signin";
import { STEP_UP_TEXT, withStepUp } from "./stepup";
import type { Stream, StreamState } from "./stream";

// The page for every service: the list, and for the chosen service its release
// panel and its environments. All the state of every service lives here, keyed
// by service as it always did, so a switch of service never drops an attempt,
// a follow, a typed value or a step-up. The panels only read it, through the
// controllers below. App keeps this page mounted while the stream is open.
let {
	stream,
	fetcher = realFetch,
	credentials = navigator.credentials,
	onsignedout = () => {},
	newId = () => crypto.randomUUID(),
	followMs = 30000,
	alphaFollowMs = 60000,
	bumpFollowMs = 60000,
	now = () => new Date(),
	active = true,
}: {
	stream: Stream;
	fetcher?: FetchLike;
	credentials?: CredentialsLike;
	onsignedout?: () => void;
	newId?: () => string;
	followMs?: number;
	// The hub's follower passes once a minute: no faster.
	alphaFollowMs?: number;
	// The bump follow keeps the alpha pace: no faster than once a minute.
	bumpFollowMs?: number;
	now?: () => Date;
	// True while the section is shown. No preview is read before it is first true.
	active?: boolean;
} = $props();

// How many services are read at once.
const LOADS_AT_ONCE = 4;

// How many re-reads the follow makes before it asks for a Refresh.
const FOLLOW_MAX = 20;
// The alpha follow: 45 re-reads a minute apart is at least 45 minutes (the
// publish runs took 9 to 24).
const ALPHA_FOLLOW_MAX = 45;
// The bump follow: the same, 45 re-reads a minute apart. Proposed.
const BUMP_FOLLOW_MAX = 45;
// The release follow (P3-04): the same, at the alpha pace.
const RELEASE_FOLLOW_MAX = 45;

const ALPHA_NO_ANSWER_TEXT =
	"No answer from the hub. A run may or may not have started. Try again sends the same request.";
const ALPHA_FOLLOWING_TEXT =
	"The first request is still under way. The page is following it.";

const NO_ANSWER_TEXT =
	"No answer from the hub. The tag may or may not have been made. Try again sends the same request.";
const FOLLOWING_TEXT =
	"The first request is still under way. The page is following it.";
const NOT_LIVE_TEXT = "Waiting for the connection to the hub.";

let view = $state<StreamState>({ status: "connecting", items: new Map() });
let cards = $state<Record<string, ReleaseCard>>({});
let attempts = $state<Record<string, ReleaseAttempt>>({});
let alphaAttempts = $state<Record<string, AlphaAttempt>>({});
let alphaGaveUp = $state<Record<string, boolean>>({});
let kinds = $state<Record<string, Kind>>({});
let notes = $state<Record<string, string>>({});
let gaveUp = $state<Record<string, boolean>>({});
let bumpAttempts = $state<Record<string, BumpAttempt>>({});
let bumpGaveUp = $state<Record<string, boolean>>({});
let releaseGaveUp = $state<Record<string, boolean>>({});
// True for the life of each read of a service's preview.
let checking = $state<Record<string, boolean>>({});
// When each service's last good read finished.
const readAt: Record<string, Date> = {};
let disposed = false;

const follows = new Map<string, number>();
const alphaFollows = new Map<string, number>();
const bumpFollows = new Map<string, number>();
const releaseFollows = new Map<string, number>();
const timers = new Map<string, ReturnType<typeof setTimeout>>();
const loading = new Set<string>();
// A reload asked for while one is under way; true when it must skip the hub's
// cache.
const again = new Map<string, boolean>();
const queue: string[] = [];
const seen = new Set<string>();
let inFlight = 0;

$effect(() => {
	disposed = false;
	const off = stream.subscribe((v) => {
		view = v;
	});
	return () => {
		disposed = true;
		off();
		for (const t of timers.values()) clearTimeout(t);
		timers.clear();
	};
});

const rows = $derived(deployRows(view.items));
const runs = $derived(runsFor(view.items));
const services = $derived(rows.map((r) => r.service));

// Each service on the board is asked once, up to LOADS_AT_ONCE at a time.
// The hub has no list of the services that have a release table, so the ones
// that answer no_release show "Not released from the panel." in place of the
// panel. Nothing is read before the section is first opened.
let opened = $state(false);
$effect(() => {
	if (active) opened = true;
});

$effect(() => {
	if (!opened) return;
	for (const s of services) {
		if (!seen.has(s)) {
			seen.add(s);
			queue.push(s);
		}
	}
	pump();
});

function pump() {
	while (!disposed && inFlight < LOADS_AT_ONCE && queue.length > 0) {
		const s = queue.shift();
		if (s === undefined) break;
		inFlight += 1;
		void load(s).finally(() => {
			inFlight -= 1;
			pump();
		});
	}
}

function stopTimer(service: string) {
	const t = timers.get(service);
	if (t !== undefined) clearTimeout(t);
	timers.delete(service);
}

// Looks at the service's latest requests. While a stable one is tagging or
// unconfirmed the preview is read again every `followMs`, up to FOLLOW_MAX
// times. While an alpha one is live it is read again every `alphaFollowMs`, up
// to ALPHA_FOLLOW_MAX times, and only reads at that pace count. The stable pace
// leads when both are live. No re-read is ever fresh.
function startedPending(service: string): boolean {
	const a = alphaAttempts[service];
	return (
		a?.phase === "started" &&
		cards[service]?.preview?.prerelease?.latestRequest?.requestId !==
			a.requestId
	);
}

// An opened bump the preview does not show yet.
function bumpPending(service: string): boolean {
	const a = bumpAttempts[service];
	if (a?.phase !== "opened") return false;
	return !bumpShown(a, cards[service]?.preview ?? null);
}

// The row has no request id, so it is matched on version and number.
function bumpShown(a: BumpAttempt, p: Preview | null): boolean {
	const l = p?.bump?.latest;
	return (
		l !== null &&
		l !== undefined &&
		l.version === a.version &&
		(a.prNumber === null || l.prNumber === a.prNumber)
	);
}

function plan(service: string) {
	stopTimer(service);
	if (disposed) return;
	const p = cards[service]?.preview;
	const state = p?.latestRequest?.state;
	const stableLive = state !== undefined && FOLLOWING.has(state);
	const astate = p?.prerelease?.latestRequest?.state;
	// A request the hub accepted but the preview does not show yet counts as
	// live, so a failed reload does not end the follow.
	const alphaLive =
		(astate !== undefined && ALPHA_LIVE.has(astate)) || startedPending(service);
	const bstate = p?.bump?.latest?.state;
	const bumpLive =
		(bstate !== undefined && BUMP_LIVE.has(bstate)) || bumpPending(service);
	// The newest panel release, while a stage of it is still moving.
	const releaseLive = followLive(p?.follow ?? null);
	if (!releaseLive) {
		releaseFollows.delete(service);
		releaseGaveUp[service] = false;
	}
	if (!stableLive) {
		follows.delete(service);
		gaveUp[service] = false;
	}
	if (!alphaLive) {
		alphaFollows.delete(service);
		alphaGaveUp[service] = false;
	}
	if (!bumpLive) {
		bumpFollows.delete(service);
		bumpGaveUp[service] = false;
	}
	let stableTick = false;
	if (stableLive) {
		if ((follows.get(service) ?? 0) >= FOLLOW_MAX) gaveUp[service] = true;
		else stableTick = true;
	}
	let alphaTick = false;
	if (alphaLive) {
		if ((alphaFollows.get(service) ?? 0) >= ALPHA_FOLLOW_MAX) {
			alphaGaveUp[service] = true;
		} else {
			alphaTick = true;
		}
	}
	let bumpTick = false;
	if (bumpLive) {
		if ((bumpFollows.get(service) ?? 0) >= BUMP_FOLLOW_MAX) {
			bumpGaveUp[service] = true;
		} else {
			bumpTick = true;
		}
	}
	let releaseTick = false;
	if (releaseLive) {
		if ((releaseFollows.get(service) ?? 0) >= RELEASE_FOLLOW_MAX) {
			releaseGaveUp[service] = true;
		} else {
			releaseTick = true;
		}
	}
	if (!stableTick && !alphaTick && !bumpTick && !releaseTick) return;
	// The stable pace leads. Alpha, bump and release ticks share one timer at
	// the slowest of their paces.
	const slow = Math.max(
		alphaTick || releaseTick ? alphaFollowMs : 0,
		bumpTick ? bumpFollowMs : 0,
	);
	const ms = stableTick ? followMs : slow;
	timers.set(
		service,
		setTimeout(() => {
			timers.delete(service);
			if (disposed) return;
			if (stableTick) follows.set(service, (follows.get(service) ?? 0) + 1);
			if (alphaTick && ms >= alphaFollowMs) {
				alphaFollows.set(service, (alphaFollows.get(service) ?? 0) + 1);
			}
			if (bumpTick && ms >= bumpFollowMs) {
				bumpFollows.set(service, (bumpFollows.get(service) ?? 0) + 1);
			}
			if (releaseTick && ms >= alphaFollowMs) {
				releaseFollows.set(service, (releaseFollows.get(service) ?? 0) + 1);
			}
			void load(service);
		}, ms),
	);
}

async function load(service: string, fresh = false): Promise<void> {
	if (disposed) return;
	// Never while a request is being sent.
	if (
		attempts[service]?.phase === "sending" ||
		alphaAttempts[service]?.phase === "sending" ||
		bumpAttempts[service]?.phase === "sending"
	) {
		plan(service);
		return;
	}
	if (loading.has(service)) {
		again.set(service, (again.get(service) ?? false) || fresh);
		return;
	}
	loading.add(service);
	checking[service] = true;
	if (cards[service] === undefined) {
		cards[service] = { status: "loading", preview: null, text: null };
	}
	const r = await getPreview(service, fetcher, { fresh });
	loading.delete(service);
	checking[service] = false;
	if (disposed) return;
	const prev = cards[service]?.preview ?? null;
	if (r.kind === "signed_out") {
		onsignedout();
		return;
	}
	if (r.kind === "ok") {
		readAt[service] = now();
		cards[service] = { status: "ready", preview: r.preview, text: null };
		// Once the preview shows the request, the attempt has done its job: a
		// later request from another client must not revive it.
		const done = alphaAttempts[service];
		if (
			done?.phase === "started" &&
			r.preview.prerelease?.latestRequest?.requestId === done.requestId
		) {
			delete alphaAttempts[service];
		}
		const bdone = bumpAttempts[service];
		if (bdone?.phase === "opened" && bumpShown(bdone, r.preview)) {
			delete bumpAttempts[service];
		}
	} else if (r.kind === "refused" && r.error === "no_release") {
		cards[service] = { status: "hidden", preview: null, text: null };
	} else {
		const text =
			r.kind === "refused"
				? previewReasonText(r.error)
				: r.kind === "limited"
					? TOO_MANY_TEXT
					: "No answer from the hub.";
		const at = readAt[service];
		cards[service] = {
			status: prev === null ? "failed" : "ready",
			preview: prev,
			text: prev !== null && at !== undefined ? lastReadText(at, text) : text,
		};
	}
	plan(service);
	const more = again.get(service);
	if (more !== undefined) {
		again.delete(service);
		void load(service, more);
	}
}

function refresh(service: string) {
	follows.delete(service);
	gaveUp[service] = false;
	alphaFollows.delete(service);
	alphaGaveUp[service] = false;
	bumpFollows.delete(service);
	bumpGaveUp[service] = false;
	releaseFollows.delete(service);
	releaseGaveUp[service] = false;
	void load(service, true);
}

function busy(service: string): boolean {
	const p = attempts[service]?.phase;
	return p === "panel" || p === "sending" || p === "no_answer";
}

function choiceOf(service: string): Kind {
	return kinds[service] ?? "patch";
}

// The chosen version, the one the stable button names.
function versionOf(p: Preview): string {
	return versionFor(p, choiceOf(p.service));
}

function outcomeOf(p: Preview, version: string): string | null {
	return p.results.find((x) => x.version === version)?.outcome ?? null;
}

// The reason the stable button is off, or null when it is on.
function blocked(p: Preview): string | null {
	const s = p.service;
	if (view.status !== "live") return NOT_LIVE_TEXT;
	const version = versionOf(p);
	const outcome = outcomeOf(p, version);
	if (outcome === null) return "The hub gave no answer for this version.";
	if (outcome !== "allowed") return releaseReasonText(outcome);
	if (!cleanNotes(notes[s] ?? "").ok) return NOTES_REFUSED_TEXT;
	if (busy(s)) return "A release request is open for this service.";
	const st = p.latestRequest?.state;
	if (st !== undefined && FOLLOWING.has(st)) {
		return "A tag is being made on GitHub for this service.";
	}
	return null;
}

function openConfirm(p: Preview) {
	if (blocked(p) !== null) return;
	const c = cleanNotes(notes[p.service] ?? "");
	if (!c.ok) return;
	// One confirmation at a time: these close only a panel, never a send.
	cancelAlpha(p.service);
	cancelBump(p.service);
	attempts[p.service] = {
		service: p.service,
		repo: p.repo,
		version: versionOf(p),
		commit: p.commit,
		notes: c.text,
		phase: "panel",
		requestId: null,
		body: null,
		json: null,
		retried: false,
		tag: null,
		note: null,
	};
}

function cancel(service: string) {
	if (attempts[service]?.phase === "panel") delete attempts[service];
}

// Makes the one request id and body of this attempt, and sends.
function confirm(service: string) {
	const a = attempts[service];
	if (a === undefined || a.phase !== "panel") return;
	const id = newId();
	const body = releaseBody(a.service, a.version, a.commit, id, a.notes);
	a.requestId = id;
	a.body = body;
	a.json = JSON.stringify(body);
	a.phase = "sending";
	void send(service, id);
}

function end(service: string, note: string) {
	const a = attempts[service];
	if (a === undefined) return;
	a.phase = "ended";
	a.body = null;
	a.json = null;
	a.note = note;
	void load(service);
}

async function send(service: string, id: string) {
	const mine = () => !disposed && attempts[service]?.requestId === id;
	const a0 = attempts[service];
	const body = a0?.body;
	const text = a0?.json;
	if (!body || !text) return;
	const out = await withStepUp(
		() => postRelease(body, fetcher, text),
		(r) => r.kind === "step_up",
		credentials,
		fetcher,
		mine,
	);
	if (!mine()) return;
	const a = attempts[service];
	if (a === undefined) return;
	if (out.kind === "problem") {
		if (out.problem === "signed_out") {
			onsignedout();
			return;
		}
		end(service, RELEASE_STEP_UP_TEXT[out.problem]);
		return;
	}
	const r = out.result;
	if (r.kind === "signed_out") {
		onsignedout();
	} else if (r.kind === "tagged") {
		// The tag shown is always the version that was sent.
		a.tag = a.version;
		// The notes went with this tag; the next release must not send them again.
		notes[service] = "";
		a.phase = "tagged";
		a.body = null;
		a.json = null;
		a.note = null;
		void load(service);
	} else if (r.kind === "refused") {
		if (r.error === "under_way") {
			end(service, a.retried ? FOLLOWING_TEXT : releaseReasonText(r.error));
		} else if (r.error === "tag_not_verified") {
			end(service, notVerifiedText(r.reason));
		} else if (r.error === "ref_refused" && !r.maybeCreated) {
			end(service, refRefusedText(r.reason));
		} else {
			end(service, releaseReasonText(r.maybeCreated ? "ref_unknown" : r.error));
		}
	} else if (r.kind === "no_answer" || r.kind === "limited") {
		// A bare 429 keeps the request id, as no answer does: it does not prove
		// that the first send did nothing.
		a.phase = "no_answer";
		a.note = r.kind === "limited" ? TOO_MANY_TEXT : NO_ANSWER_TEXT;
	} else {
		end(service, RELEASE_STEP_UP_TEXT.still_needed);
	}
}

// Sends the same request again, with the same id and the same text.
function tryAgain(service: string) {
	const a = attempts[service];
	if (a === undefined || a.phase !== "no_answer" || a.requestId === null) {
		return;
	}
	a.phase = "sending";
	a.retried = true;
	a.note = null;
	void send(service, a.requestId);
}

function dismiss(service: string) {
	const a = attempts[service];
	if (a?.phase === "no_answer" || a?.phase === "ended") {
		delete attempts[service];
		void load(service);
	}
}

function alphaBusy(service: string): boolean {
	const p = alphaAttempts[service]?.phase;
	return (
		p === "panel" ||
		p === "sending" ||
		p === "no_answer" ||
		startedPending(service)
	);
}

// The reason the Publish alpha button is off, or null when it is on.
function alphaBlocked(p: Preview, pr: Prerelease): string | null {
	const s = p.service;
	if (view.status !== "live") return NOT_LIVE_TEXT;
	if (
		attempts[s]?.phase === "sending" ||
		alphaAttempts[s]?.phase === "sending"
	) {
		return "A request is being sent for this service.";
	}
	if (alphaBusy(s)) return "An alpha request is open for this service.";
	const st = pr.latestRequest?.state;
	if (st !== undefined && ALPHA_LIVE.has(st)) {
		return "An alpha run is under way for this service.";
	}
	if (pr.outcome !== "allowed") return alphaReasonText(pr.outcome);
	return null;
}

function openAlpha(p: Preview) {
	const pr = p.prerelease;
	if (pr === null || !pr.configured || alphaBlocked(p, pr) !== null) return;
	// One confirmation at a time: these close only a panel, never a send.
	cancel(p.service);
	cancelBump(p.service);
	alphaAttempts[p.service] = {
		service: p.service,
		repo: p.repo,
		version: pr.declared ?? "",
		branch: pr.branch,
		commit: p.commit,
		existing:
			pr.newest !== null && pr.newest.commit === p.commit
				? pr.newest.tag
				: null,
		phase: "panel",
		requestId: null,
		body: null,
		json: null,
		retried: false,
		runId: null,
		note: null,
	};
}

function cancelAlpha(service: string) {
	if (alphaAttempts[service]?.phase === "panel") delete alphaAttempts[service];
}

// Makes the one request id and body of this alpha attempt, and sends.
function confirmAlpha(service: string) {
	const a = alphaAttempts[service];
	if (a === undefined || a.phase !== "panel") return;
	const id = newId();
	const body = prereleaseBody(a.service, a.commit, id);
	a.requestId = id;
	a.body = body;
	a.json = JSON.stringify(body);
	a.phase = "sending";
	void sendAlpha(service, id);
}

function endAlpha(service: string, note: string) {
	const a = alphaAttempts[service];
	if (a === undefined) return;
	a.phase = "ended";
	a.body = null;
	a.json = null;
	a.note = note;
	void load(service);
}

async function sendAlpha(service: string, id: string) {
	const mine = () => !disposed && alphaAttempts[service]?.requestId === id;
	const a0 = alphaAttempts[service];
	const body = a0?.body;
	const text = a0?.json;
	if (!body || !text) return;
	const out = await withStepUp(
		() => postPrerelease(body, fetcher, text),
		(r) => r.kind === "step_up",
		credentials,
		fetcher,
		mine,
	);
	if (!mine()) return;
	const a = alphaAttempts[service];
	if (a === undefined) return;
	if (out.kind === "problem") {
		if (out.problem === "signed_out") {
			onsignedout();
			return;
		}
		endAlpha(service, ALPHA_STEP_UP_TEXT[out.problem]);
		return;
	}
	const r = out.result;
	if (r.kind === "signed_out") {
		onsignedout();
	} else if (r.kind === "started") {
		a.runId = r.runId;
		a.phase = "started";
		a.body = null;
		a.json = null;
		a.note = null;
		void load(service);
	} else if (r.kind === "refused") {
		if (r.maybeStarted) {
			endAlpha(service, alphaReasonText("dispatch_unknown"));
		} else if (r.error === "under_way") {
			endAlpha(
				service,
				a.retried ? ALPHA_FOLLOWING_TEXT : alphaReasonText(r.error),
			);
		} else {
			endAlpha(service, alphaReasonText(r.error));
		}
	} else if (r.kind === "no_answer" || r.kind === "limited") {
		// A bare 429 keeps the request id, as no answer does: it does not prove
		// that the first send did nothing.
		a.phase = "no_answer";
		a.note = r.kind === "limited" ? TOO_MANY_TEXT : ALPHA_NO_ANSWER_TEXT;
	} else {
		endAlpha(service, ALPHA_STEP_UP_TEXT.still_needed);
	}
}

// Sends the same alpha request again, with the same id and the same text.
function tryAgainAlpha(service: string) {
	const a = alphaAttempts[service];
	if (a === undefined || a.phase !== "no_answer" || a.requestId === null) {
		return;
	}
	a.phase = "sending";
	a.retried = true;
	a.note = null;
	void sendAlpha(service, a.requestId);
}

function dismissAlpha(service: string) {
	const a = alphaAttempts[service];
	if (a?.phase === "no_answer" || a?.phase === "ended") {
		delete alphaAttempts[service];
		void load(service);
	}
}

const BUMP_SENDING_TEXT = "A request is being sent for this service.";
const BUMP_OPEN_TEXT =
	"A version bump pull request is open for this service. Merge or close it on GitHub first.";
const BUMP_FALLBACK_TEXT =
	"The hub does not offer a version bump for this service just now.";

function bumpOpenAttempt(service: string): boolean {
	const ph = bumpAttempts[service]?.phase;
	return (
		ph === "choose" || ph === "panel" || ph === "sending" || ph === "no_answer"
	);
}

// The reason the Prepare next version button is off, or null when it is on.
function bumpBlocked(p: Preview, b: Bump): string | null {
	const s = p.service;
	if (view.status !== "live") return NOT_LIVE_TEXT;
	if (
		attempts[s]?.phase === "sending" ||
		alphaAttempts[s]?.phase === "sending" ||
		bumpAttempts[s]?.phase === "sending"
	) {
		return BUMP_SENDING_TEXT;
	}
	if (bumpOpenAttempt(s)) return "A bump request is open for this service.";
	const st = b.latest?.state;
	if ((st !== undefined && BUMP_LIVE.has(st)) || bumpPending(s)) {
		return BUMP_OPEN_TEXT;
	}
	if (!b.canAsk) {
		return (
			(b.refusal === null ? undefined : BUMP_REFUSAL_TEXT.get(b.refusal)) ??
			BUMP_FALLBACK_TEXT
		);
	}
	return null;
}

function openBump(p: Preview) {
	const b = p.bump;
	if (b === null || bumpBlocked(p, b) !== null) return;
	// One confirmation at a time: these close only a panel, never a send.
	cancel(p.service);
	cancelAlpha(p.service);
	bumpAttempts[p.service] = {
		service: p.service,
		repo: p.repo,
		branch: p.defaultBranch,
		commit: p.commit,
		version: "",
		phase: "choose",
		requestId: null,
		body: null,
		json: null,
		retried: false,
		prNumber: null,
		note: null,
		noteLink: null,
		noteBranchLeft: null,
	};
}

function chooseBump(service: string, version: string) {
	const a = bumpAttempts[service];
	if (a?.phase !== "choose") return;
	a.version = version;
	a.phase = "panel";
}

function cancelBump(service: string) {
	const ph = bumpAttempts[service]?.phase;
	if (ph === "choose" || ph === "panel") delete bumpAttempts[service];
}

// Makes the one request id and body of this bump attempt, and sends.
function confirmBump(service: string) {
	const a = bumpAttempts[service];
	if (a === undefined || a.phase !== "panel") return;
	const id = newId();
	const body = bumpBody(a.service, a.version, a.commit, id);
	a.requestId = id;
	a.body = body;
	a.json = JSON.stringify(body);
	a.phase = "sending";
	void sendBump(service, id);
}

function endBump(
	service: string,
	note: string,
	extra: { link?: number | null; branchLeft?: string | null } = {},
) {
	const a = bumpAttempts[service];
	if (a === undefined) return;
	a.phase = "ended";
	a.body = null;
	a.json = null;
	a.note = note;
	a.noteLink = extra.link ?? null;
	a.noteBranchLeft = extra.branchLeft ?? null;
	void load(service);
}

async function sendBump(service: string, id: string) {
	const mine = () => !disposed && bumpAttempts[service]?.requestId === id;
	const a0 = bumpAttempts[service];
	const body = a0?.body;
	const text = a0?.json;
	if (!body || !text) return;
	const out = await withStepUp(
		() => postBump(body, fetcher, text),
		(r) => r.kind === "step_up",
		credentials,
		fetcher,
		mine,
	);
	if (!mine()) return;
	const a = bumpAttempts[service];
	if (a === undefined) return;
	if (out.kind === "problem") {
		if (out.problem === "signed_out") {
			onsignedout();
			return;
		}
		endBump(service, BUMP_STEP_UP_TEXT[out.problem]);
		return;
	}
	const r = out.result;
	if (r.kind === "signed_out") {
		onsignedout();
	} else if (r.kind === "opened") {
		a.prNumber = r.prNumber;
		a.phase = "opened";
		a.body = null;
		a.json = null;
		a.note = null;
		void load(service);
	} else if (r.kind === "refused") {
		const branchLeft = r.branchLeft ? bumpBranchLeftText(r.branch) : null;
		if (r.error === "under_way") {
			endBump(
				service,
				a.retried ? BUMP_FOLLOWING_TEXT : bumpReasonText(r.error),
				{ branchLeft },
			);
		} else if (r.error === "branch_exists") {
			const named = bumpBranchName(r.branch);
			endBump(
				service,
				`${bumpReasonText(r.error)}${named === "the bump branch" ? "" : ` Branch: ${named}`}`,
				{ branchLeft },
			);
		} else if (r.error === "bump_open") {
			endBump(service, bumpReasonText(r.error), {
				link: r.prNumber ?? null,
				branchLeft,
			});
		} else if (r.error === "branch_refused") {
			endBump(service, branchRefusedText(r.reason), { branchLeft });
		} else if (r.error === "bump_file") {
			const pv = cards[service]?.preview;
			const known =
				r.path !== undefined &&
				pv !== null &&
				pv !== undefined &&
				(pv.versionFile.path === r.path ||
					(pv.bump?.files ?? []).some((f) => f.path === r.path));
			endBump(
				service,
				`${bumpReasonText(r.error)}${known ? ` File: ${r.path}` : ""}`,
				{ branchLeft },
			);
		} else {
			endBump(service, bumpReasonText(r.error), { branchLeft });
		}
	} else if (r.kind === "no_answer" || r.kind === "limited") {
		// A bare 429 keeps the request id, as no answer does: it does not prove
		// that the first send did nothing.
		a.phase = "no_answer";
		a.note = r.kind === "limited" ? TOO_MANY_TEXT : BUMP_NO_ANSWER_TEXT;
	} else {
		endBump(service, BUMP_STEP_UP_TEXT.still_needed);
	}
}

// Sends the same bump request again, with the same id and the same text.
function tryAgainBump(service: string) {
	const a = bumpAttempts[service];
	if (a === undefined || a.phase !== "no_answer" || a.requestId === null) {
		return;
	}
	a.phase = "sending";
	a.retried = true;
	a.note = null;
	void sendBump(service, a.requestId);
}

function dismissBump(service: string) {
	const a = bumpAttempts[service];
	if (a?.phase === "no_answer") {
		delete bumpAttempts[service];
		void load(service);
	}
}

const DEPLOY_NO_ANSWER_TEXT =
	"No answer from the hub. The deploy may or may not have started. Try again sends the same request.";

let deployAttempts = $state<Record<string, DeployAttempt>>({});
// The version picked in each rollback select, by `runKey`. What the select
// shows and what the button opens both come from `chosenVersion`.
let picked = $state<Record<string, string>>({});

// Once the stream shows the run of an attempt, the stream item wins and the
// attempt is over. An attempt still being sent waits for its answer.
$effect(() => {
	for (const [key, a] of Object.entries(deployAttempts)) {
		if (
			a.requestId !== null &&
			a.phase !== "sending" &&
			a.phase !== "panel" &&
			runs.get(key)?.requestId === a.requestId
		) {
			delete deployAttempts[key];
		}
	}
});

// A request is open while its panel, its send or its retry is open, or while
// the stream has not yet shown its run.
function deployBusy(key: string): boolean {
	const a = deployAttempts[key];
	return a !== undefined && a.phase !== "ended";
}

function runLive(run: Run | undefined): boolean {
	return run !== undefined && LIVE_RUN_STATES.includes(run.state);
}

// The reason a button is off, or null when it is on. The hub's offer decides
// the rules; this only adds what the screen itself knows.
function deployBlocked(
	r: DeployRow,
	o: Offer,
	ignoreRefusal = false,
): string | null {
	const key = runKey(r.service, o.environment);
	if (view.status !== "live") return "Waiting for the connection to the hub.";
	if (r.stale) return REFUSAL_TEXT.get("board_stale") ?? "board_stale";
	if (!ignoreRefusal && o.refusal !== null) return reasonText(o.refusal);
	if (o.version === null) return reasonText("version");
	return held(key);
}

// What holds an environment whatever is offered: an open attempt, or a run.
function held(key: string): string | null {
	if (deployBusy(key)) return "A deploy request is open for this environment.";
	if (runLive(runs.get(key))) return "A run is under way on GitHub.";
	return null;
}

// The versions the hub lists for one environment of a row.
function listed(r: DeployRow, env: Offer["environment"]): RollbackVersion[] {
	return r.rollback.find((x) => x.environment === env)?.versions ?? [];
}

// The version the select shows and the button opens: the stored pick if it is
// still in the list, else the first version with no refusal, else the first.
function chosenVersion(
	r: DeployRow,
	env: Offer["environment"],
): RollbackVersion | null {
	const versions = listed(r, env);
	const kept = versions.find(
		(v) => v.version === picked[runKey(r.service, env)],
	);
	return (
		kept ?? versions.find((v) => v.refusal === null) ?? versions[0] ?? null
	);
}

// The reason the rollback button is off, or null. The same screen rules as the
// deploy buttons, and the version's own refusal.
function rollbackBlocked(
	r: DeployRow,
	env: Offer["environment"],
	v: RollbackVersion | null,
): string | null {
	if (view.status !== "live") return "Waiting for the connection to the hub.";
	if (r.stale) return REFUSAL_TEXT.get("board_stale") ?? "board_stale";
	if (v === null) return reasonText("version");
	if (v.refusal !== null) return reasonText(v.refusal);
	return held(runKey(r.service, env));
}

function put(key: string, a: DeployAttempt) {
	deployAttempts[key] = a;
}

// The version is given, so a panel names exactly what it will sendDeploy.
function begin(
	r: DeployRow,
	env: Offer["environment"],
	version: string,
	breakGlass: boolean,
	rollback: boolean,
): DeployAttempt | null {
	const key = runKey(r.service, env);
	if (deployBusy(key)) return null;
	const live = env === "prod" ? r.production : r.staging;
	return {
		service: r.service,
		env,
		repo: r.repo,
		version,
		breakGlass,
		rollback,
		live: live === NONE ? null : live,
		phase: "panel",
		reason: "",
		requestId: null,
		body: null,
		runUrl: null,
		note: null,
	};
}

function deployStaging(r: DeployRow, o: Offer) {
	if (deployBlocked(r, o) !== null || o.version === null) return;
	const a = begin(r, o.environment, o.version, false, false);
	if (a === null) return;
	const key = runKey(r.service, o.environment);
	put(key, a);
	confirmDeploy(key);
}

function openDeployPanel(r: DeployRow, o: Offer, breakGlass: boolean) {
	if (deployBlocked(r, o, breakGlass) !== null || o.version === null) return;
	const a = begin(r, o.environment, o.version, breakGlass, false);
	if (a !== null) put(runKey(r.service, o.environment), a);
}

// Opens the confirmDeploy panel for the chosen earlier version, for staging too. It
// checks the same rules as the button shows, itself.
function openRollback(r: DeployRow, env: Offer["environment"]) {
	const v = chosenVersion(r, env);
	if (v === null || rollbackBlocked(r, env, v) !== null) return;
	const a = begin(r, env, v.version, false, true);
	if (a !== null) put(runKey(r.service, env), a);
}

function setReason(key: string, v: string) {
	const a = deployAttempts[key];
	if (a?.phase === "panel") a.reason = v;
}

function cancelDeploy(key: string) {
	if (deployAttempts[key]?.phase === "panel") delete deployAttempts[key];
}

// Makes the one request id and body of this attempt, and sends. A second call
// while the attempt is open does nothing.
function confirmDeploy(key: string) {
	const a = deployAttempts[key];
	if (a === undefined || a.phase !== "panel") return;
	let reason: string | undefined;
	if (a.breakGlass) {
		const t = checkReason(a.reason);
		if (t === null) return;
		reason = t;
	}
	const id = newId();
	a.requestId = id;
	a.body = deployBody(a.service, a.env, a.version, id, reason);
	a.reason = "";
	a.phase = "sending";
	void sendDeploy(key, id);
}

function endDeploy(key: string, note: string) {
	const a = deployAttempts[key];
	if (a === undefined) return;
	a.phase = "ended";
	a.body = null;
	a.reason = "";
	a.note = note;
}

async function sendDeploy(key: string, id: string) {
	const mine = () => !disposed && deployAttempts[key]?.requestId === id;
	const body = deployAttempts[key]?.body;
	if (!body) return;
	const out = await withStepUp(
		() => postDeploy(body, fetcher),
		(r) => r.kind === "step_up",
		credentials,
		fetcher,
		mine,
	);
	if (!mine()) return;
	const a = deployAttempts[key];
	if (a === undefined) return;
	if (out.kind === "problem") {
		if (out.problem === "signed_out") {
			onsignedout();
			return;
		}
		endDeploy(key, STEP_UP_TEXT[out.problem]);
		return;
	}
	const r = out.result;
	if (r.kind === "signed_out") {
		onsignedout();
		return;
	}
	// The run of this very request is already on the stream: it wins.
	if (runs.get(key)?.requestId === id) {
		delete deployAttempts[key];
		return;
	}
	if (r.kind === "started") {
		a.phase = "started";
		a.body = null;
		a.runUrl = r.runUrl;
	} else if (r.kind === "refused") {
		endDeploy(key, reasonText(r.error));
	} else if (r.kind === "no_answer") {
		a.phase = "no_answer";
		a.note = DEPLOY_NO_ANSWER_TEXT;
	} else {
		endDeploy(key, STEP_UP_TEXT.still_needed);
	}
}

// Sends the same request again, with the same id and body.
function tryAgainDeploy(key: string) {
	const a = deployAttempts[key];
	if (a === undefined || a.phase !== "no_answer" || a.requestId === null) {
		return;
	}
	a.phase = "sending";
	a.note = null;
	void sendDeploy(key, a.requestId);
}

function dismissDeploy(key: string) {
	const a = deployAttempts[key];
	if (a?.phase === "no_answer" || a?.phase === "ended")
		delete deployAttempts[key];
}

// The service the address names, or null. Only a Release and deploy address
// changes it, so another section's address leaves the choice as it was.
let routeService = $state<string | null>(
	routeFromHash(window.location.hash).service,
);

$effect(() => {
	const onHash = () => {
		const r = routeFromHash(window.location.hash);
		if (r.section.id === "ship") routeService = r.service;
	};
	window.addEventListener("hashchange", onHash);
	return () => window.removeEventListener("hashchange", onHash);
});

const toneClass: Record<DeployRow["marksTone"], string> = {
	ok: "text-ok",
	warn: "text-warn",
	loss: "text-loss",
	muted: "text-muted",
	plain: "",
};

const entries = $derived(shipEntries(rows, cards, runs));
const sel = $derived(chosenEntry(entries, routeService));

// What the panels read and call. They hold no state of their own: every value
// comes from here and every change goes through a handler here.
const releaseCtl: ReleaseCtl = {
	card: (s) => cards[s],
	attempt: (s) => attempts[s],
	alphaAttempt: (s) => alphaAttempts[s],
	bumpAttempt: (s) => bumpAttempts[s],
	checking: (s) => checking[s] === true,
	gaveUp: (s) => gaveUp[s] === true,
	alphaGaveUp: (s) => alphaGaveUp[s] === true,
	bumpGaveUp: (s) => bumpGaveUp[s] === true,
	followGaveUp: (s) => releaseGaveUp[s] === true,
	notes: (s) => notes[s] ?? "",
	setNotes: (s, v) => {
		notes[s] = v;
	},
	choiceOf,
	choose: (s, k) => {
		kinds[s] = k;
	},
	outcomeOf,
	blocked,
	alphaBlocked,
	bumpBlocked,
	bumpPending,
	refresh,
	openConfirm,
	cancel,
	confirm,
	tryAgain,
	dismiss,
	openAlpha,
	cancelAlpha,
	confirmAlpha,
	tryAgainAlpha,
	dismissAlpha,
	openBump,
	chooseBump,
	cancelBump,
	confirmBump,
	tryAgainBump,
	dismissBump,
};

const envCtl: EnvCtl = {
	attempt: (key) => deployAttempts[key],
	run: (key) => runs.get(key),
	blocked: deployBlocked,
	listed,
	chosenVersion,
	rollbackBlocked,
	pick: (key, v) => {
		picked[key] = v;
	},
	deployStaging,
	openPanel: openDeployPanel,
	openRollback,
	setReason,
	cancel: cancelDeploy,
	confirm: confirmDeploy,
	tryAgain: tryAgainDeploy,
	dismiss: dismissDeploy,
};
</script>

<section class="mt-4">
	{#if view.status === "closed"}
		<p class="text-sm text-warn">The stream has closed. Reload the page to try again.</p>
	{:else if rows.length === 0}
		<p class="text-sm text-muted">
			{view.status === "connecting" && view.items.size === 0
				? "Connecting to the hub…"
				: "No services yet."}
		</p>
	{/if}

	{#if entries.length > 0}
		<div class="mt-4 flex flex-col gap-6 md:flex-row" data-ship>
			<nav aria-label="Services" class="min-w-0 md:w-56 md:shrink-0">
				<ul class="flex flex-col gap-2">
					{#each entries as e (e.service)}
						{@const here = typeof sel === "object" && sel !== null && sel.service === e.service}
						<li class="min-w-0">
							<a
								href="#/ship/{e.service}"
								data-ship-entry={e.service}
								aria-current={here ? "true" : undefined}
								class="block min-w-0 break-words rounded-md border p-2 text-13 text-2 {here ? 'border-text bg-raised' : 'border-border'}"
							>
								<span class="text-text" data-entry-name>{e.service}{#if e.stale}{" "}<span class="text-muted">(stale)</span>{/if}</span>
								<span class="block" data-entry-versions>Staging {e.staging}, production {e.production}</span>
								{#if e.marks !== NONE}
									<span class="block {toneClass[e.marksTone]}" data-entry-marks>{e.marks}</span>
								{/if}
								{#if e.deploying}
									<span class="block text-2" data-entry-deploying>deploying</span>
								{/if}
								<span class="block {toneClass[e.status.tone]}" data-entry-status>{e.status.text}</span>
							</a>
						</li>
					{/each}
				</ul>
			</nav>

			<div class="min-w-0 flex-1" data-ship-detail>
				{#if sel === "unknown"}
					<p class="text-13 text-muted" data-no-service>{NO_SERVICE_TEXT}</p>
				{:else if sel !== null}
					{@const row = rows.find((r) => r.service === sel.service)}
					<h2 class="text-base font-medium text-text" data-detail-name>{sel.service}</h2>
					<p class="mt-1 text-13 text-muted" data-detail-repo>{sel.repo ?? ""}</p>
					<ReleasePanel service={sel.service} ctl={releaseCtl} />
					{#if row !== undefined}
						<EnvironmentsPanel {row} ctl={envCtl} />
					{/if}
				{/if}
			</div>
		</div>
	{/if}
</section>
