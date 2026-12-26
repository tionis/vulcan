import { defineConfig, devices } from "@playwright/test";

// End-to-end tests of the web app against a Vulcan listener over the
// fixture vault in e2e/fixtures/ (docs/specs/wiki-shell.md §10 item 8).
// Needs a `vulcan` binary built after `npm run build` (it embeds web/dist):
// VULCAN_BIN names it, else ../target/debug/vulcan. The signin project runs
// against a second listener, a named remote behind HTTPS with sign-in
// through a local test issuer (serve-signin.mjs, which also uses the next
// two ports). coedit.spec.ts runs a listener of its own (E2E_COEDIT_PORT,
// 38772) and needs hedgesync's test server for its HedgeDoc case:
// HEDGESYNC_TESTSERVER names it, else ../target/hedgesync/debug/.
const port = Number(process.env.E2E_PORT ?? 38765);
const signinPort = Number(process.env.E2E_SIGNIN_PORT ?? 38768);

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
  webServer: [
    {
      command: "node e2e/serve.mjs",
      url: `http://127.0.0.1:${port}/mcp/app/api/me`,
      reuseExistingServer: !process.env.CI,
      timeout: 120_000,
      env: { E2E_PORT: String(port) },
    },
    {
      command: "node e2e/serve-signin.mjs",
      url: `https://127.0.0.1:${signinPort}/mcp/app/api/me`,
      ignoreHTTPSErrors: true,
      reuseExistingServer: !process.env.CI,
      timeout: 120_000,
      env: { E2E_SIGNIN_PORT: String(signinPort) },
    },
  ],
  projects: [
    { name: "chromium", testIgnore: ["signin.spec.ts", "admin.spec.ts"], use: { ...devices["Desktop Chrome"] } },
    {
      name: "signin",
      testMatch: ["signin.spec.ts", "admin.spec.ts"],
      use: {
        ...devices["Desktop Chrome"],
        baseURL: `https://127.0.0.1:${signinPort}/mcp/app/`,
        // The proxy's certificate is self-signed.
        ignoreHTTPSErrors: true,
      },
    },
  ],
});
