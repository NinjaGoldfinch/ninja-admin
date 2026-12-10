import { resolve } from "node:path";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import tailwindcss from "@tailwindcss/vite";
import { playwright } from "@vitest/browser-playwright";
import { defineConfig } from "vitest/config";

if (process.platform !== "linux") {
	throw new Error(
		"The screenshot suite runs on Linux only: its image is the Linux render.",
	);
}

const root = import.meta.dirname;
const fontconfig = resolve(root, "fixtures/fonts/screenshots.fonts.conf");

export default defineConfig({
	root,
	plugins: [svelte(), tailwindcss()],
	test: {
		include: ["src/**/*.screenshot.test.ts"],
		browser: {
			enabled: true,
			headless: true,
			provider: playwright({
				launchOptions: {
					env: { ...process.env, FONTCONFIG_FILE: fontconfig },
					args: [
						"--font-render-hinting=none",
						"--disable-lcd-text",
						"--force-color-profile=srgb",
					],
				},
				contextOptions: {
					locale: "en-GB",
					timezoneId: "UTC",
					colorScheme: "dark",
					reducedMotion: "reduce",
					deviceScaleFactor: 1,
				},
			}),
			instances: [
				{ browser: "chromium", viewport: { width: 960, height: 540 } },
			],
			expect: {
				toMatchScreenshot: {
					resolveScreenshotPath: ({ root, arg, ext }) =>
						resolve(root, "screenshots", `${arg}${ext}`),
					comparatorName: "pixelmatch",
					comparatorOptions: {
						threshold: 0.1,
						includeAA: false,
						allowedMismatchedPixels: 0,
					},
				},
			},
		},
	},
});
