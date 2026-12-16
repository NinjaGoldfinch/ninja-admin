<script lang="ts">
import { BUTTON_CLASS } from "./signin";

// The confirmation for a release. It names the service, the version and the
// full commit it will send, and shows the notes exactly as they will be sent.
// It is not a form, because a plain form submit is blocked by the page's
// policy. Everything shown is text.
let {
	service,
	version,
	commit,
	notes,
	onconfirm,
	oncancel,
}: {
	service: string;
	version: string;
	commit: string;
	// The cleaned text that will be sent, or null for none.
	notes: string | null;
	onconfirm: () => void;
	oncancel: () => void;
} = $props();
</script>

<div
	class="mt-2 rounded-md border border-border-strong bg-raised p-3 text-sm text-text"
	data-confirm
>
	<p class="font-medium">Release {version} of {service} at commit {commit}?</p>
	<p class="mt-2 text-2">
		This makes a signed tag on GitHub. A fresh passkey check is needed.
	</p>
	{#if notes !== null}
		<p class="mt-2 text-13 text-text-2">Notes</p>
		<div class="mt-1 whitespace-pre-wrap break-words text-13 text-text" data-confirm-notes>{notes}</div>
	{:else}
		<p class="mt-2 text-13 text-muted" data-confirm-notes>No notes</p>
	{/if}
	<div class="mt-3 flex gap-2">
		<button type="button" class={BUTTON_CLASS} onclick={onconfirm}>Release</button>
		<button type="button" class={BUTTON_CLASS} onclick={oncancel}>Cancel</button>
	</div>
</div>
