<script lang="ts">
import { type FetchLike, realFetch } from "./auth";
import DeployConfirm from "./DeployConfirm.svelte";
import { type DeployBody, deployBody, postDeploy } from "./deployRequest";
import {
	breakGlassOffered,
	checkReason,
	type DeployRow,
	deployRows,
	LIVE_RUN_STATES,
	NONE,
	type Offer,
	REFUSAL_TEXT,
	ROLLBACK_NOTE,
	type RollbackVersion,
	type Run,
	reasonText,
	runKey,
	runLink,
	runsFor,
	runText,
} from "./deploys";
import { BUTTON_CLASS, type CredentialsLike } from "./signin";
import { STEP_UP_TEXT, withStepUp } from "./stepup";
import type { Stream, StreamState } from "./stream";

let {
	stream,
	fetcher = realFetch,
	credentials = navigator.credentials,
	onsignedout = () => {},
	newId = () => crypto.randomUUID(),
}: {
	stream: Stream;
	fetcher?: FetchLike;
	credentials?: CredentialsLike;
	onsignedout?: () => void;
	newId?: () => string;
} = $props();

// One attempt for each service and environment. It holds the version the
// button or panel showed, and the body built once for that attempt: every send
// of the attempt uses the same body and the same request id.
type Attempt = {
	service: string;
	env: Offer["environment"];
	repo: string | null;
	version: string;
	breakGlass: boolean;
	// An earlier version chosen from the list. It is fixed when the panel opens.
	rollback: boolean;
	// The version live in that environment when the panel opened, if known.
	live: string | null;
	phase: "panel" | "sending" | "started" | "no_answer" | "ended";
	reason: string;
	requestId: string | null;
	body: DeployBody | null;
	runUrl: string | null;
	note: string | null;
};

const NO_ANSWER_TEXT =
	"No answer from the hub. The deploy may or may not have started. Try again sends the same request.";

let view = $state<StreamState>({ status: "connecting", items: new Map() });
let attempts = $state<Record<string, Attempt>>({});
// The version picked in each rollback select, by `runKey`. What the select
// shows and what the button opens both come from `chosenVersion`.
let picked = $state<Record<string, string>>({});
let disposed = false;

$effect(() => {
	disposed = false;
	const off = stream.subscribe((v) => {
		view = v;
	});
	return () => {
		disposed = true;
		off();
	};
});

const rows = $derived(deployRows(view.items));
const runs = $derived(runsFor(view.items));

// Once the stream shows the run of an attempt, the stream item wins and the
// attempt is over. An attempt still being sent waits for its answer.
$effect(() => {
	for (const [key, a] of Object.entries(attempts)) {
		if (
			a.requestId !== null &&
			a.phase !== "sending" &&
			a.phase !== "panel" &&
			runs.get(key)?.requestId === a.requestId
		) {
			delete attempts[key];
		}
	}
});

const toneClass: Record<DeployRow["marksTone"], string> = {
	ok: "text-ok",
	warn: "text-warn",
	loss: "text-loss",
	muted: "text-muted",
	plain: "",
};

function runTone(state: string): string {
	if (state === "live") return "text-ok";
	if (state === "failed" || state === "rolled_back" || state === "lost") {
		return "text-loss";
	}
	if (state === "refused") return "text-warn";
	return "text-2";
}

// A request is open while its panel, its send or its retry is open, or while
// the stream has not yet shown its run.
function busy(key: string): boolean {
	const a = attempts[key];
	return a !== undefined && a.phase !== "ended";
}

function runLive(run: Run | undefined): boolean {
	return run !== undefined && LIVE_RUN_STATES.includes(run.state);
}

// The reason a button is off, or null when it is on. The hub's offer decides
// the rules; this only adds what the screen itself knows.
function blocked(r: DeployRow, o: Offer, ignoreRefusal = false): string | null {
	const key = runKey(r.service, o.environment);
	if (view.status !== "live") return "Waiting for the connection to the hub.";
	if (r.stale) return REFUSAL_TEXT.get("board_stale") ?? "board_stale";
	if (!ignoreRefusal && o.refusal !== null) return reasonText(o.refusal);
	if (o.version === null) return reasonText("version");
	return held(key);
}

// What holds an environment whatever is offered: an open attempt, or a run.
function held(key: string): string | null {
	if (busy(key)) return "A deploy request is open for this environment.";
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

function put(key: string, a: Attempt) {
	attempts[key] = a;
}

// The version is given, so a panel names exactly what it will send.
function begin(
	r: DeployRow,
	env: Offer["environment"],
	version: string,
	breakGlass: boolean,
	rollback: boolean,
): Attempt | null {
	const key = runKey(r.service, env);
	if (busy(key)) return null;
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
	if (blocked(r, o) !== null || o.version === null) return;
	const a = begin(r, o.environment, o.version, false, false);
	if (a === null) return;
	const key = runKey(r.service, o.environment);
	put(key, a);
	confirm(key);
}

function openPanel(r: DeployRow, o: Offer, breakGlass: boolean) {
	if (blocked(r, o, breakGlass) !== null || o.version === null) return;
	const a = begin(r, o.environment, o.version, breakGlass, false);
	if (a !== null) put(runKey(r.service, o.environment), a);
}

// Opens the confirm panel for the chosen earlier version, for staging too. It
// checks the same rules as the button shows, itself.
function openRollback(r: DeployRow, env: Offer["environment"]) {
	const v = chosenVersion(r, env);
	if (v === null || rollbackBlocked(r, env, v) !== null) return;
	const a = begin(r, env, v.version, false, true);
	if (a !== null) put(runKey(r.service, env), a);
}

function setReason(key: string, v: string) {
	const a = attempts[key];
	if (a?.phase === "panel") a.reason = v;
}

function cancel(key: string) {
	if (attempts[key]?.phase === "panel") delete attempts[key];
}

// Makes the one request id and body of this attempt, and sends. A second call
// while the attempt is open does nothing.
function confirm(key: string) {
	const a = attempts[key];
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
	void send(key, id);
}

function end(key: string, note: string) {
	const a = attempts[key];
	if (a === undefined) return;
	a.phase = "ended";
	a.body = null;
	a.reason = "";
	a.note = note;
}

async function send(key: string, id: string) {
	const mine = () => !disposed && attempts[key]?.requestId === id;
	const body = attempts[key]?.body;
	if (!body) return;
	const out = await withStepUp(
		() => postDeploy(body, fetcher),
		(r) => r.kind === "step_up",
		credentials,
		fetcher,
		mine,
	);
	if (!mine()) return;
	const a = attempts[key];
	if (a === undefined) return;
	if (out.kind === "problem") {
		if (out.problem === "signed_out") {
			onsignedout();
			return;
		}
		end(key, STEP_UP_TEXT[out.problem]);
		return;
	}
	const r = out.result;
	if (r.kind === "signed_out") {
		onsignedout();
		return;
	}
	// The run of this very request is already on the stream: it wins.
	if (runs.get(key)?.requestId === id) {
		delete attempts[key];
		return;
	}
	if (r.kind === "started") {
		a.phase = "started";
		a.body = null;
		a.runUrl = r.runUrl;
	} else if (r.kind === "refused") {
		end(key, reasonText(r.error));
	} else if (r.kind === "no_answer") {
		a.phase = "no_answer";
		a.note = NO_ANSWER_TEXT;
	} else {
		end(key, STEP_UP_TEXT.still_needed);
	}
}

// Sends the same request again, with the same id and body.
function tryAgain(key: string) {
	const a = attempts[key];
	if (a === undefined || a.phase !== "no_answer" || a.requestId === null) {
		return;
	}
	a.phase = "sending";
	a.note = null;
	void send(key, a.requestId);
}

function dismiss(key: string) {
	const a = attempts[key];
	if (a?.phase === "no_answer" || a?.phase === "ended") delete attempts[key];
}

const label = (env: Offer["environment"]) =>
	env === "prod" ? "Deploy to production" : "Deploy to staging";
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

	{#if rows.length > 0}
		<div class="mt-4 overflow-x-auto rounded-md border border-border">
			<table class="w-full text-left text-sm text-2">
				<thead class="text-xs text-muted">
					<tr>
						<th scope="col" class="px-3 py-2 font-medium">Service</th>
						<th scope="col" class="px-3 py-2 font-medium">Latest release</th>
						<th scope="col" class="px-3 py-2 font-medium">Staging</th>
						<th scope="col" class="px-3 py-2 font-medium">Smoke</th>
						<th scope="col" class="px-3 py-2 font-medium">Production</th>
						<th scope="col" class="px-3 py-2 font-medium">In progress</th>
						<th scope="col" class="px-3 py-2 font-medium">Marks</th>
					</tr>
				</thead>
				<tbody>
					{#each rows as r (r.key)}
						<tr class="border-t border-border" data-deploy-row>
							<td class="px-3 py-2 text-text">{r.service}{#if r.stale}{" "}<span class="text-muted">(stale)</span>{/if}</td>
							<td class="px-3 py-2">{r.latest}</td>
							<td class="px-3 py-2">{r.staging}</td>
							<td class="px-3 py-2 {toneClass[r.smokeTone]}">{r.smoke}</td>
							<td class="px-3 py-2">{r.production}</td>
							<td class="px-3 py-2">
								{#each r.inProgress as run, i (i)}
									<div>{run}</div>
								{:else}
									—
								{/each}
							</td>
							<td class="px-3 py-2 {toneClass[r.marksTone]}">{r.marks}</td>
						</tr>
						{#if r.offers.length > 0}
							<tr data-deploy-offers>
								<td colspan="7" class="px-3 pb-3 pt-0">
									{#each r.offers as o (o.environment)}
										{@const key = runKey(r.service, o.environment)}
										{@const a = attempts[key]}
										{@const run = runs.get(key)}
										{@const off = blocked(r, o)}
										{@const superseded = a !== undefined && a.requestId !== null && run?.requestId === a.requestId}
										<div class="mt-2 max-w-3xl" data-offer={o.environment}>
											<div class="flex flex-wrap items-center gap-3">
												<button
													type="button"
													class={BUTTON_CLASS}
													disabled={off !== null}
													onclick={() =>
														o.environment === "prod"
															? openPanel(r, o, false)
															: deployStaging(r, o)}
												>
													{label(o.environment)}
												</button>
												<span class="text-text">{o.version ?? "no release"}</span>
												{#if off !== null}
													<span class="text-xs text-muted" data-reason>{off}</span>
												{/if}
												{#if breakGlassOffered(o, r.offers) && blocked(r, o, true) === null}
													<button
														type="button"
														class={BUTTON_CLASS}
														onclick={() => openPanel(r, o, true)}
													>
														Break-glass…
													</button>
												{/if}
											</div>
											{#if listed(r, o.environment).length > 0}
												{@const chosen = chosenVersion(r, o.environment)}
												{@const rbOff = rollbackBlocked(r, o.environment, chosen)}
												<div class="mt-2" data-rollback={o.environment}>
													<div class="flex flex-wrap items-center gap-3">
														<label class="flex items-center gap-2 text-13 text-text-2">
															Earlier version
															<select
																class="h-8 max-w-xs rounded-md border border-border bg-raised px-2 text-13 text-text"
																aria-label="Earlier version of {r.service} for {o.environment === 'prod' ? 'production' : 'staging'}"
																onchange={(e) => {
																	picked[key] = e.currentTarget.value;
																}}
															>
																{#each listed(r, o.environment) as v (v.version)}
																	<option
																		value={v.version}
																		selected={v.version === chosen?.version}
																		disabled={v.refusal !== null}
																	>
																		{v.version}{v.refusal !== null ? ` (${reasonText(v.refusal)})` : ""}
																	</option>
																{/each}
															</select>
														</label>
														<button
															type="button"
															class={BUTTON_CLASS}
															disabled={rbOff !== null}
															onclick={() => openRollback(r, o.environment)}
														>
															Deploy selected version
														</button>
														{#if rbOff !== null}
															<span class="text-xs text-muted" data-rollback-reason>{rbOff}</span>
														{/if}
													</div>
													<p class="mt-1 text-xs text-muted" data-rollback-note>{ROLLBACK_NOTE}</p>
												</div>
											{/if}
											{#if a !== undefined && a.phase === "panel"}
												<DeployConfirm
													service={a.service}
													version={a.version}
													breakGlass={a.breakGlass}
													environment={a.env}
													rollback={a.rollback}
													live={a.live}
													reason={a.reason}
													onreason={(v) => setReason(key, v)}
													onconfirm={() => confirm(key)}
													oncancel={() => cancel(key)}
												/>
											{:else if a !== undefined && !superseded && a.phase === "sending"}
												<p class="mt-1 text-xs text-2" data-attempt>{a.version}: sending…</p>
											{:else if a !== undefined && !superseded && a.phase === "started"}
												{@const link = runLink(a.runUrl, r.repo)}
												<p class="mt-1 text-xs text-2" data-attempt>
													{a.version}: {runText("queued")}
													{#if link !== null}
														<a
															class="text-text underline"
															href={link}
															target="_blank"
															rel="noopener noreferrer">View run on GitHub</a>
													{/if}
												</p>
											{:else if a !== undefined && !superseded && a.phase === "no_answer"}
												<p class="mt-1 text-xs text-warn" role="alert" data-attempt>{a.note}</p>
												<div class="mt-1 flex gap-2">
													<button type="button" class={BUTTON_CLASS} onclick={() => tryAgain(key)}>
														Try again
													</button>
													<button type="button" class={BUTTON_CLASS} onclick={() => dismiss(key)}>
														Dismiss
													</button>
												</div>
											{:else if a !== undefined && a.phase === "ended"}
												<p class="mt-1 text-xs text-warn" role="alert" data-attempt>{a.note}</p>
											{/if}
											{#if run !== undefined && !(a !== undefined && !superseded && (a.phase === "sending" || a.phase === "started" || a.phase === "no_answer"))}
												{@const link = runLink(run.runUrl, r.repo)}
												<p class="mt-1 text-xs {runTone(run.state)}" data-run>
													{run.version}: {runText(run.state)}{#if run.stale}{" "}(stale){/if}
													{#if link !== null}
														<a
															class="text-text underline"
															href={link}
															target="_blank"
															rel="noopener noreferrer">View run on GitHub</a>
													{/if}
												</p>
											{/if}
										</div>
									{/each}
								</td>
							</tr>
						{/if}
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</section>
