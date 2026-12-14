<script lang="ts">
import { type DeployRow, deployRows } from "./deploys";
import type { Stream, StreamState } from "./stream";

let { stream }: { stream: Stream } = $props();

let view = $state<StreamState>({ status: "connecting", items: new Map() });

$effect(() =>
	stream.subscribe((v) => {
		view = v;
	}),
);

const rows = $derived(deployRows(view.items));

const toneClass: Record<DeployRow["marksTone"], string> = {
	ok: "text-ok",
	warn: "text-warn",
	loss: "text-loss",
	muted: "text-muted",
	plain: "",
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
						<tr class="border-t border-border">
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
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</section>
