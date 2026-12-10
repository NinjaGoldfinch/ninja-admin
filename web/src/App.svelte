<script lang="ts">
import { sectionFromHash } from "./lib/nav";
import Shell from "./lib/Shell.svelte";
import { pageTitle } from "./lib/title";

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

<Shell current={section.id} />
