<script lang="ts">
import DeployConfirm from "./DeployConfirm.svelte";
import {
	breakGlassOffered,
	type DeployRow,
	NONE,
	type Offer,
	ROLLBACK_NOTE,
	reasonText,
	runKey,
	runLink,
	runText,
} from "./deploys";
import { type EnvCtl, NO_ENVIRONMENTS_TEXT } from "./releaseDeploy";
import { deployButtonId } from "./releases";
import { BUTTON_CLASS } from "./signin";

// The environments of one service: what the Deploys row showed, moved. It
// holds no state: every value comes through `ctl` and every change goes
// through a handler of the page, so a switch of service loses nothing.
let { row: r, ctl }: { row: DeployRow; ctl: EnvCtl } = $props();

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

const label = (env: Offer["environment"]) =>
	env === "prod" ? "Deploy to production" : "Deploy to staging";
</script>

<div class="mt-4 max-w-3xl rounded-md border border-border p-4 text-sm text-2" data-environments={r.service}>
	<h3 class="text-base font-medium text-text">Environments</h3>
	<p class="mt-2" data-env-latest>
		Latest release: <span class="text-text">{r.latest}</span>
	</p>
	<p class="mt-1" data-env-progress>
		In progress:
		{#each r.inProgress as run, i (i)}
			<span class="text-text">{run}</span>{#if i < r.inProgress.length - 1},{" "}{/if}
		{:else}
			{NONE}
		{/each}
	</p>
	<p class="mt-1 {toneClass[r.marksTone]}" data-env-marks>Marks: {r.marks}</p>
	{#if r.offers.length === 0}
		<p class="mt-2 text-muted" data-no-environments>{NO_ENVIRONMENTS_TEXT}</p>
	{/if}
	{#each r.offers as o (o.environment)}
		{@const key = runKey(r.service, o.environment)}
		{@const a = ctl.attempt(key)}
		{@const run = ctl.run(key)}
		{@const off = ctl.blocked(r, o)}
		{@const superseded = a !== undefined && a.requestId !== null && run?.requestId === a.requestId}
		<div class="mt-3 max-w-3xl" data-offer={o.environment}>
			<p class="text-13 text-2" data-live>
				{o.environment === "prod" ? "Production" : "Staging"} is on
				<span class="text-text">{o.environment === "prod" ? r.production : r.staging}</span>{#if o.environment === "staging"}, smoke <span class={toneClass[r.smokeTone]}>{r.smoke}</span>{/if}
			</p>
			<div class="flex flex-wrap items-center gap-3">
				<button
					id={deployButtonId(r.service, o.environment)}
					type="button"
					class={BUTTON_CLASS}
					disabled={off !== null}
					onclick={() =>
						o.environment === "prod"
							? ctl.openPanel(r, o, false)
							: ctl.deployStaging(r, o)}
				>
					{label(o.environment)}
				</button>
				<span class="text-text">{o.version ?? "no release"}</span>
				{#if off !== null}
					<span class="text-xs text-muted" data-reason>{off}</span>
				{/if}
				{#if breakGlassOffered(o, r.offers) && ctl.blocked(r, o, true) === null}
					<button
						type="button"
						class={BUTTON_CLASS}
						onclick={() => ctl.openPanel(r, o, true)}
					>
						Break-glass…
					</button>
				{/if}
			</div>
			{#if ctl.listed(r, o.environment).length > 0}
				{@const chosen = ctl.chosenVersion(r, o.environment)}
				{@const rbOff = ctl.rollbackBlocked(r, o.environment, chosen)}
				<div class="mt-2" data-rollback={o.environment}>
					<div class="flex flex-wrap items-center gap-3">
						<label class="flex items-center gap-2 text-13 text-text-2">
							Earlier version
							<select
								class="h-8 max-w-xs rounded-md border border-border bg-raised px-2 text-13 text-text"
								aria-label="Earlier version of {r.service} for {o.environment === 'prod' ? 'production' : 'staging'}"
								onchange={(e) => {
									ctl.pick(key, e.currentTarget.value);
								}}
							>
								{#each ctl.listed(r, o.environment) as v (v.version)}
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
							onclick={() => ctl.openRollback(r, o.environment)}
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
					onreason={(v) => ctl.setReason(key, v)}
					onconfirm={() => ctl.confirm(key)}
					oncancel={() => ctl.cancel(key)}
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
					<button type="button" class={BUTTON_CLASS} onclick={() => ctl.tryAgain(key)}>
						Try again
					</button>
					<button type="button" class={BUTTON_CLASS} onclick={() => ctl.dismiss(key)}>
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
</div>
