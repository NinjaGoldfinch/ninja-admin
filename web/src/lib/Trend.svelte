<script lang="ts">
import { sparkline } from "./trend";

// A small line chart drawn by hand. Only attributes and classes: the page's
// Content-Security-Policy refuses inline styles, so there is no `style`.
let {
	values,
	label,
	width = 96,
	height = 24,
}: {
	values: readonly (number | null)[];
	/** What it shows and for how long, for example "requests, 48 hours". */
	label: string;
	width?: number;
	height?: number;
} = $props();

const spark = $derived(sparkline(values, width, height));
</script>

{#if spark.segments.length > 0}
	<svg
		viewBox="0 0 {width} {height}"
		{width}
		{height}
		class="inline-block align-middle text-muted"
		role="img"
		aria-label={label}
	>
		{#each spark.segments as points, i (i)}
			<polyline
				{points}
				fill="none"
				stroke-width="1.5"
				stroke-linecap="round"
				stroke-linejoin="round"
				class="stroke-current"
			/>
		{/each}
	</svg>
{/if}
