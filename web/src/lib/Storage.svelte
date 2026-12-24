<script lang="ts">
import { untrack } from "svelte";
import { type FetchLike, realFetch } from "./auth";
import { formatBytes } from "./hosts";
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
import { formatCount } from "./trend";

const HOUR_MS = 3_600_000;

// An action type and its count stay on one line.
const unbroken = (text: string) => text.replace(/ (?=\d)/g, "\u00a0");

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
				<colgroup></colgroup>
				<colgroup span="2"></colgroup>
				<colgroup span="3"></colgroup>
				<colgroup span="2"></colgroup>
				<thead class="align-bottom text-xs text-muted">
					<tr>
						<th scope="col" rowspan="2" class="px-2 py-2 font-medium">Bucket</th>
						<th
							scope="colgroup"
							colspan="2"
							class="border-b border-border px-2 pt-2 pb-1 text-center font-medium"
						>
							Stored
						</th>
						<th
							scope="colgroup"
							colspan="3"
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
						{#each ["Size", "Objects", "Operations", "Downloaded (at least)", "Uploaded (at least)"] as head (head)}
							<th scope="col" class="px-2 py-2 text-right font-medium tabular-nums">{head}</th>
						{/each}
						<th scope="col" class="px-2 py-2 font-medium">Size, 30 days</th>
						<th scope="col" class="px-2 py-2 font-medium">Operations, 48 hours</th>
					</tr>
				</thead>
				<tbody class="align-top">
					{#each data.rows as r (r.bucket)}
						<tr class="border-t border-border" data-bucket>
							<td class="px-2 py-2 text-text">
								<div class="min-w-28 wrap-anywhere">{r.bucket}</div>
							</td>
							{#each [r.size, r.objects] as v, i (i)}
								<td class="px-2 py-2 text-right tabular-nums">
									<div class="whitespace-nowrap">{v.text}</div>
									{#if v.note !== ""}
										<div class="text-xs text-muted" data-note>
											<!-- A word at a time, so a date is never broken. -->
											{#each v.note.split(" ") as word, j (j)}
												{#if j > 0}{" "}{/if}<span class="whitespace-nowrap">{word}</span>
											{/each}
										</div>
									{/if}
								</td>
							{/each}
							<td class="px-2 py-2 text-right tabular-nums">
								<div>{r.operations}</div>
								{#if r.actions !== ""}
									<div class="text-xs text-muted" data-actions>
										{unbroken(r.actions)}
									</div>
								{/if}
							</td>
							<td class="px-2 py-2 text-right whitespace-nowrap tabular-nums">
								{r.downloaded}
							</td>
							<td class="px-2 py-2 text-right whitespace-nowrap tabular-nums">
								{r.uploaded}
							</td>
							<td class="px-2 py-2">
								<Trend
									points={r.sizeLine}
									stepMs={24 * HOUR_MS}
									base="own"
									format={formatBytes}
									label="size, 30 days"
								/>
							</td>
							<td class="px-2 py-2">
								<Trend
									points={r.operationsLine}
									stepMs={HOUR_MS}
									base="zero"
									format={formatCount}
									label="operations, 48 hours"
								/>
							</td>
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
