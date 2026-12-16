import { svelte } from "@sveltejs/vite-plugin-svelte";
import { defineConfig } from "vitest/config";

// The daemon serves the app at `<endpoint>/app/` and rewrites the page's
// `<base href>` to that address, so asset URLs stay relative.
export default defineConfig({
  base: "./",
  plugins: [svelte()],
  build: {
    outDir: "dist",
    // public/.gitkeep is copied in, so dist/ stays in git for the daemon's
    // build script to watch.
    emptyOutDir: true,
    assetsDir: "assets",
    sourcemap: false,
    target: "es2023",
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.ts"],
  },
});
