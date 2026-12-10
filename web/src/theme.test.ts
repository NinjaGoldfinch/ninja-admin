import { readdirSync, readFileSync } from "node:fs";
import { expect, test } from "vitest";

function svelteFiles(dir: string): string[] {
	const out: string[] = [];
	for (const name of readdirSync(dir)) {
		const path = `${dir}/${name}`;
		if (name.endsWith(".svelte")) out.push(path);
		else if (!name.includes(".")) out.push(...svelteFiles(path));
	}
	return out;
}

test("app.css takes Tailwind and the ninja-design tokens", () => {
	const css = readFileSync("src/app.css", "utf8");
	expect(css).toContain('@import "tailwindcss";');
	expect(css).toContain('@import "ninja-design/theme.css";');
	expect(css).toContain('@import "ninja-design/base.css" layer(base);');
});

test("styles.ts loads IBM Plex Sans from fontsource", () => {
	const ts = readFileSync("src/styles.ts", "utf8");
	expect(ts).toContain("@fontsource/ibm-plex-sans/latin-400.css");
	expect(ts).toContain("@fontsource/ibm-plex-sans/latin-500.css");
	expect(ts).toContain("./app.css");
});

test("no component holds a colour literal, an arbitrary value or a mono font", () => {
	const files = svelteFiles("src");
	expect(files.length).toBeGreaterThan(0);
	for (const file of files) {
		const text = readFileSync(file, "utf8");
		expect(text, file).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
		expect(text, file).not.toMatch(/\b(rgba?|hsla?|oklch|oklab)\(/);
		expect(text, file).not.toMatch(/\[[^\]\s]*\d(px|rem|em)\]/);
		expect(text, file).not.toContain("font-mono");
	}
});
