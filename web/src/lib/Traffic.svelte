<script lang="ts">
import { untrack } from "svelte";
import { type FetchLike, realFetch } from "./auth";
import type { Stream, StreamState } from "./stream";
import Trend from "./Trend.svelte";
import {
	loadTrafficTrend,
	parseSnapshot,
	TRAFFIC_TEXT,
	type TrafficTrend,
	trafficItem,
	trafficView,
} from "./traffic";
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
let trend = $state.raw<TrafficTrend | null>(null);
let trendFailed = $state(false);

$effect(() =>
	stream.subscribe((v) => {
		view = v;
	}),
);

const item = $derived(trafficItem(view.items));
const startMs = $derived(parseSnapshot(item?.body)?.start_ms ?? null);
const data = $derived(trafficView(item, trend));

let generation = 0;
let disposed = false;

// The trend is read on open and again when the snapshot's hour changes.
async function refresh() {
	const gen = ++generation;
	const r = await loadTrafficTrend(fetcher);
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
		<p class="text-sm text-warn">{TRAFFIC_TEXT.closed}</p>
	{:else if data.rows.length === 0}
		<p class="text-sm text-muted">
			{view.status === "connecting" && view.items.size === 0
				? TRAFFIC_TEXT.connecting
				: TRAFFIC_TEXT.empty}
		</p>
	{/if}

	{#if data.caption !== null}
		<p class="mt-2 text-xs {data.stale ? 'text-warn' : 'text-muted'}" data-caption>
			{data.caption}{data.stale ? " (stale)" : ""}
		</p>
	{/if}
	{#if trendFailed}
		<p role="alert" class="mt-2 text-xs text-warn">{TRAFFIC_TEXT.trendFailed}</p>
	{/if}

	{#if data.rows.length > 0}
		<div class="mt-4 overflow-x-auto rounded-md border border-border">
			<table class="w-full text-left text-sm text-2">
				<thead class="text-xs text-muted">
					<tr>
						<th scope="col" class="px-3 py-2 font-medium">Zone</th>
						<th scope="col" class="px-3 py-2 font-medium">Requests</th>
						<th scope="col" class="px-3 py-2 font-medium">Per hour, 48 hours</th>
						<th scope="col" class="px-3 py-2 font-medium">Per day, 30 days</th>
						<th scope="col" class="px-3 py-2 font-medium">Bytes</th>
						<th scope="col" class="px-3 py-2 font-medium">Status classes</th>
					</tr>
				</thead>
				<tbody>
					{#each data.rows as r (r.zone)}
						<tr class="border-t border-border" data-zone>
							<td class="px-3 py-2 text-text" title={r.zone}>{r.name}</td>
							<td class="px-3 py-2">{r.requests}</td>
							<td class="px-3 py-2">
								{#if hasPoints(r.hourLine)}
									<Trend values={r.hourLine} label="requests, 48 hours" />
								{:else}
									<span class="text-xs text-muted">{TRAFFIC_TEXT.noTrend}</span>
								{/if}
							</td>
							<td class="px-3 py-2">
								{#if hasPoints(r.dayLine)}
									<Trend values={r.dayLine} label="requests, 30 days" />
								{:else}
									<span class="text-xs text-muted">{TRAFFIC_TEXT.noTrend}</span>
								{/if}
							</td>
							<td class="px-3 py-2">{r.bytes}</td>
							<td class="px-3 py-2">{r.statuses}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		<p class="mt-3 text-xs text-muted">{TRAFFIC_TEXT.zoneNote}</p>
	{/if}
</section>
