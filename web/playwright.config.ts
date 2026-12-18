import { defineConfig, devices } from "@playwright/test";

// End-to-end tests of the web app against a Vulcan listener over the
// fixture vault in e2e/fixtures/ (docs/specs/wiki-shell.md §10 item 8).
// Needs a `vulcan` binary built after `npm run build` (it embeds web/dist):
// VULCAN_BIN names it, else ../target/debug/vulcan.
const port = Number(process.env.E2E_PORT ?? 38765);

export default defineConfig({
  testDir: "e2e",
  outputDir: "test-results",
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  // A flaky test is a bug to fix, not to retry past.
  retries: 0,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
  use: {
    baseURL: `http://127.0.0.1:${port}/mcp/app/`,
    trace: "retain-on-failure",
  },
  webServer: {
    command: "node e2e/serve.mjs",
    url: `http://127.0.0.1:${port}/mcp/app/api/me`,
    reuseExistingServer: !process.env.CI,
    timeout: 120_000,
    env: { E2E_PORT: String(port) },
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
