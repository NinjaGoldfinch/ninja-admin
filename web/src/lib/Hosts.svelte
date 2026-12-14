<script lang="ts">
import { type HostRow, hostRows } from "./hosts";
import type { Stream, StreamState } from "./stream";

let { stream }: { stream: Stream } = $props();

let view = $state<StreamState>({ status: "connecting", items: new Map() });

$effect(() =>
	stream.subscribe((v) => {
		view = v;
	}),
);

const rows = $derived(hostRows(view.items));

const toneClass: Record<HostRow["tone"], string> = {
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
				: "No hosts yet."}
		</p>
	{/if}

	{#if rows.length > 0}
		<div class="mt-4 overflow-x-auto rounded-md border border-border">
			<table class="w-full text-left text-sm text-2">
				<thead class="text-xs text-muted">
					<tr>
						<th scope="col" class="px-3 py-2 font-medium">Host</th>
						<th scope="col" class="px-3 py-2 font-medium">State</th>
						<th scope="col" class="px-3 py-2 font-medium">Last heard</th>
						<th scope="col" class="px-3 py-2 font-medium">CPU</th>
						<th scope="col" class="px-3 py-2 font-medium">RAM</th>
						<th scope="col" class="px-3 py-2 font-medium">Disk</th>
						<th scope="col" class="px-3 py-2 font-medium">Alerts</th>
					</tr>
				</thead>
				<tbody>
					{#each rows as r (r.key)}
						<tr class="border-t border-border" data-host>
							<td class="px-3 py-2 text-text">{r.name}</td>
							<td class="px-3 py-2 {toneClass[r.tone]}">{r.stateText}</td>
							<td class="px-3 py-2">{r.lastHeard}</td>
							<td class="px-3 py-2">{r.cpu}</td>
							<td class="px-3 py-2">{r.ram}</td>
							<td class="px-3 py-2">
								{#each r.disks as d, i (i)}
									<div>{d}</div>
								{:else}
									—
								{/each}
							</td>
							<td class="px-3 py-2">{r.alerts}</td>
						</tr>
						{#each r.services as s, i (i)}
							<tr class="text-xs" data-service>
								<td class="py-1 pl-8 pr-3 text-muted">{s.name}</td>
								<td class="px-3 py-1 {toneClass[s.tone]}">{s.stateText}</td>
								<td class="px-3 py-1"></td>
								<td class="px-3 py-1">{s.cpu}</td>
								<td class="px-3 py-1">{s.ram}</td>
								<td class="px-3 py-1">{s.disk}</td>
								<td class="px-3 py-1"></td>
							</tr>
						{/each}
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</section>
