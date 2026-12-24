<script lang="ts">
import {
	alphaConfirmText,
	bumpConfirmText,
	NOT_ALPHA_TEXT,
	stableButtonText,
	stableConfirmText,
} from "./releases";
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
	kind = "stable",
	branch = "",
	existing = null,
	alphas = false,
	onconfirm,
	oncancel,
}: {
	service: string;
	version: string;
	commit: string;
	// The cleaned text that will be sent, or null for none.
	notes: string | null;
	// An alpha has no notes box and no version tag: CI names it.
	kind?: "stable" | "alpha" | "bump";
	branch?: string;
	// The newest alpha when it is already on this commit.
	existing?: string | null;
	// True when a stable confirmation's service can also publish alphas.
	alphas?: boolean;
	onconfirm: () => void;
	oncancel: () => void;
} = $props();
</script>

{#if kind === "bump"}
<div
	class="mt-2 rounded-md border border-border-strong bg-raised p-3 text-sm text-text"
	data-confirm
	data-confirm-bump
>
	<p class="font-medium">{bumpConfirmText(service, version, branch, commit)}</p>
	<p class="mt-2 text-2">
		The hub makes one commit on a new branch and opens a pull request. Merging stays yours, on GitHub. A fresh passkey check is needed.
	</p>
	<div class="mt-3 flex gap-2">
		<button type="button" class={BUTTON_CLASS} onclick={onconfirm}>Open pull request</button>
		<button type="button" class={BUTTON_CLASS} onclick={oncancel}>Cancel</button>
	</div>
</div>
{:else if kind === "alpha"}
<div
	class="mt-2 rounded-md border border-border-strong bg-raised p-3 text-sm text-text"
	data-confirm
	data-confirm-alpha
>
	<p class="font-medium">Publish an {alphaConfirmText(version, branch, commit)}?</p>
	<p class="mt-2 text-2">
		CI names the alpha and publishes it. A fresh passkey check is needed.
	</p>
	{#if existing !== null}
		<p class="mt-2 text-13 text-warn" data-confirm-existing>
			This commit already has {existing}. CI builds it again and replaces that alpha's files.
		</p>
	{/if}
	<div class="mt-3 flex gap-2">
		<button type="button" class={BUTTON_CLASS} onclick={onconfirm}>Publish alpha</button>
		<button type="button" class={BUTTON_CLASS} onclick={oncancel}>Cancel</button>
	</div>
</div>
{:else}
<div
	class="mt-2 rounded-md border border-border-strong bg-raised p-3 text-sm text-text"
	data-confirm
	data-confirm-stable
>
	<p class="font-medium">{stableConfirmText(service, version, commit)}</p>
	{#if alphas}
		<p class="mt-2 text-warn" data-confirm-not-alpha>{NOT_ALPHA_TEXT}</p>
	{/if}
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
		<button type="button" class={BUTTON_CLASS} onclick={onconfirm}>{stableButtonText(version)}</button>
		<button type="button" class={BUTTON_CLASS} onclick={oncancel}>Cancel</button>
	</div>
</div>
{/if}
