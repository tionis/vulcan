// Switching between a vault's sites (docs/specs/wiki-shell.md §2): the
// fixture vault's default site is `wiki`; `all` is the whole vault, which
// has no home note, so its root folder page stands in.
import { expect, test } from "@playwright/test";

const VAULT = "default";

test("switches to All notes and back", async ({ page }) => {
  const problems: string[] = [];
  page.on("pageerror", (error) => problems.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(message.text());
  });
  await page.goto(`${VAULT}/`);
  await expect(page.locator("main h1.title")).toHaveText("Home");
  const select = page.locator("#site-top");
  const explorer = page.locator("nav.explorer");

  await select.selectOption("all");
  await expect(page).toHaveURL(/[?&]site=all/);
  // The whole vault: its top folders, scripts/ among them.
  await expect(explorer.getByRole("treeitem", { name: "scripts" })).toBeVisible();
  await expect(explorer.getByText("Loading…")).toHaveCount(0);
  await expect(page.locator("main")).not.toContainText("Loading…");
  await expect(page.locator("main h1")).toBeVisible();

  await select.selectOption("wiki");
  await expect(page).not.toHaveURL(/site=/);
  await expect(page.locator("main h1.title")).toHaveText("Home");
  await expect(explorer.getByRole("treeitem", { name: "scripts" })).toHaveCount(0);
  await expect(explorer.getByText("Loading…")).toHaveCount(0);

  // And straight to All notes by its address.
  await page.goto(`${VAULT}/?site=all`);
  await expect(explorer.getByRole("treeitem", { name: "scripts" })).toBeVisible();
  await expect(page.locator("main")).not.toContainText("Loading…");
  expect(problems).toEqual([]);
});

test("goes Back and Forward across a site switch from a folder page", async ({ page }) => {
  const problems: string[] = [];
  page.on("pageerror", (error) => problems.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(message.text());
  });
  const explorer = page.locator("nav.explorer");
  await page.goto(`${VAULT}/f/wiki/Guides`);
  await expect(explorer.getByRole("treeitem").first()).toBeVisible();
  await expect(explorer.getByRole("treeitem", { name: "scripts" })).toHaveCount(0);

  await page.locator("#site-top").selectOption("all");
  await expect(page).toHaveURL(/[?&]site=all/);
  await expect(explorer.getByRole("treeitem", { name: "scripts" })).toBeVisible();

  await page.goBack();
  await expect(page).toHaveURL(/\/f\/wiki\/Guides$/);
  await expect(explorer.getByRole("treeitem", { name: "scripts" })).toHaveCount(0);
  await expect(explorer.getByRole("treeitem").first()).toBeVisible();
  await expect(explorer.getByText("Loading…")).toHaveCount(0);

  await page.goForward();
  await expect(page).toHaveURL(/[?&]site=all/);
  await expect(explorer.getByRole("treeitem", { name: "scripts" })).toBeVisible();
  await expect(explorer.getByText("Loading…")).toHaveCount(0);
  await expect(page.locator("main")).not.toContainText("Loading…");
  expect(problems).toEqual([]);
});
