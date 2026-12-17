<script lang="ts">
import { untrack } from "svelte";
import Audit from "./lib/Audit.svelte";
import {
	checkSession,
	type FetchLike,
	realFetch,
	signOutThenCheck,
} from "./lib/auth";
import Hosts from "./lib/Hosts.svelte";
import { sectionFromHash } from "./lib/nav";
import ReleaseDeploy from "./lib/ReleaseDeploy.svelte";
import Repositories from "./lib/Repositories.svelte";
import Services from "./lib/Services.svelte";
import Shell from "./lib/Shell.svelte";
import SignIn from "./lib/SignIn.svelte";
import Storage from "./lib/Storage.svelte";
import { BUTTON_CLASS, type CredentialsLike } from "./lib/signin";
import { connectStream, type EventSourceLike, type Stream } from "./lib/stream";
import Traffic from "./lib/Traffic.svelte";
import { pageTitle } from "./lib/title";

let {
	fetcher = realFetch,
	credentials = navigator.credentials,
	open = (u: string) => new EventSource(u),
}: {
	fetcher?: FetchLike;
	credentials?: CredentialsLike;
	open?: (u: string) => EventSourceLike;
} = $props();

let phase = $state<"checking" | "ok" | "signed_out" | "unknown">("checking");
let stream = $state.raw<Stream | null>(null);
let unsubscribe: (() => void) | null = null;
let starting = false;
let disposed = false;

function drop() {
	unsubscribe?.();
	unsubscribe = null;
	stream?.close();
	stream = null;
}

// Checks the session first and opens no EventSource before it says "ok".
async function start() {
	if (starting) return;
	starting = true;
	drop();
	phase = "checking";
	const result = await checkSession(fetcher);
	if (disposed) {
		starting = false;
		return;
	}
	if (result === "ok") {
		const s = connectStream("/api/stream", open, () => checkSession(fetcher));
		stream = s;
		unsubscribe = s.subscribe((state) => {
			if (state.status === "signed_out") {
				drop();
				phase = "signed_out";
			}
		});
	}
	phase = result;
	starting = false;
}

async function signOutNow(): Promise<boolean> {
	const r = await signOutThenCheck(fetcher);
	if (r === "failed") return false;
	if (!disposed) {
		drop();
		phase = "signed_out";
	}
	return true;
}

// A 401 from a screen's own request: close the stream and show sign-in.
function signedOut() {
	if (disposed) return;
	drop();
	phase = "signed_out";
}

$effect(() => {
	disposed = false;
	untrack(() => void start());
	return () => {
		disposed = true;
		untrack(drop);
	};
});

let section = $state(sectionFromHash(window.location.hash));

$effect(() => {
	const onHash = () => {
		section = sectionFromHash(window.location.hash);
	};
	window.addEventListener("hashchange", onHash);
	return () => window.removeEventListener("hashchange", onHash);
});

$effect(() => {
	document.title = pageTitle(section.label);
});
</script>

{#if phase === "signed_out"}
	<SignIn {credentials} {fetcher} onsignedin={start} />
{:else if phase === "unknown"}
	<div class="min-h-screen bg-bg text-text">
		<main class="px-6 py-6">
			<p class="text-13 text-muted">Cannot reach the hub.</p>
			<button
				type="button"
				class="mt-4 {BUTTON_CLASS}"
				onclick={start}
			>
				Try again
			</button>
		</main>
	</div>
{:else if phase === "ok" && stream}
	<Shell current={section.id} onsignout={signOutNow}>
		<!-- Mounted while the stream is open and hidden on other sections, so a
		switch of service or section drops no attempt, follow or typed value. -->
		<div class={section.id === "ship" ? "" : "hidden"}>
			<ReleaseDeploy
				{stream}
				{fetcher}
				{credentials}
				onsignedout={signedOut}
				active={section.id === "ship"}
			/>
		</div>
		{#if section.id === "repositories"}
			<Repositories {stream} />
		{:else if section.id === "services"}
			<Services {stream} />
		{:else if section.id === "hosts"}
			<Hosts {stream} />
		{:else if section.id === "storage"}
			<Storage {stream} {fetcher} onsignedout={signedOut} />
		{:else if section.id === "traffic"}
			<Traffic {stream} {fetcher} onsignedout={signedOut} />
		{:else if section.id === "audit"}
			<Audit {fetcher} onsignedout={signedOut} />
		{:else}
			<p class="mt-2 text-13 text-muted">Nothing here yet.</p>
		{/if}
	</Shell>
{/if}
