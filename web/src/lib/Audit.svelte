<script lang="ts">
import { untrack } from "svelte";
import {
	AUDIT_TEXT,
	type AuditItem,
	appendPage,
	auditRow,
	type LoadResult,
	loadAuditPage,
} from "./audit";
import { type FetchLike, realFetch } from "./auth";
import { BUTTON_CLASS } from "./signin";

let {
	fetcher = realFetch,
	onsignedout,
}: { fetcher?: FetchLike; onsignedout: () => void } = $props();

let items = $state.raw<AuditItem[]>([]);
let nextBefore = $state<number | null>(null);
let phase = $state<"loading" | "ready" | "failed">("loading");
let more = $state<"idle" | "loading" | "failed">("idle");

let generation = 0;
let disposed = false;

const rows = $derived(items.map(auditRow));

const toneClass = { ok: "text-ok", warn: "text-warn", loss: "text-loss" };

// True when the answer still belongs to this screen and this request.
// A 401 always leads to sign-in, whichever request it answers.
function current(gen: number, r: LoadResult): boolean {
	if (disposed) return false;
	if (r.kind === "signed_out") {
		onsignedout();
		return false;
	}
	return gen === generation;
}

async function refresh() {
	const gen = ++generation;
	phase = "loading";
	// A running older request keeps `more` at "loading" until it settles. The
	// read is untracked: refresh runs inside an effect, which must not rerun
	// whenever `more` changes.
	if (untrack(() => more) === "failed") more = "idle";
	const r = await loadAuditPage(fetcher);
	if (!current(gen, r)) return;
	if (r.kind === "ok") {
		items = r.page.items;
		nextBefore = r.page.next_before;
		phase = "ready";
	} else {
		phase = "failed";
	}
}

async function older() {
	if (nextBefore === null || more === "loading" || phase !== "ready") return;
	const gen = generation;
	more = "loading";
	const r = await loadAuditPage(fetcher, nextBefore);
	if (!current(gen, r)) {
		if (!disposed && gen !== generation) more = "idle";
		return;
	}
	if (r.kind === "ok") {
		items = appendPage(items, r.page);
		nextBefore = r.page.next_before;
		more = "idle";
	} else {
		more = "failed";
	}
}

$effect(() => {
	disposed = false;
	void refresh();
	return () => {
		disposed = true;
	};
});
</script>

<section class="mt-4">
	<div>
		<button
			type="button"
			class={BUTTON_CLASS}
			disabled={phase === "loading"}
			onclick={refresh}
		>
			Refresh
		</button>
	</div>

	{#if phase === "loading"}
		<p class="mt-4 text-sm text-muted">{AUDIT_TEXT.loading}</p>
	{:else if phase === "failed"}
		<p role="alert" class="mt-4 text-sm text-warn">{AUDIT_TEXT.failed}</p>
	{:else if rows.length === 0}
		<p class="mt-4 text-sm text-muted">{AUDIT_TEXT.empty}</p>
	{:else}
		<div class="mt-4 overflow-x-auto rounded-md border border-border">
			<table class="w-full text-left text-sm text-2">
				<thead class="text-xs text-muted">
					<tr>
						<th scope="col" class="px-3 py-2 font-medium">Time (local)</th>
						<th scope="col" class="px-3 py-2 font-medium">Who</th>
						<th scope="col" class="px-3 py-2 font-medium">Action</th>
						<th scope="col" class="px-3 py-2 font-medium">Outcome</th>
						<th scope="col" class="px-3 py-2 font-medium">Reason</th>
						<th scope="col" class="px-3 py-2 font-medium">Status</th>
						<th scope="col" class="px-3 py-2 font-medium">Summary</th>
					</tr>
				</thead>
				<tbody>
					{#each rows as r (r.key)}
						<tr class="border-t border-border" data-audit>
							<td class="whitespace-nowrap px-3 py-2">{r.time}</td>
							<td class="px-3 py-2">{r.who}</td>
							<td class="px-3 py-2">
								<div class="text-text">{r.action}</div>
								<div class="text-xs text-muted">{r.route}</div>
							</td>
							<td class="px-3 py-2 {toneClass[r.tone]}">{r.outcome}</td>
							<td class="max-w-xs break-words px-3 py-2">{r.reason}</td>
							<td class="px-3 py-2">{r.status}</td>
							<td class="max-w-md px-3 py-2 wrap-anywhere">{r.summary}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		{#if more === "failed"}
			<p role="alert" class="mt-3 text-sm text-warn">{AUDIT_TEXT.failed}</p>
		{/if}
		{#if nextBefore !== null}
			<div class="mt-4">
				<button
					type="button"
					class={BUTTON_CLASS}
					disabled={more === "loading"}
					onclick={older}
				>
					Load older
				</button>
			</div>
		{/if}
	{/if}
</section>
