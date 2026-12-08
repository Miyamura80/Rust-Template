/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";

export default defineConfig({
	plugins: [viteSingleFile()],
	build: { outDir: "dist", rollupOptions: { input: "mcp-app.html" } },
	test: { environment: "jsdom", include: ["src/**/*.test.ts"] },
});
