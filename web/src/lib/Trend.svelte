<script lang="ts">
import {
	type Base,
	NO_TREND,
	rangeText,
	sparkline,
	type TrendPoint,
} from "./trend";

// A small line chart drawn by hand, with its lowest and highest value under
// it. Only attributes and classes: the page's Content-Security-Policy refuses
// inline styles, so there is no `style`.
let {
	points,
	stepMs,
	base,
	format,
	label,
	width = 96,
	height = 24,
}: {
	points: readonly TrendPoint[];
	/** The time between two points with nothing missing: an hour or a day. */
	stepMs: number;
	base: Base;
	/** Writes a value as its column does. */
	format: (n: number) => string;
	/** What it shows and for how long, for example "requests, 48 hours". */
	label: string;
	width?: number;
	height?: number;
} = $props();

const spark = $derived(sparkline(points, stepMs, width, height, base, format));
const range = $derived(rangeText(points, format));
// On screen a number and its unit stay on one line.
const shown = $derived(range.replace(/ (?=(?:[KMGTPE]i)?B\b)/g, "\u00a0"));
</script>

{#if spark.segments.length > 0}
	<div class="inline-block align-middle">
		<svg
			viewBox="0 0 {width} {height}"
			{width}
			{height}
			class="block text-muted"
			role="img"
			aria-label="{label}: {range}"
		>
			{#each spark.segments as segment, i (i)}
				<polyline
					points={segment}
					fill="none"
					stroke-width="1.5"
					stroke-linecap="round"
					stroke-linejoin="round"
					class="stroke-current"
				/>
			{/each}
		</svg>
		<!-- The same words are in the label, so they are not read twice. -->
		<span class="block text-xs text-muted tabular-nums" aria-hidden="true" data-range
			>{shown}</span
		>
	</div>
{:else}
	<span class="text-xs text-muted">{NO_TREND}</span>
{/if}
