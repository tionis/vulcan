// The operator views end to end (roadmap 13.2), against the named remote
// of serve-signin.mjs, where Eric is the hub's operator: he sees the vault
// list and the health page, makes a service token, copies it, uses it and
// revokes it; a reader's connection is refused the same pages.
import AxeBuilder from "@axe-core/playwright";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type APIRequestContext, type Page } from "@playwright/test";

const VAULT = "e2e";
const run = join(dirname(fileURLToPath(import.meta.url)), ".run-signin");

/** Fails the test on any console error, Content-Security-Policy violations included. */
function watchConsole(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(message.text());
  });
  page.on("pageerror", (error) => problems.push(error.message));
  return problems;
}

/** Signs in as Eric through the test issuer from `path`, landing back there. */
async function signIn(page: Page, path: string): Promise<void> {
  await page.goto(path);
  await page.getByRole("link", { name: "Sign in with IndieAuth" }).click();
  await page.getByRole("link", { name: "Approve" }).click();
  await expect(page.locator(".who")).toHaveText("eric");
}

async function noAxeViolations(page: Page): Promise<void> {
  const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa"]).analyze();
  expect(results.violations.map((violation) => `${violation.id}: ${violation.help}`)).toEqual([]);
}

/** The hub API at `route` with `token` as the bearer, without the browser's session. */
async function asToken(request: APIRequestContext, baseURL: string | undefined, token: string, route: string) {
  return request.get(new URL(`../hub/api/${route}?vault=${VAULT}`, baseURL).href, {
    headers: { Authorization: `Bearer ${token}` },
  });
}

test("an operator sees the vault list and the health page", async ({ page }) => {
  const problems = watchConsole(page);
  await signIn(page, `${VAULT}/`);
  await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Operator" }).click();
  await expect(page).toHaveURL(/\/e2e\/admin\/vaults$/);
  await expect(page.locator("main h1")).toHaveText("Operator");
  const row = page.locator("tbody tr").filter({ has: page.getByRole("rowheader", { name: VAULT }) });
  await expect(row.locator(".status")).toBeVisible();
  await expect(row.locator(".status")).not.toHaveText("not registered");
  // The remote runs on its own here, without a daemon.
  await expect(page.getByText("No daemon answers on this device")).toBeVisible();
  await noAxeViolations(page);

  await page.getByRole("link", { name: "Health" }).click();
  await expect(page).toHaveURL(/\/e2e\/admin\/health$/);
  const listener = page.getByRole("region", { name: "This listener" });
  await expect(listener).toContainText("on its own");
  await expect(listener).toContainText(/\d/);
  await expect(page.getByRole("region", { name: "Daemon" })).toContainText("not running");
  await expect(page.getByRole("heading", { name: "Recent errors" })).toBeVisible();
  await noAxeViolations(page);
  expect(problems).toEqual([]);
});

test("an operator makes, copies, uses and revokes a service token", async ({ page, context, request, baseURL }) => {
  const problems = watchConsole(page);
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await signIn(page, `${VAULT}/admin/vaults`);
  await page.getByRole("link", { name: "Tokens" }).click();
  await expect(page).toHaveURL(/\/e2e\/hub\/connections$/);
  await expect(page.getByRole("form", { name: "New service token" })).toBeVisible();
  await noAxeViolations(page);

  const form = page.getByRole("form", { name: "New service token" });
  await form.getByLabel("Name").fill("e2e-ci");
  await form.getByLabel("Profile").selectOption("reader");
  await form.getByLabel("Expires after").selectOption("1d");
  await form.getByRole("button", { name: "Create token" }).click();
  const shown = page.getByLabel("New token");
  await expect(shown).toHaveValue(/.{20,}/);
  const token = await shown.inputValue();
  await expect(page.getByText("Copy it now: it is not shown again.")).toBeVisible();
  await page.getByRole("button", { name: "Copy" }).click();
  await expect(page.getByRole("button", { name: "Copied" })).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(token);

  // The token is a connection named as made, under the chosen profile.
  const me = await asToken(request, baseURL, token, "me");
  expect(me.status()).toBe(200);
  expect((await me.json()).grant).toBe("e2e-ci");
  const row = page.getByRole("row").filter({ has: page.getByLabel("Name of e2e-ci") });
  await expect(row).toContainText("reader");

  // "Done" forgets it: the page never shows it again.
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByLabel("New token")).toHaveCount(0);
  expect(await page.content()).not.toContain(token);

  page.once("dialog", (dialog) => void dialog.accept());
  await row.getByRole("button", { name: "Revoke" }).click();
  const revoked = page.locator("tbody tr").filter({ hasText: "e2e-ci" });
  await expect(revoked).toContainText("revoked");
  const after = await asToken(request, baseURL, token, "me");
  expect((await after.json()).signed_in).toBe(false);
  expect(problems).toEqual([]);
});

test("a reader's connection is refused the operator views", async ({ browser, request, baseURL }) => {
  const reader = readFileSync(join(run, "reader-token"), "utf8").trim();
  for (const route of ["admin/vaults", "admin/health", "grants"]) {
    const refused = await asToken(request, baseURL, reader, route);
    expect(refused.status(), route).toBe(403);
  }
  const context = await browser.newContext({
    ignoreHTTPSErrors: true,
    extraHTTPHeaders: { Authorization: `Bearer ${reader}` },
  });
  const page = await context.newPage();
  await page.goto(new URL(`${VAULT}/admin/vaults`, baseURL).href);
  await expect(page.getByRole("alert")).toContainText("These views are for the vault's operators.");
  await expect(page.locator("main table")).toHaveCount(0);
  // Nor does the header offer them.
  await expect(page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Operator" })).toHaveCount(0);
  await context.close();
});
