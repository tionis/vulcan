// History and diff end to end (roadmap 14.3, docs/specs/web-app.md §8): a
// note's timeline, its uncommitted change, a side-by-side diff between
// two commits, restoring a version, and the vault's uncommitted changes.
// serve.mjs makes the fixture vault a Git repository; this test commits
// its own note with git and deletes it afterwards. The authority checks
// (hidden notes, hidden files in a commit, write paths, the remote's
// ceiling) are tested in Rust.
import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

const VAULT = "default";
const vault = join(dirname(fileURLToPath(import.meta.url)), ".run", "vault");

function git(...args: string[]): void {
  const result = spawnSync(
    "git",
    ["-C", vault, "-c", "user.name=E2E", "-c", "user.email=e2e@example.test", ...args],
    { encoding: "utf8" },
  );
  expect(result.status, result.stderr).toBe(0);
}

function watchConsole(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(message.text());
  });
  page.on("pageerror", (error) => problems.push(error.message));
  return problems;
}

async function axe(page: Page): Promise<string[]> {
  const results = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"])
    .analyze();
  return results.violations.map((each) => `${each.id}: ${each.help}`);
}

const path = `wiki/Reference/Changelog ${Date.now().toString(36)}.md`;

test.afterEach(async ({ request }) => {
  await request.post(`api/${VAULT}/notes/delete`, { data: { path } });
});

test("walks a note's history, compares versions and restores one", async ({ page, request }) => {
  const problems = watchConsole(page);
  await page.setViewportSize({ width: 1400, height: 900 });
  const created = await request.post(`api/${VAULT}/notes/create`, {
    data: { path, body: "# Changelog\n\nFirst version.\n" },
  });
  expect(created.status(), await created.text()).toBe(200);
  const file = join(vault, path);
  git("add", "--", path);
  git("commit", "-q", "-m", "Start the changelog", "--", path);
  writeFileSync(file, "# Changelog\n\nSecond version.\n");
  git("commit", "-q", "-m", "Second version of the changelog", "--", path);
  writeFileSync(file, "# Changelog\n\nThird, not committed.\n");

  await page.goto(`${VAULT}/n/${path.split("/").map(encodeURIComponent).join("/")}`);
  await page.locator(".facts").getByRole("link", { name: "History" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^History of /);

  // The uncommitted change, side by side.
  const pending = page.locator('section[aria-labelledby="pending-title"]');
  await expect(pending.locator("del")).toContainText("Second version.");
  await expect(pending.locator("ins")).toContainText("Third, not committed.");

  const timeline = page.locator(".timeline > li");
  await expect(timeline).toHaveCount(2);
  await expect(timeline.nth(0)).toContainText("Second version of the changelog");
  await expect(timeline.nth(1)).toContainText("Start the changelog");

  // What the newest commit changed.
  await timeline.nth(0).getByRole("button", { name: "Changes" }).click();
  const compare = page.locator('section[aria-labelledby="compare-title"]');
  await expect(compare.locator("del")).toContainText("First version.");
  await expect(compare.locator("ins")).toContainText("Second version.");
  expect(await axe(page)).toEqual([]);

  // Restore the first version: previewed, then written.
  await timeline.nth(1).getByRole("button", { name: "Restore…" }).click();
  await expect(page.getByText("Restoring replaces the note's text")).toBeVisible();
  await page.getByRole("button", { name: "Restore this version" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Restored the version" })).toBeVisible();
  expect(readFileSync(file, "utf8")).toBe("# Changelog\n\nFirst version.\n");
  await expect(pending.locator("ins")).toContainText("First version.");

  // The vault's uncommitted changes list the note.
  await page.getByRole("link", { name: "All uncommitted changes" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Uncommitted changes");
  await expect(page.getByRole("link", { name: path })).toBeVisible();
  expect(await axe(page)).toEqual([]);
  expect(problems).toEqual([]);
});
