<script lang="ts">
import { type FetchLike, realFetch } from "./auth";
import {
	type CredentialsLike,
	loadScreen,
	PROBLEM_TEXT,
	type Problem,
	passkeysUsable,
	registerThenSignIn,
	SCREEN_TEXT,
	type Screen,
	signIn,
} from "./signin";

let {
	credentials = navigator.credentials,
	fetcher = realFetch,
	usable = passkeysUsable(),
	onsignedin,
}: {
	credentials?: CredentialsLike;
	fetcher?: FetchLike;
	usable?: boolean;
	onsignedin: () => void;
} = $props();

let screen = $state<Screen>("loading");
let problem = $state<Problem | null>(null);
let busy = $state(false);
let code = $state("");

let disposed = false;

async function load() {
	screen = "loading";
	const next = await loadScreen(usable, fetcher);
	if (!disposed) screen = next;
}

$effect(() => {
	disposed = false;
	void load();
	return () => {
		disposed = true;
	};
});

async function register() {
	if (busy) return;
	busy = true;
	problem = null;
	const typed = code;
	code = "";
	const r = await registerThenSignIn(typed, credentials, fetcher);
	if (r.registered) {
		screen = "sign_in";
		problem = r.problem;
		busy = false;
		if (r.problem === null) onsignedin();
		return;
	}
	problem = r.problem;
	busy = false;
}

async function login() {
	if (busy) return;
	busy = true;
	problem = null;
	const p = await signIn(credentials, fetcher);
	problem = p;
	busy = false;
	if (p === null) onsignedin();
}

const button =
	"flex h-8 items-center rounded-md border border-border-strong bg-raised px-3 text-13 text-text disabled:opacity-50";
</script>

<div class="min-h-screen bg-bg text-text">
	<header class="flex h-14 items-center border-b border-border bg-bg px-6">
		<span class="text-15 font-medium">ninja-admin</span>
	</header>
	<main class="px-6 py-6">
		<h1 class="text-32 font-medium">Sign in</h1>
		{#if screen === "loading"}
			<p class="mt-2 text-13 text-muted">{SCREEN_TEXT.loading}</p>
		{:else if screen === "not_configured"}
			<p class="mt-2 text-13 text-muted">{SCREEN_TEXT.not_configured}</p>
		{:else if screen === "unsupported"}
			<p class="mt-2 text-13 text-muted">{SCREEN_TEXT.unsupported}</p>
		{:else if screen === "no_setup_code"}
			<p class="mt-2 text-13 text-muted">{SCREEN_TEXT.no_setup_code}</p>
		{:else if screen === "unreachable"}
			<p class="mt-2 text-13 text-muted">{SCREEN_TEXT.unreachable}</p>
			<button type="button" class="mt-4 {button}" onclick={load}>Try again</button>
		{:else if screen === "setup"}
			<div class="mt-4 flex flex-col gap-3">
				<label class="flex flex-col gap-1 text-13 text-text-2">
					Setup code
					<input
						type="password"
						autocomplete="off"
						bind:value={code}
						disabled={busy}
						onkeydown={(e) => {
							if (e.key === "Enter") {
								e.preventDefault();
								void register();
							}
						}}
						class="h-8 w-72 rounded-md border border-border bg-raised px-3 text-13 text-text"
					/>
				</label>
				<div>
					<button type="button" class={button} disabled={busy} onclick={register}>
						Register passkey
					</button>
				</div>
			</div>
		{:else}
			<div class="mt-4">
				<button type="button" class={button} disabled={busy} onclick={login}>
					Sign in with passkey
				</button>
			</div>
		{/if}
		{#if problem}
			<p role="alert" class="mt-3 text-13 text-warn">{PROBLEM_TEXT[problem]}</p>
		{/if}
	</main>
</div>
