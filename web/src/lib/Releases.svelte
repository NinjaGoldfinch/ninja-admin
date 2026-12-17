<script lang="ts">
import { type FetchLike, realFetch } from "./auth";
import { deployRows } from "./deploys";
import ReleaseConfirm from "./ReleaseConfirm.svelte";
import {
	getPreview,
	type PrereleaseBody,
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
	builtOtherText,
	cleanNotes,
	FOLLOWING,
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
	now?: () => Date;
} = $props();

// How many services are read at once.
const LOADS_AT_ONCE = 4;

// How many re-reads the follow makes before it asks for a Refresh.
const FOLLOW_MAX = 20;
// The alpha follow: 45 re-reads a minute apart is at least 45 minutes (the
// publish runs took 9 to 24).
const ALPHA_FOLLOW_MAX = 45;

type Kind = "patch" | "minor" | "major";
const KINDS: Kind[] = ["patch", "minor", "major"];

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
// True for the life of each read of a service's preview.
let checking = $state<Record<string, boolean>>({});
// When each service's last good read finished.
const readAt: Record<string, Date> = {};
let disposed = false;

const follows = new Map<string, number>();
const alphaFollows = new Map<string, number>();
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
	if (!stableLive) {
		follows.delete(service);
		gaveUp[service] = false;
	}
	if (!alphaLive) {
		alphaFollows.delete(service);
		alphaGaveUp[service] = false;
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
	if (!stableTick && !alphaTick) return;
	const ms = stableTick ? followMs : alphaFollowMs;
	timers.set(
		service,
		setTimeout(() => {
			timers.delete(service);
			if (disposed) return;
			if (stableTick) follows.set(service, (follows.get(service) ?? 0) + 1);
			if (alphaTick && ms >= alphaFollowMs) {
				alphaFollows.set(service, (alphaFollows.get(service) ?? 0) + 1);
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
		alphaAttempts[service]?.phase === "sending"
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

function outcomeOf(p: Preview, version: string): string | null {
	return p.results.find((x) => x.version === version)?.outcome ?? null;
}

// The reason the Release button is off, or null when it is on.
function blocked(p: Preview): string | null {
	const s = p.service;
	if (view.status !== "live") return NOT_LIVE_TEXT;
	const version = p.proposals[choiceOf(s)];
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
		version: p.proposals[choiceOf(p.service)],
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
						{#each KINDS as k (k)}
							{@const v = p.proposals[k]}
							{@const o = outcomeOf(p, v)}
							<label class="mt-1 flex flex-wrap items-center gap-2" data-choice={k}>
								<input
									type="radio"
									name="release-kind-{s}"
									value={k}
									checked={choiceOf(s) === k}
									onchange={() => {
										chosen[s] = k;
									}}
								/>
								<span class="text-text">{k}: {v}</span>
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
