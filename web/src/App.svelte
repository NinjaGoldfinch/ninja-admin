<script lang="ts">
import Deploys from "./lib/Deploys.svelte";
import Hosts from "./lib/Hosts.svelte";
import { sectionFromHash } from "./lib/nav";
import Repositories from "./lib/Repositories.svelte";
import Services from "./lib/Services.svelte";
import Shell from "./lib/Shell.svelte";
import { connectStream } from "./lib/stream";
import { pageTitle } from "./lib/title";

const stream = connectStream();
$effect(() => () => stream.close());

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

<Shell current={section.id}>
	{#if section.id === "repositories"}
		<Repositories {stream} />
	{:else if section.id === "deploys"}
		<Deploys {stream} />
	{:else if section.id === "services"}
		<Services {stream} />
	{:else if section.id === "hosts"}
		<Hosts {stream} />
	{:else}
		<p class="mt-2 text-13 text-muted">Nothing here yet.</p>
	{/if}
</Shell>
