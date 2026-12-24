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
import { formatCount } from "./trend";

const HOUR_MS = 3_600_000;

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
				<colgroup></colgroup>
				<colgroup span="6"></colgroup>
				<colgroup span="2"></colgroup>
				<thead class="align-bottom text-xs text-muted">
					<tr>
						<th scope="col" rowspan="2" class="px-2 py-2 font-medium">Zone</th>
						<th
							scope="colgroup"
							colspan="6"
							class="border-b border-border px-2 pt-2 pb-1 text-center font-medium"
						>
							Newest hour
						</th>
						<th
							scope="colgroup"
							colspan="2"
							class="border-b border-border px-2 pt-2 pb-1 text-center font-medium"
						>
							Trend
						</th>
					</tr>
					<tr>
						{#each ["Requests", "Bytes", "2xx", "3xx", "4xx", "5xx"] as head (head)}
							<th scope="col" class="px-2 py-2 text-right font-medium tabular-nums">{head}</th>
						{/each}
						<th scope="col" class="px-2 py-2 font-medium">Requests per hour, 48 hours</th>
						<th scope="col" class="px-2 py-2 font-medium">Requests per day, 30 days</th>
					</tr>
				</thead>
				<tbody class="align-top">
					{#each data.rows as r (r.zone)}
						<tr class="border-t border-border" data-zone>
							<td class="px-2 py-2 text-text" title={r.zone}>
								<div class="min-w-32 wrap-anywhere">{r.label}</div>
							</td>
							<td class="px-2 py-2 text-right tabular-nums">
								<div class="whitespace-nowrap">{r.requests}</div>
								{#if r.extra !== ""}
									<div class="text-xs text-muted" data-extra>{r.extra}</div>
								{/if}
							</td>
							<td class="px-2 py-2 text-right whitespace-nowrap tabular-nums">{r.bytes}</td>
							<td class="px-2 py-2 text-right tabular-nums">{r.c2xx}</td>
							<td class="px-2 py-2 text-right tabular-nums">{r.c3xx}</td>
							<td class="px-2 py-2 text-right tabular-nums">{r.c4xx}</td>
							<td class="px-2 py-2 text-right tabular-nums {r.has5xx ? 'text-loss' : ''}">
								{r.c5xx}
							</td>
							<td class="px-2 py-2">
								<Trend
									points={r.hourLine}
									stepMs={HOUR_MS}
									base="zero"
									format={formatCount}
									label="requests, 48 hours"
								/>
							</td>
							<td class="px-2 py-2">
								<Trend
									points={r.dayLine}
									stepMs={24 * HOUR_MS}
									base="zero"
									format={formatCount}
									label="requests, 30 days"
								/>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		{#if data.unnamed}
			<p class="mt-3 text-xs text-muted">{TRAFFIC_TEXT.zoneNote}</p>
		{/if}
	{/if}
</section>
