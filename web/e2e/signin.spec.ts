// Sign-in and the live stream end to end, against a named remote behind
// HTTPS (serve-signin.mjs): a person signs in through the local IndieAuth
// test issuer (issuer.mjs), then sees a note changed on disk and an agent's
// hub post arrive in the open page without reloading it.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";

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
  await expect(page.locator("h1")).toHaveText(/^Sign in to https:\/\/127\.0\.0\.1:/);
  await page.getByRole("link", { name: "Approve" }).click();
  await expect(page.locator(".who")).toHaveText("eric");
  // The live stream is open, so what changes from here on arrives in the page.
  await expect(page.locator(".live.open")).toBeVisible();
}

/** Marks the page so a reload (which would lose the mark) fails the test. */
async function markPage(page: Page): Promise<void> {
  await page.evaluate(() => ((window as unknown as { e2eMark: boolean }).e2eMark = true));
}

async function stillMarked(page: Page): Promise<boolean> {
  return page.evaluate(() => (window as unknown as { e2eMark?: boolean }).e2eMark === true);
}

test("signs in through the IndieAuth issuer and back to the page it left", async ({ page }) => {
  const problems = watchConsole(page);
  await page.goto(`${VAULT}/n/wiki/Reference/Glossary.md`);
  await expect(page.getByText("Sign in to read this wiki and its hub.")).toBeVisible();
  await signIn(page, `${VAULT}/n/wiki/Reference/Glossary.md`);
  await expect(page).toHaveURL(/\/e2e\/n\/wiki\/Reference\/Glossary\.md$/);
  await expect(page.locator("main h1.title")).toHaveText("Glossary");
  // The session survives a reload.
  await page.reload();
  await expect(page.locator(".who")).toHaveText("eric");
  expect(problems).toEqual([]);
});

test("shows a note changed on disk in the open page", async ({ page }) => {
  const problems = watchConsole(page);
  await signIn(page, `${VAULT}/n/wiki/Reference/Glossary.md`);
  await expect(page.locator("main h1.title")).toHaveText("Glossary");
  await markPage(page);

  // Unique text: a reused listener keeps the vault between runs.
  const term = `Route ${Date.now().toString(36)}`;
  const file = join(run, "vault", "wiki", "Reference", "Glossary.md");
  const note = readFileSync(file, "utf8");
  writeFileSync(file, note.replace("- **Site**:", `- **${term}**: a path between vaults.\n- **Site**:`));

  await expect(page.locator("article strong").filter({ hasText: term })).toBeVisible({ timeout: 15_000 });
  expect(await stillMarked(page)).toBe(true);
  expect(problems).toEqual([]);
});

test("shows an agent's hub post arriving in the open inbox", async ({ page, request, baseURL }) => {
  const problems = watchConsole(page);
  await signIn(page, `${VAULT}/hub/inbox`);
  await expect(page.locator("main h1")).toBeVisible();
  await markPage(page);

  // The agent posts with its service token, as an agent's `[hub.remote]` does.
  const title = `Build ${Date.now().toString(36)}`;
  const url = new URL("../hub/api/post", baseURL);
  url.searchParams.set("vault", VAULT);
  const response = await request.post(url.href, {
    headers: { Authorization: `Bearer ${readFileSync(join(run, "agent-token"), "utf8").trim()}` },
    data: { to: "human:eric", title, body: "The **build** is green." },
  });
  expect(response.status(), await response.text()).toBe(200);

  const row = page.locator(".thread-row").filter({ hasText: title });
  await expect(row).toHaveCount(1, { timeout: 15_000 });
  await expect(row).toContainText("agent → you");
  expect(await stillMarked(page)).toBe(true);
  // A signed-in person reads bodies as the app renders them.
  await row.getByRole("link", { name: title }).click();
  await expect(page.locator(".post").first().locator("strong", { hasText: "build" })).toHaveText("build");
  expect(problems).toEqual([]);
});
