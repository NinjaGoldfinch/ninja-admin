<script lang="ts">
import { type ServiceRow, serviceRows } from "./services";
import type { Stream, StreamState } from "./stream";

let { stream }: { stream: Stream } = $props();

let view = $state<StreamState>({ status: "connecting", items: new Map() });

$effect(() =>
	stream.subscribe((v) => {
		view = v;
	}),
);

const rows = $derived(serviceRows(view.items));

const toneClass: Record<ServiceRow["tone"], string> = {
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
						<th scope="col" class="px-3 py-2 font-medium">State</th>
						<th scope="col" class="px-3 py-2 font-medium">Version</th>
						<th scope="col" class="px-3 py-2 font-medium">Last seen</th>
					</tr>
				</thead>
				<tbody>
					{#each rows as r (r.key)}
						<tr class="border-t border-border">
							<td class="px-3 py-2 text-text">{r.name}</td>
							<td class="px-3 py-2 {toneClass[r.tone]}">{r.stateText}</td>
							<td class="px-3 py-2">{r.version ?? "—"}</td>
							<td class="px-3 py-2">{r.lastSeen}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</section>
