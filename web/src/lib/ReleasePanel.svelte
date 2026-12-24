<script lang="ts">
import { runLink as deployRunLink, reasonText } from "./deploys";
import ReleaseConfirm from "./ReleaseConfirm.svelte";
import { NOT_RELEASED_TEXT, type ReleaseCtl } from "./releaseDeploy";
import {
	ALPHA_WAITING_TEXT,
	alphaReasonText,
	alphaTagLink,
	BUMP_CHECKS_TEXT,
	BUMP_OPENED_TEXT,
	BUMP_WAITING_TEXT,
	builtOtherText,
	bumpBranchLeftText,
	bumpStateText,
	cleanNotes,
	deployButtonId,
	FOLLOW_RUN_TEXT,
	followText,
	HEAD_CHANGED_TEXT,
	KINDS,
	kindsOf,
	NOTES_MAX,
	NOTES_REFUSED_TEXT,
	notesStateText,
	PUBLISHED_AGAIN_TEXT,
	prereleaseStateText,
	pullLink,
	releaseReasonText,
	requestStateText,
	runLink,
	SIGNING_NOT_SET_TEXT,
	stableButtonText,
	tagLink,
	versionFor,
} from "./releases";
import { BUTTON_CLASS } from "./signin";

// The release panel of one service: what the Releases card showed, moved. It
// holds no state: every value comes through `ctl` and every change goes
// through a handler of the page, so a switch of service loses nothing.
let { service: s, ctl }: { service: string; ctl: ReleaseCtl } = $props();

const ALPHA_STARTED_TEXT = "Alpha requested. The page is following the run.";
const WAITING_TEXT = "Still waiting for GitHub. Press Refresh to look again.";

// Moves focus to the Deploy button of an environment in the Environments panel.
function focusDeploy(env: string) {
	const el = document.getElementById(deployButtonId(s, env));
	if (el === null) return;
	el.scrollIntoView?.({ block: "center" });
	el.focus();
}

function shortSha(sha: string): string {
	return sha.slice(0, 7);
}

const card = $derived(ctl.card(s));
const p = $derived(card?.preview ?? null);
const a = $derived(ctl.attempt(s));
const aa = $derived(ctl.alphaAttempt(s));
const ba = $derived(ctl.bumpAttempt(s));
</script>

{#if card?.status === "hidden"}
	<p class="mt-4 text-13 text-muted" data-not-released>{NOT_RELEASED_TEXT}</p>
{:else if card !== undefined}
	<div class="mt-4 max-w-3xl rounded-md border border-border p-4 text-sm text-2" data-release={s}>
		<div class="flex flex-wrap items-center gap-3">
			<h3 class="text-base font-medium text-text">Release</h3>
			<button
				type="button"
				class={BUTTON_CLASS}
				disabled={ctl.checking(s) || a?.phase === "sending"}
				onclick={() => ctl.refresh(s)}
			>
				Refresh
			</button>
			{#if ctl.checking(s) && p !== null}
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
			{@const off = ctl.blocked(p)}
			{@const pr = p.prerelease}
			{@const aoff = pr !== null && pr.configured ? ctl.alphaBlocked(p, pr) : null}
			{@const link = p.latestRequest ? tagLink(p.repo, p.latestRequest.tag) : null}
			<p class="mt-2" data-head>
				{p.repo}, branch {p.defaultBranch}, head <span class="text-text">{p.commit}</span>
			</p>
			<p class="mt-1" data-latest-stable>
				Stable: <span class="text-text">{p.latestStable ?? "No stable tag yet"}</span>
			</p>
			{#if p.follow !== null}
				{@const f = p.follow}
				<ul class="mt-1" data-follow={f.tag}>
					{#each f.stages as st (st.name)}
						{@const run = st.state === "failed" ? deployRunLink(st.runUrl, p.repo) : null}
						<li data-follow-stage={st.name} data-follow-state={st.state}>
							{#if st.name === "production" && st.state === "ready"}
								<button
									type="button"
									class="text-text underline underline-offset-2"
									data-follow-deploy
									onclick={() => focusDeploy("prod")}
								>
									{followText(st, f.tag)}
								</button>
							{:else}
								<span class={st.state === "failed" ? "text-loss" : "text-text"}>{followText(st, f.tag)}</span>{#if st.name === "production" && st.refusal !== null}
									<span class="text-xs text-muted" data-follow-refusal>({reasonText(st.refusal)})</span>
								{/if}
							{/if}
							{#if run !== null}
								<a class="ml-2 text-text underline underline-offset-2" href={run} target="_blank" rel="noopener noreferrer" data-follow-run>{FOLLOW_RUN_TEXT}</a>
							{/if}
						</li>
					{/each}
				</ul>
				{#if ctl.followGaveUp(s)}
					<p class="mt-1 text-xs text-warn" data-follow-waiting>{WAITING_TEXT}</p>
				{/if}
			{/if}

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

			<section data-part="stable" class="mt-4 border-t border-border-strong pt-4">
				<h3 class="text-base font-medium text-text">Stable release</h3>
				{#if !p.signingSet}
					<p class="mt-3 text-warn" data-signing>{SIGNING_NOT_SET_TEXT}</p>
				{:else}
					<fieldset class="mt-3">
						<legend class="text-13 font-medium text-text">Next version</legend>
						{#each kindsOf(p) as k (k)}
							{@const v = k === "file" ? (p.proposals.file ?? p.proposals.patch) : p.proposals[k]}
							{@const o = ctl.outcomeOf(p, v)}
							<label class="mt-1 flex flex-wrap items-center gap-2" data-choice={k}>
								<input
									type="radio"
									name="release-kind-{s}"
									value={k}
									checked={ctl.choiceOf(s) === k || (k === "patch" && ctl.choiceOf(s) === "file" && p.proposals.file === undefined)}
									onchange={() => {
										ctl.choose(s, k);
									}}
								/>
								<span class="text-text">{k === "file" ? `version file: ${v}` : `${k}: ${v}`}</span>
								<span class={o === "allowed" ? "text-ok" : "text-warn"} data-outcome>
									{o === null ? "No answer for this version." : o === "allowed" ? "Allowed" : releaseReasonText(o)}
								</span>
							</label>
						{/each}
					</fieldset>

					{@const c = cleanNotes(ctl.notes(s))}
					<label class="mt-3 flex flex-col gap-1 text-13 text-text-2">
						Notes (plain text, added to the GitHub release)
						<textarea
							class="h-24 w-full rounded-md border border-border bg-raised px-3 py-2 text-13 text-text"
							value={ctl.notes(s)}
							oninput={(e) => {
								const clean = e.currentTarget.value.replace(/\r/g, "");
								if (clean !== e.currentTarget.value) e.currentTarget.value = clean;
								ctl.setNotes(s, clean);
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
							onclick={() => ctl.openConfirm(p)}
						>
							{stableButtonText(versionFor(p, ctl.choiceOf(s)))}
						</button>
						{#if off !== null}
							<span class="text-xs text-muted" data-reason>{off}</span>
						{/if}
					</div>
				{/if}
				{#if a !== undefined && a.phase === "panel"}
					<ReleaseConfirm
						service={a.service}
						version={a.version}
						commit={a.commit}
						notes={a.notes}
						alphas={pr !== null && pr.configured}
						onconfirm={() => ctl.confirm(s)}
						oncancel={() => ctl.cancel(s)}
					/>
				{:else if a !== undefined && a.phase === "sending"}
					<p class="mt-2 text-xs text-2" data-attempt>{a.version}: sending…</p>
				{:else if a !== undefined && a.phase === "no_answer"}
					<p class="mt-2 text-xs text-warn" role="alert" data-attempt>{a.note}</p>
					<div class="mt-1 flex gap-2">
						<button type="button" class={BUTTON_CLASS} onclick={() => ctl.tryAgain(s)}>Try again</button>
						<button type="button" class={BUTTON_CLASS} onclick={() => ctl.dismiss(s)}>Dismiss</button>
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
					{#if ctl.gaveUp(s)}
						<p class="mt-1 text-xs text-warn" data-waiting>{WAITING_TEXT}</p>
					{/if}
				{/if}
			</section>

			<section data-part="alpha" class="mt-4 border-t border-border-strong pt-4">
				<h3 class="text-base font-medium text-text">Alpha build</h3>
				<p class="mt-2" data-alpha>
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

				{#if pr !== null && pr.configured}
					<div class="mt-3 flex flex-wrap items-center gap-3">
						<button
							type="button"
							class={BUTTON_CLASS}
							disabled={aoff !== null}
							onclick={() => ctl.openAlpha(p)}
						>
							Publish alpha
						</button>
						{#if aoff !== null}
							<span class="text-xs text-muted" data-alpha-reason>{aoff}</span>
						{/if}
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
						onconfirm={() => ctl.confirmAlpha(s)}
						oncancel={() => ctl.cancelAlpha(s)}
					/>
				{:else if aa !== undefined && aa.phase === "sending"}
					<p class="mt-2 text-xs text-2" data-alpha-attempt>Alpha of {aa.version}: sending…</p>
				{:else if aa !== undefined && aa.phase === "no_answer"}
					<p class="mt-2 text-xs text-warn" role="alert" data-alpha-attempt>{aa.note}</p>
					<div class="mt-1 flex gap-2">
						<button type="button" class={BUTTON_CLASS} onclick={() => ctl.tryAgainAlpha(s)}>Try again</button>
						<button type="button" class={BUTTON_CLASS} onclick={() => ctl.dismissAlpha(s)}>Dismiss</button>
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
				{#if pr !== null && ctl.alphaGaveUp(s)}
					<p class="mt-1 text-xs text-warn" data-alpha-waiting>{ALPHA_WAITING_TEXT}</p>
				{/if}
			</section>

			{#if p.bump !== null}
				{@const b = p.bump}
				{@const boff = ctl.bumpBlocked(p, b)}
				{@const bl = b.latest}
				<section data-part="bump" class="mt-4 border-t border-border-strong pt-4">
					<h3 class="text-base font-medium text-text">Version bump</h3>
					<div class="mt-3 flex flex-wrap items-center gap-3">
						<button
							type="button"
							class={BUTTON_CLASS}
							disabled={boff !== null}
							onclick={() => ctl.openBump(p)}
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
								<button type="button" class={BUTTON_CLASS} data-offer={k} onclick={() => ctl.chooseBump(s, b.offers[k as "patch" | "minor" | "major"])}>
									{k}: {b.offers[k as "patch" | "minor" | "major"]}
								</button>
							{/each}
							<button type="button" class={BUTTON_CLASS} onclick={() => ctl.cancelBump(s)}>Cancel</button>
						</div>
					{:else if ba !== undefined && ba.phase === "panel"}
						<ReleaseConfirm
							service={ba.service}
							version={ba.version}
							commit={ba.commit}
							notes={null}
							kind="bump"
							branch={ba.branch}
							onconfirm={() => ctl.confirmBump(s)}
							oncancel={() => ctl.cancelBump(s)}
						/>
					{:else if ba !== undefined && ba.phase === "sending"}
						<p class="mt-2 text-xs text-2" data-bump-attempt>Bump to {ba.version}: sending…</p>
					{:else if ba !== undefined && ba.phase === "no_answer"}
						<p class="mt-2 text-xs text-warn" role="alert" data-bump-attempt>{ba.note}</p>
						<div class="mt-1 flex gap-2">
							<button type="button" class={BUTTON_CLASS} onclick={() => ctl.tryAgainBump(s)}>Try again</button>
							<button type="button" class={BUTTON_CLASS} onclick={() => ctl.dismissBump(s)}>Dismiss</button>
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
					{:else if ba !== undefined && ba.phase === "opened" && ctl.bumpPending(s)}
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
					{#if ctl.bumpGaveUp(s)}
						<p class="mt-1 text-xs text-warn" data-bump-waiting>{BUMP_WAITING_TEXT}</p>
					{/if}
				</section>
			{/if}
		{/if}
	</div>
{/if}
