<script lang="ts">
import { type FetchLike, realFetch } from "./auth";
import { deployRows } from "./deploys";
import ReleaseConfirm from "./ReleaseConfirm.svelte";
import {
	type BumpBody,
	bumpBody,
	getPreview,
	type PrereleaseBody,
	postBump,
	postPrerelease,
	postRelease,
	prereleaseBody,
	type ReleaseBody,
	releaseBody,
} from "./releaseRequest";
import {
	ALPHA_LIVE,
	ALPHA_STEP_UP_TEXT,
	ALPHA_WAITING_TEXT,
	alphaReasonText,
	alphaTagLink,
	BUMP_CHECKS_TEXT,
	BUMP_FOLLOWING_TEXT,
	BUMP_LIVE,
	BUMP_NO_ANSWER_TEXT,
	BUMP_OPENED_TEXT,
	BUMP_REFUSAL_TEXT,
	BUMP_STEP_UP_TEXT,
	BUMP_WAITING_TEXT,
	type Bump,
	branchRefusedText,
	builtOtherText,
	bumpBranchLeftText,
	bumpBranchName,
	bumpConfirmText,
	bumpReasonText,
	bumpStateText,
	cleanNotes,
	FOLLOWING,
	HEAD_CHANGED_TEXT,
	lastReadText,
	NOTES_MAX,
	NOTES_REFUSED_TEXT,
	notesStateText,
	notVerifiedText,
	type Prerelease,
	type Preview,
	PUBLISHED_AGAIN_TEXT,
	prereleaseStateText,
	previewReasonText,
	pullLink,
	RELEASE_STEP_UP_TEXT,
	refRefusedText,
	releaseReasonText,
	requestStateText,
	runLink,
	SIGNING_NOT_SET_TEXT,
	tagLink,
} from "./releases";
import { BUTTON_CLASS, type CredentialsLike } from "./signin";
import { withStepUp } from "./stepup";
import type { Stream, StreamState } from "./stream";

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

type Kind = "patch" | "minor" | "major" | "file";
const KINDS: Kind[] = ["patch", "minor", "major"];

// The choices this preview offers: `file` only when the hub gave it.
function kindsOf(p: Preview): Kind[] {
	return p.proposals.file === undefined ? KINDS : [...KINDS, "file"];
}

type Card = {
	status: "loading" | "ready" | "hidden" | "failed";
	preview: Preview | null;
	// The fixed text of the last failed read, or null.
	text: string | null;
};

// One attempt for each service. It holds the version, commit and notes the
// confirm showed, and the body built once for that attempt: every send of the
// attempt uses the same request id and the same text, byte for byte.
type Attempt = {
	service: string;
	repo: string;
	version: string;
	commit: string;
	notes: string | null;
	phase: "panel" | "sending" | "no_answer" | "tagged" | "ended";
	requestId: string | null;
	body: ReleaseBody | null;
	json: string | null;
	retried: boolean;
	tag: string | null;
	note: string | null;
};

// The attempt for an alpha, kept apart from the stable one. Its body is built
// once: every send uses the same request id and the same text.
type AlphaAttempt = {
	service: string;
	repo: string;
	version: string;
	branch: string;
	commit: string;
	// The newest alpha's tag when it is already on this commit.
	existing: string | null;
	phase: "panel" | "sending" | "no_answer" | "started" | "ended";
	requestId: string | null;
	body: PrereleaseBody | null;
	json: string | null;
	retried: boolean;
	runId: number | null;
	note: string | null;
};

// The attempt for a bump, kept apart from the others. Its body is built once
// when Confirm is pressed: every send uses the same request id and text.
type BumpAttempt = {
	service: string;
	repo: string;
	branch: string;
	commit: string;
	version: string;
	phase: "choose" | "panel" | "sending" | "no_answer" | "opened" | "ended";
	requestId: string | null;
	body: BumpBody | null;
	json: string | null;
	retried: boolean;
	prNumber: number | null;
	note: string | null;
	// A pull request the note points to, a number checked by pullLink.
	noteLink: number | null;
	// A line added to the note, shown as text.
	noteBranchLeft: string | null;
};

const ALPHA_NO_ANSWER_TEXT =
	"No answer from the hub. A run may or may not have started. Try again sends the same request.";
const ALPHA_FOLLOWING_TEXT =
	"The first request is still under way. The page is following it.";
const ALPHA_STARTED_TEXT = "Alpha requested. The page is following the run.";

const NO_ANSWER_TEXT =
	"No answer from the hub. The tag may or may not have been made. Try again sends the same request.";
const FOLLOWING_TEXT =
	"The first request is still under way. The page is following it.";
const WAITING_TEXT = "Still waiting for GitHub. Press Refresh to look again.";
const NOT_LIVE_TEXT = "Waiting for the connection to the hub.";

let view = $state<StreamState>({ status: "connecting", items: new Map() });
let cards = $state<Record<string, Card>>({});
let attempts = $state<Record<string, Attempt>>({});
let alphaAttempts = $state<Record<string, AlphaAttempt>>({});
let alphaGaveUp = $state<Record<string, boolean>>({});
let chosen = $state<Record<string, Kind>>({});
let notes = $state<Record<string, string>>({});
let gaveUp = $state<Record<string, boolean>>({});
let bumpAttempts = $state<Record<string, BumpAttempt>>({});
let bumpGaveUp = $state<Record<string, boolean>>({});
// True for the life of each read of a service's preview.
let checking = $state<Record<string, boolean>>({});
// When each service's last good read finished.
const readAt: Record<string, Date> = {};
let disposed = false;

const follows = new Map<string, number>();
const alphaFollows = new Map<string, number>();
const bumpFollows = new Map<string, number>();
const timers = new Map<string, ReturnType<typeof setTimeout>>();
const loading = new Set<string>();
// A reload asked for while one is under way; true when it must skip the hub's
// cache.
const again = new Map<string, boolean>();
const queue: string[] = [];
const seen = new Set<string>();
let active = 0;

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

const services = $derived(deployRows(view.items).map((r) => r.service));

// Each service on the board is asked once, up to LOADS_AT_ONCE at a time. The
// hub has no list
// of the services that have a release table, so the ones that answer
// no_release are hidden.
$effect(() => {
	for (const s of services) {
		if (!seen.has(s)) {
			seen.add(s);
			queue.push(s);
		}
	}
	pump();
});

function pump() {
	while (!disposed && active < LOADS_AT_ONCE && queue.length > 0) {
		const s = queue.shift();
		if (s === undefined) break;
		active += 1;
		void load(s).finally(() => {
			active -= 1;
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
	if (!stableTick && !alphaTick && !bumpTick) return;
	// The stable pace leads. Alpha and bump ticks share one timer at the slower
	// of their paces.
	const slow = Math.max(
		alphaTick ? alphaFollowMs : 0,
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
	void load(service, true);
}

const hiddenNames = $derived(
	services.filter((s) => cards[s]?.status === "hidden"),
);
const shown = $derived(
	services.filter((s) => {
		const st = cards[s]?.status;
		return st !== undefined && st !== "hidden";
	}),
);

function busy(service: string): boolean {
	const p = attempts[service]?.phase;
	return p === "panel" || p === "sending" || p === "no_answer";
}

function choiceOf(service: string): Kind {
	return chosen[service] ?? "patch";
}

// The chosen version. A `file` choice the preview no longer offers falls back
// to patch rather than sending nothing.
function versionOf(p: Preview): string {
	const k = choiceOf(p.service);
	if (k === "file") return p.proposals.file ?? p.proposals.patch;
	return p.proposals[k];
}

function outcomeOf(p: Preview, version: string): string | null {
	return p.results.find((x) => x.version === version)?.outcome ?? null;
}

// The reason the Release button is off, or null when it is on.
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
		// The tag from the answer only when it is the one that was sent.
		a.tag = r.tag === a.version && r.commit === a.commit ? r.tag : a.version;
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
	} else if (r.kind === "no_answer") {
		a.phase = "no_answer";
		a.note = NO_ANSWER_TEXT;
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
	} else if (r.kind === "no_answer") {
		a.phase = "no_answer";
		a.note = ALPHA_NO_ANSWER_TEXT;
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
	} else if (r.kind === "no_answer") {
		a.phase = "no_answer";
		a.note = BUMP_NO_ANSWER_TEXT;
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

function shortSha(s: string): string {
	return s.slice(0, 7);
}
</script>

<section class="mt-4">
	{#if view.status === "closed"}
		<p class="text-sm text-warn">The stream has closed. Reload the page to try again.</p>
	{:else if services.length === 0}
		<p class="text-sm text-muted">
			{view.status === "connecting" && view.items.size === 0
				? "Connecting to the hub…"
				: "No services yet."}
		</p>
	{/if}

	{#each shown as s (s)}
		{@const card = cards[s]}
		{@const p = card?.preview ?? null}
		{@const a = attempts[s]}
		{@const aa = alphaAttempts[s]}
		{@const ba = bumpAttempts[s]}
		<div class="mt-4 max-w-3xl rounded-md border border-border p-4 text-sm text-2" data-release={s}>
			<div class="flex flex-wrap items-center gap-3">
				<h2 class="text-base font-medium text-text">{s}</h2>
				<button
					type="button"
					class={BUTTON_CLASS}
					disabled={checking[s] === true || a?.phase === "sending"}
					onclick={() => refresh(s)}
				>
					Refresh
				</button>
				{#if checking[s] === true && p !== null}
					<span class="inline-flex items-center gap-1 text-xs text-muted" data-checking>
						<span
							aria-hidden="true"
							class="inline-block size-3 animate-spin motion-reduce:animate-none rounded-full border-2 border-current border-t-transparent"
						></span>
						Checking…
					</span>
				{/if}
			</div>

			{#if card?.status === "loading"}
				<p class="mt-2 text-muted">Loading…</p>
			{/if}
			{#if card?.text}
				<p class="mt-2 text-warn" role="alert" data-read-error>{card.text}</p>
			{/if}

			{#if p !== null}
				{@const off = blocked(p)}
				{@const pr = p.prerelease}
				{@const aoff = pr !== null && pr.configured ? alphaBlocked(p, pr) : null}
				{@const link = p.latestRequest ? tagLink(p.repo, p.latestRequest.tag) : null}
				{#snippet alphaControls()}
					{#if pr !== null && pr.configured}
						<button
							type="button"
							class={BUTTON_CLASS}
							disabled={aoff !== null}
							onclick={() => openAlpha(p)}
						>
							Publish alpha
						</button>
						{#if aoff !== null}
							<span class="text-xs text-muted" data-alpha-reason>{aoff}</span>
						{/if}
					{/if}
				{/snippet}
				<p class="mt-2" data-head>
					{p.repo}, branch {p.defaultBranch}, head <span class="text-text">{p.commit}</span>
				</p>
				<p class="mt-1" data-latest-stable>
					Stable: <span class="text-text">{p.latestStable ?? "No stable tag yet"}</span>
				</p>
				<p class="mt-1" data-alpha>
					Alpha:
					<span class="text-text">
						{#if pr === null}
							The hub sent no alpha details.
						{:else if !pr.configured}
							{alphaReasonText("no_prerelease")}
						{:else if pr.newest !== null}
							{pr.newest.tag} at {pr.newest.commit.slice(0, 12)}
						{:else}
							No alpha yet
						{/if}
					</span>
				</p>

				<h3 class="mt-3 text-13 font-medium text-text">Commits since the last stable tag</h3>
				{#if p.commits === null}
					<p class="mt-1 text-muted" data-commits>No stable tag yet, so there is nothing to compare.</p>
				{:else if p.commits.length === 0}
					<p class="mt-1 text-muted" data-commits>No commits since the last stable tag.</p>
				{:else}
					<ul class="mt-1" data-commits>
						{#each p.commits as c, i (i)}
							<li><span class="text-muted">{shortSha(c.sha)}</span> <span class="text-text">{c.title}</span></li>
						{/each}
					</ul>
					{#if p.commitsCut}
						<p class="text-muted" data-commits-cut>
							and {p.commitsTotal !== null ? Math.max(p.commitsTotal - p.commits.length, 0) : "more"} more
						</p>
					{/if}
				{/if}

				<h3 class="mt-3 text-13 font-medium text-text">CI</h3>
				{#if p.notGreen.length === 0}
					<p class="mt-1 text-ok" data-ci>No failed or pending checks</p>
				{:else}
					<ul class="mt-1" data-ci>
						{#each p.notGreen as n, i (i)}
							<li class={n.state === "failed" ? "text-loss" : "text-warn"}>
								{n.name} ({n.kind === "check_run" ? "check run" : "status"}): {n.state}
							</li>
						{/each}
					</ul>
				{/if}
				{#if p.notGreenCut}
					<p class="text-muted" data-checks-cut>and more checks not shown</p>
				{/if}

				<h3 class="mt-3 text-13 font-medium text-text">Version file</h3>
				<p class="mt-1" data-version-file>
					{p.versionFile.path} ({p.versionFile.kind}):
					{#if p.versionFile.refusal !== null}
						<span class="text-warn">{releaseReasonText(p.versionFile.refusal)}</span>
					{:else}
						<span class="text-text">{p.versionFile.value ?? ""}{p.versionFile.valueCut ? "…" : ""}</span>
					{/if}
				</p>

				{#if !p.signingSet}
					<p class="mt-3 text-warn" data-signing>{SIGNING_NOT_SET_TEXT}</p>
				{:else}
					<fieldset class="mt-3">
						<legend class="text-13 font-medium text-text">Next version</legend>
						{#each kindsOf(p) as k (k)}
							{@const v = k === "file" ? (p.proposals.file ?? p.proposals.patch) : p.proposals[k]}
							{@const o = outcomeOf(p, v)}
							<label class="mt-1 flex flex-wrap items-center gap-2" data-choice={k}>
								<input
									type="radio"
									name="release-kind-{s}"
									value={k}
									checked={choiceOf(s) === k || (k === "patch" && choiceOf(s) === "file" && p.proposals.file === undefined)}
									onchange={() => {
										chosen[s] = k;
									}}
								/>
								<span class="text-text">{k === "file" ? `version file: ${v}` : `${k}: ${v}`}</span>
								<span class={o === "allowed" ? "text-ok" : "text-warn"} data-outcome>
									{o === null ? "No answer for this version." : o === "allowed" ? "Allowed" : releaseReasonText(o)}
								</span>
							</label>
						{/each}
					</fieldset>

					{@const c = cleanNotes(notes[s] ?? "")}
					<label class="mt-3 flex flex-col gap-1 text-13 text-text-2">
						Notes (plain text, added to the GitHub release)
						<textarea
							class="h-24 w-full rounded-md border border-border bg-raised px-3 py-2 text-13 text-text"
							value={notes[s] ?? ""}
							oninput={(e) => {
								const clean = e.currentTarget.value.replace(/\r/g, "");
								if (clean !== e.currentTarget.value) e.currentTarget.value = clean;
								notes[s] = clean;
							}}
						></textarea>
					</label>
					<p class="mt-1 text-xs {c.ok ? 'text-muted' : 'text-warn'}" data-notes-count>
						{c.count} / {NOTES_MAX}{#if !c.ok}{" "}{NOTES_REFUSED_TEXT}{/if}
					</p>

					<div class="mt-3 flex flex-wrap items-center gap-3">
						<button
							type="button"
							class={BUTTON_CLASS}
							disabled={off !== null}
							onclick={() => openConfirm(p)}
						>
							Release
						</button>
						{#if off !== null}
							<span class="text-xs text-muted" data-reason>{off}</span>
						{/if}
						{@render alphaControls()}
					</div>
				{/if}
				{#if !p.signingSet && pr !== null && pr.configured}
					<div class="mt-3 flex flex-wrap items-center gap-3">
						{@render alphaControls()}
					</div>
				{/if}

				{#if aa !== undefined && aa.phase === "panel"}
					<ReleaseConfirm
						service={aa.service}
						version={aa.version}
						commit={aa.commit}
						notes={null}
						kind="alpha"
						branch={aa.branch}
						existing={aa.existing}
						onconfirm={() => confirmAlpha(s)}
						oncancel={() => cancelAlpha(s)}
					/>
				{:else if aa !== undefined && aa.phase === "sending"}
					<p class="mt-2 text-xs text-2" data-alpha-attempt>Alpha of {aa.version}: sending…</p>
				{:else if aa !== undefined && aa.phase === "no_answer"}
					<p class="mt-2 text-xs text-warn" role="alert" data-alpha-attempt>{aa.note}</p>
					<div class="mt-1 flex gap-2">
						<button type="button" class={BUTTON_CLASS} onclick={() => tryAgainAlpha(s)}>Try again</button>
						<button type="button" class={BUTTON_CLASS} onclick={() => dismissAlpha(s)}>Dismiss</button>
					</div>
				{:else if aa !== undefined && aa.phase === "ended"}
					<p class="mt-2 text-xs text-warn" role="alert" data-alpha-attempt>{aa.note}</p>
				{:else if aa !== undefined && aa.phase === "started" && pr?.latestRequest?.requestId !== aa.requestId}
					{@const rl = aa.runId !== null ? runLink(aa.repo, aa.runId) : null}
					<p class="mt-2 text-xs text-2" data-alpha-attempt>
						{ALPHA_STARTED_TEXT}
						{#if rl !== null}
							<a class="text-text underline" href={rl} target="_blank" rel="noopener noreferrer">Open the run</a>
						{/if}
					</p>
				{/if}

				{#if pr !== null && pr.latestRequest !== null}
					{@const lr = pr.latestRequest}
					{@const runHref = lr.runId !== null && lr.state !== "published" ? runLink(p.repo, lr.runId) : null}
					{@const relHref = lr.state === "published" && lr.tag !== null ? alphaTagLink(p.repo, lr.tag) : null}
					<p class="mt-2 text-xs {lr.state === 'published' ? 'text-ok' : lr.state === 'failed' || lr.state === 'lost' || lr.state === 'refused' || lr.state === 'not_published' ? 'text-warn' : 'text-2'}" data-alpha-request>
						{lr.tag ?? `Alpha of ${lr.version}`}:
						{lr.state === "published" && lr.republished ? PUBLISHED_AGAIN_TEXT : prereleaseStateText(lr.state)}
						{#if runHref !== null}
							<a class="text-text underline" href={runHref} target="_blank" rel="noopener noreferrer">Open the run</a>
						{/if}
						{#if relHref !== null}
							<a class="text-text underline" href={relHref} target="_blank" rel="noopener noreferrer">View release on GitHub</a>
						{/if}
					</p>
					{#if lr.runCommit !== null && lr.runCommit !== lr.commit}
						<p class="mt-1 text-xs text-warn" data-alpha-built-other>{builtOtherText(pr.branch, lr.runCommit)}</p>
					{/if}
				{/if}
				{#if pr !== null && alphaGaveUp[s]}
					<p class="mt-1 text-xs text-warn" data-alpha-waiting>{ALPHA_WAITING_TEXT}</p>
				{/if}

				{#if p.bump !== null}
					{@const b = p.bump}
					{@const boff = bumpBlocked(p, b)}
					{@const bl = b.latest}
					<h3 class="mt-3 text-13 font-medium text-text">Version bump</h3>
					<div class="mt-1 flex flex-wrap items-center gap-3">
						<button
							type="button"
							class={BUTTON_CLASS}
							disabled={boff !== null}
							onclick={() => openBump(p)}
						>
							Prepare next version
						</button>
						{#if boff !== null}
							<span class="text-xs text-muted" data-bump-reason>{boff}</span>
						{/if}
					</div>
					{#if ba !== undefined && ba.phase === "choose"}
						<div class="mt-2 flex flex-wrap items-center gap-2" data-bump-offers>
							{#each KINDS as k (k)}
								<button type="button" class={BUTTON_CLASS} data-offer={k} onclick={() => chooseBump(s, b.offers[k as "patch" | "minor" | "major"])}>
									{k}: {b.offers[k as "patch" | "minor" | "major"]}
								</button>
							{/each}
							<button type="button" class={BUTTON_CLASS} onclick={() => cancelBump(s)}>Cancel</button>
						</div>
					{:else if ba !== undefined && ba.phase === "panel"}
						<ReleaseConfirm
							service={ba.service}
							version={ba.version}
							commit={ba.commit}
							notes={null}
							kind="bump"
							branch={ba.branch}
							onconfirm={() => confirmBump(s)}
							oncancel={() => cancelBump(s)}
						/>
					{:else if ba !== undefined && ba.phase === "sending"}
						<p class="mt-2 text-xs text-2" data-bump-attempt>Bump to {ba.version}: sending…</p>
					{:else if ba !== undefined && ba.phase === "no_answer"}
						<p class="mt-2 text-xs text-warn" role="alert" data-bump-attempt>{ba.note}</p>
						<div class="mt-1 flex gap-2">
							<button type="button" class={BUTTON_CLASS} onclick={() => tryAgainBump(s)}>Try again</button>
							<button type="button" class={BUTTON_CLASS} onclick={() => dismissBump(s)}>Dismiss</button>
						</div>
					{:else if ba !== undefined && ba.phase === "ended"}
						{@const nl = ba.noteLink !== null ? pullLink(ba.repo, ba.noteLink) : null}
						<p class="mt-2 text-xs text-warn" role="alert" data-bump-attempt>
							{ba.note}
							{#if nl !== null}
								<a class="text-text underline" href={nl} target="_blank" rel="noopener noreferrer">Open the pull request</a>
							{/if}
						</p>
						{#if ba.noteBranchLeft !== null}
							<p class="mt-1 text-xs text-warn" data-bump-attempt-branch-left>{ba.noteBranchLeft}</p>
						{/if}
					{:else if ba !== undefined && ba.phase === "opened" && bumpPending(s)}
						{@const ol = pullLink(ba.repo, ba.prNumber)}
						<p class="mt-2 text-xs text-ok" data-bump-attempt>
							{ba.prNumber !== null ? `Pull request #${ba.prNumber} opened.` : BUMP_OPENED_TEXT}
							{#if ol !== null}
								<a class="text-text underline" href={ol} target="_blank" rel="noopener noreferrer">Open the pull request</a>
							{/if}
						</p>
					{/if}
					{#if bl !== null}
						{@const bll = pullLink(p.repo, bl.prNumber)}
						<p class="mt-2 text-xs {bl.state === 'merged' ? 'text-ok' : bl.state === 'failed' || bl.state === 'lost' || bl.state === 'closed' ? 'text-warn' : 'text-2'}" data-bump-latest>
							Bump to {bl.version}: {bumpStateText(bl.state)}
							{#if bll !== null}
								<a class="text-text underline" href={bll} target="_blank" rel="noopener noreferrer">Open the pull request</a>
							{/if}
						</p>
						{#if bl.state === "open" && bl.checks !== null}
							<p class="mt-1 text-xs {bl.checks === 'failing' ? 'text-warn' : bl.checks === 'passing' ? 'text-ok' : 'text-2'}" data-bump-checks>{BUMP_CHECKS_TEXT.get(bl.checks) ?? bl.checks}</p>
						{/if}
						{#if bl.headChanged}
							<p class="mt-1 text-xs text-warn" data-bump-head-changed>{HEAD_CHANGED_TEXT}</p>
						{/if}
						{#if bl.branchLeft && (bl.state === "failed" || bl.state === "lost")}
							<p class="mt-1 text-xs text-warn" data-bump-branch-left>{bumpBranchLeftText(bl.branch)}</p>
						{/if}
					{/if}
					{#if bumpGaveUp[s]}
						<p class="mt-1 text-xs text-warn" data-bump-waiting>{BUMP_WAITING_TEXT}</p>
					{/if}
				{/if}

				{#if a !== undefined && a.phase === "panel"}
					<ReleaseConfirm
						service={a.service}
						version={a.version}
						commit={a.commit}
						notes={a.notes}
						onconfirm={() => confirm(s)}
						oncancel={() => cancel(s)}
					/>
				{:else if a !== undefined && a.phase === "sending"}
					<p class="mt-2 text-xs text-2" data-attempt>{a.version}: sending…</p>
				{:else if a !== undefined && a.phase === "no_answer"}
					<p class="mt-2 text-xs text-warn" role="alert" data-attempt>{a.note}</p>
					<div class="mt-1 flex gap-2">
						<button type="button" class={BUTTON_CLASS} onclick={() => tryAgain(s)}>Try again</button>
						<button type="button" class={BUTTON_CLASS} onclick={() => dismiss(s)}>Dismiss</button>
					</div>
				{:else if a !== undefined && a.phase === "ended"}
					<p class="mt-2 text-xs text-warn" role="alert" data-attempt>{a.note}</p>
				{:else if a !== undefined && a.phase === "tagged"}
					{@const al = a.tag !== null ? tagLink(a.repo, a.tag) : null}
					<p class="mt-2 text-xs text-ok" data-attempt>
						{a.tag}: tag created on GitHub
						{#if al !== null}
							<a class="text-text underline" href={al} target="_blank" rel="noopener noreferrer">View tag on GitHub</a>
						{/if}
					</p>
				{/if}

				{#if p.latestRequest !== null}
					{@const lr = p.latestRequest}
					{#if !(a?.phase === "tagged" && a.tag === lr.tag)}
						<p class="mt-2 text-xs {lr.state === 'tagged' ? 'text-ok' : lr.state === 'lost' || lr.state === 'refused' ? 'text-warn' : 'text-2'}" data-latest-request>
							{lr.tag}: {requestStateText(lr.state)}
							{#if lr.state === "tagged" && link !== null}
								<a class="text-text underline" href={link} target="_blank" rel="noopener noreferrer">View tag on GitHub</a>
							{/if}
						</p>
					{/if}
					<p class="mt-1 text-xs text-muted" data-notes-state>Notes: {notesStateText(lr.notesState)}</p>
					{#if gaveUp[s]}
						<p class="mt-1 text-xs text-warn" data-waiting>{WAITING_TEXT}</p>
					{/if}
				{/if}
			{/if}
		</div>
	{/each}

	{#if hiddenNames.length > 0}
		<p class="mt-4 text-xs text-muted" data-hidden>Not released from the panel: {hiddenNames.join(", ")}</p>
	{/if}
</section>
