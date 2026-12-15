<script lang="ts">
import type { Snippet } from "svelte";
import { SIGN_OUT_FAILED } from "./auth";
import { SECTIONS, type SectionId } from "./nav";
import { BUTTON_CLASS } from "./signin";

let {
	current,
	children,
	onsignout,
}: {
	current: SectionId;
	children?: Snippet;
	onsignout?: () => Promise<boolean>;
} = $props();
const section = $derived(SECTIONS.find((s) => s.id === current) ?? SECTIONS[0]);

let busy = $state(false);
let failed = $state(false);

async function signOutClick() {
	if (busy || !onsignout) return;
	busy = true;
	failed = false;
	try {
		failed = !(await onsignout());
	} catch {
		failed = true;
	} finally {
		busy = false;
	}
}
</script>

<div class="min-h-screen bg-bg text-text">
	<header class="flex h-14 items-center justify-between border-b border-border bg-bg px-6">
		<span class="text-15 font-medium">ninja-admin</span>
		{#if onsignout}
			<div class="flex items-center gap-3">
				{#if failed}
					<p role="alert" class="text-13 text-warn">{SIGN_OUT_FAILED}</p>
				{/if}
				<button type="button" class={BUTTON_CLASS} disabled={busy} onclick={signOutClick}>
					Sign out
				</button>
			</div>
		{/if}
	</header>
	<nav aria-label="Sections" class="flex gap-2 px-6 py-3">
		{#each SECTIONS as s (s.id)}
			<a
				href={`#/${s.id}`}
				aria-current={s.id === current ? "page" : undefined}
				class="flex h-8 items-center rounded-md border px-3 text-13 {s.id === current
					? 'border-border-strong bg-raised text-text'
					: 'border-transparent text-text-2'}"
			>
				{s.label}
			</a>
		{/each}
	</nav>
	<main class="px-6 py-6">
		<h1 class="text-32 font-medium">{section.label}</h1>
		{#if children}
			{@render children()}
		{:else}
			<p class="mt-2 text-13 text-muted">Nothing here yet.</p>
		{/if}
	</main>
</div>
