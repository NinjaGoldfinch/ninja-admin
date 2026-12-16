<script lang="ts">
import { checkReason, REASON_MAX, REASON_MIN } from "./deploys";
import { BUTTON_CLASS } from "./signin";

// The confirmation for a production deploy, and for a break-glass one. It names
// the service, the version and the environment it will send. It is not a form,
// because a plain form submit is blocked by the page's policy. The reason lives
// in the parent's state for the attempt and nowhere else.
let {
	service,
	version,
	breakGlass,
	environment = "prod",
	rollback = false,
	live = null,
	reason,
	onreason,
	onconfirm,
	oncancel,
}: {
	service: string;
	version: string;
	breakGlass: boolean;
	environment?: "staging" | "prod";
	// An earlier version chosen from the list, which replaces the live one. The
	// panel opens for staging too.
	rollback?: boolean;
	// The version live now in that environment, when the hub says.
	live?: string | null;
	reason: string;
	onreason: (v: string) => void;
	onconfirm: () => void;
	oncancel: () => void;
} = $props();

const valid = $derived(!breakGlass || checkReason(reason) !== null);
const envName = $derived(environment === "prod" ? "production" : "staging");
</script>

<div
	class="mt-2 rounded-md border border-border-strong bg-raised p-3 text-sm text-text"
	data-confirm
>
	{#if breakGlass}
		<p class="font-medium">
			Break-glass: deploy {version} of {service} to production
		</p>
		<p class="mt-2 text-2">
			This skips the rule that the version passed staging, or was live in
			production before. A fresh passkey check is still needed. The reason is
			written to the audit log and passed to the deploy workflow, which prints
			it in the run's log on GitHub, where anyone who can read the repository
			can read it.
		</p>
		<label class="mt-2 flex flex-col gap-1 text-13 text-text-2">
			Reason ({REASON_MIN} to {REASON_MAX} characters, one line)
			<input
				type="text"
				autocomplete="off"
				value={reason}
				oninput={(e) => onreason(e.currentTarget.value)}
				onkeydown={(e) => {
					if (e.key === "Enter") {
						e.preventDefault();
						if (valid) onconfirm();
					}
				}}
				class="h-8 w-full max-w-xl rounded-md border border-border bg-raised px-3 text-13 text-text"
			/>
		</label>
	{:else if rollback}
		<p class="font-medium">Deploy {version} of {service} to {envName}?</p>
		<p class="mt-2 text-2">
			This replaces the live version{live !== null ? ` (${live})` : ""} in {envName}.
		</p>
	{:else}
		<p class="font-medium">Deploy {version} of {service} to production?</p>
	{/if}
	<div class="mt-3 flex gap-2">
		<button type="button" class={BUTTON_CLASS} disabled={!valid} onclick={onconfirm}>
			{breakGlass
				? "Deploy with break-glass"
				: `Deploy to ${rollback ? envName : "production"}`}
		</button>
		<button type="button" class={BUTTON_CLASS} onclick={oncancel}>Cancel</button>
	</div>
</div>
