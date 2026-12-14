<script lang="ts">
import { type CiState, repoRows } from "./repos";
import type { Stream, StreamState } from "./stream";

let { stream }: { stream: Stream } = $props();

let view = $state<StreamState>({ status: "connecting", items: new Map() });
let showArchived = $state(false);

$effect(() =>
	stream.subscribe((v) => {
		view = v;
	}),
);

const result = $derived(repoRows(view.items, { showArchived }));

const ciClass: Record<CiState, string> = {
	passing: "text-ok",
	failing: "text-loss",
	pending: "text-warn",
	none: "text-muted",
	unknown: "text-muted",
};

const dash = (v: string | number | null) => (v === null ? "—" : String(v));
</script>

<section class="mt-4">
	<label class="flex items-center gap-2 text-sm text-2" for="show-archived">
		<input id="show-archived" type="checkbox" bind:checked={showArchived} />
		Show archived
	</label>
	{#if result.hiddenArchived > 0}
		<p class="mt-1 text-xs text-muted">
			{result.hiddenArchived} archived {result.hiddenArchived === 1 ? "repository" : "repositories"} hidden.
		</p>
	{/if}

	{#if view.status === "closed"}
		<p class="mt-4 text-sm text-warn">The stream has closed. Reload the page to try again.</p>
	{:else if !result.listed}
		<p class="mt-4 text-sm text-muted">
			{view.status === "connecting" && view.items.size === 0
				? "Connecting to the hub…"
				: "No repositories yet."}
		</p>
	{/if}

	{#if result.listed}
		<div class="mt-4 overflow-x-auto rounded-md border border-border">
			<table class="w-full text-left text-sm text-2">
				<thead class="text-xs text-muted">
					<tr>
						<th scope="col" class="px-3 py-2 font-medium">Name</th>
						<th scope="col" class="px-3 py-2 font-medium">Visibility</th>
						<th scope="col" class="px-3 py-2 font-medium">Archived</th>
						<th scope="col" class="px-3 py-2 font-medium">CI</th>
						<th scope="col" class="px-3 py-2 font-medium">Pull requests</th>
						<th scope="col" class="px-3 py-2 font-medium">Release</th>
						<th scope="col" class="px-3 py-2 font-medium">Last push</th>
					</tr>
				</thead>
				<tbody>
					{#each result.rows as r (r.fullName)}
						<tr class="border-t border-border" title={r.fullName}>
							<td class="px-3 py-2 text-text">
								{r.name}
								{#if r.stale}<span class="ml-2 text-xs text-warn">stale</span>{/if}
							</td>
							<td class="px-3 py-2">{r.visibility}</td>
							<td class="px-3 py-2">{r.archived ? "yes" : "no"}</td>
							<td class="px-3 py-2 {ciClass[r.ci]}">{r.ci === "unknown" ? "—" : r.ci}</td>
							<td class="px-3 py-2">{dash(r.openPulls)}</td>
							<td class="px-3 py-2">{dash(r.release)}</td>
							<td class="px-3 py-2">{r.lastPush}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</section>
