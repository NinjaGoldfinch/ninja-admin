<script lang="ts">
import { untrack } from "svelte";
import { type FetchLike, realFetch } from "./auth";
import {
	loadStorageTrend,
	parseSnapshot,
	STORAGE_TEXT,
	type StorageTrend,
	storageItem,
	storageView,
} from "./storage";
import type { Stream, StreamState } from "./stream";
import Trend from "./Trend.svelte";
import { hasPoints } from "./trend";

let {
	stream,
	fetcher = realFetch,
	onsignedout,
}: {
	stream: Stream;
	fetcher?: FetchLike;
	onsignedout: () => void;
} = $props();

let view = $state<StreamState>({ status: "connecting", items: new Map() });
let trend = $state.raw<StorageTrend | null>(null);
let trendFailed = $state(false);

$effect(() =>
	stream.subscribe((v) => {
		view = v;
	}),
);

const item = $derived(storageItem(view.items));
const startMs = $derived(parseSnapshot(item?.body)?.start_ms ?? null);
const data = $derived(storageView(item, trend));

let generation = 0;
let disposed = false;

// The trend is read on open and again when the snapshot's hour changes.
async function refresh() {
	const gen = ++generation;
	const r = await loadStorageTrend(fetcher);
	if (disposed) return;
	if (r.kind === "signed_out") {
		onsignedout();
		return;
	}
	if (gen !== generation) return;
	if (r.kind === "ok") {
		trend = r.trend;
		trendFailed = false;
	} else {
		trendFailed = true;
	}
}

$effect(() => {
	disposed = false;
	void startMs;
	untrack(() => void refresh());
	return () => {
		disposed = true;
	};
});
</script>

<section class="mt-4">
	{#if view.status === "closed"}
		<p class="text-sm text-warn">{STORAGE_TEXT.closed}</p>
	{:else if data.rows.length === 0}
		<p class="text-sm text-muted">
			{view.status === "connecting" && view.items.size === 0
				? STORAGE_TEXT.connecting
				: STORAGE_TEXT.empty}
		</p>
	{/if}

	{#if data.caption !== null}
		<p class="mt-2 text-xs {data.stale ? 'text-warn' : 'text-muted'}" data-caption>
			{data.caption}{data.stale ? " (stale)" : ""}
		</p>
	{/if}
	{#if trendFailed}
		<p role="alert" class="mt-2 text-xs text-warn">{STORAGE_TEXT.trendFailed}</p>
	{/if}

	{#if data.rows.length > 0}
		<div class="mt-4 overflow-x-auto rounded-md border border-border">
			<table class="w-full text-left text-sm text-2">
				<thead class="text-xs text-muted">
					<tr>
						<th scope="col" class="px-3 py-2 font-medium">Bucket</th>
						<th scope="col" class="px-3 py-2 font-medium">Size</th>
						<th scope="col" class="px-3 py-2 font-medium">Size, 30 days</th>
						<th scope="col" class="px-3 py-2 font-medium">Objects</th>
						<th scope="col" class="px-3 py-2 font-medium">Operations</th>
						<th scope="col" class="px-3 py-2 font-medium">Requests, 48 hours</th>
						<th scope="col" class="px-3 py-2 font-medium">Egress (at least)</th>
					</tr>
				</thead>
				<tbody>
					{#each data.rows as r (r.bucket)}
						<tr class="border-t border-border" data-bucket>
							<td class="px-3 py-2 text-text wrap-anywhere">{r.bucket}</td>
							<td class="px-3 py-2">{r.size}</td>
							<td class="px-3 py-2">
								{#if hasPoints(r.sizeLine)}
									<Trend values={r.sizeLine} label="size, 30 days" />
								{:else}
									<span class="text-xs text-muted">{STORAGE_TEXT.noTrend}</span>
								{/if}
							</td>
							<td class="px-3 py-2">{r.objects}</td>
							<td class="px-3 py-2">{r.operations}</td>
							<td class="px-3 py-2">
								{#if hasPoints(r.operationsLine)}
									<Trend values={r.operationsLine} label="requests, 48 hours" />
								{:else}
									<span class="text-xs text-muted">{STORAGE_TEXT.noTrend}</span>
								{/if}
							</td>
							<td class="px-3 py-2">{r.egress}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		{#if data.truncated}
			<p class="mt-3 text-xs text-muted">{STORAGE_TEXT.truncated}</p>
		{/if}
	{/if}
</section>
