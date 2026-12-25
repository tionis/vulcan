// The search palette and the results page end to end
// (docs/specs/wiki-shell.md §6, §9 slice 4): keyboard use, instant title
// matches, query mode with completion, parse errors, the linkable results
// page, the phone layout, and accessibility (axe).
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

const VAULT = "default";

async function axe(page: Page): Promise<string[]> {
  const results = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"])
    .analyze();
  return results.violations.map((each) => `${each.id}: ${each.help}`);
}

async function openHome(page: Page): Promise<void> {
  await page.goto(`${VAULT}/`);
  await expect(page.locator("main h1.title")).toHaveText("Home");
}

const palette = (page: Page) => page.getByRole("dialog", { name: "Search" });
const combobox = (page: Page) => palette(page).getByRole("combobox");
const option = (page: Page, name: string | RegExp) => palette(page).getByRole("option", { name });

test.describe("search palette on a desktop", () => {
  test.beforeEach(async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
  });

  test("opens with Ctrl+K, offers operators and recent pages, and closes with Escape", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("Control+k");
    await expect(combobox(page)).toBeFocused();
    await expect(palette(page).getByRole("group", { name: "Search operators" })).toBeVisible();
    await expect(palette(page).getByRole("group", { name: "Recent pages" }).getByRole("option")).toHaveText([
      /Home/,
    ]);
    expect(await axe(page)).toEqual([]);
    // Clicking a hint inserts its operator.
    await option(page, /^tag:/).click();
    await expect(combobox(page)).toHaveValue("tag:");
    await expect(combobox(page)).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(palette(page)).toHaveCount(0);
    await expect(page.getByRole("button", { name: /Search/ })).toBeFocused();
  });

  test("matches titles at once and opens the chosen page with Enter", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("/");
    await combobox(page).fill("glos");
    const pages = palette(page).getByRole("group", { name: "Pages" });
    await expect(pages.getByRole("option").first()).toContainText("Glossary");
    await expect(pages.getByRole("option").first()).toHaveAttribute("aria-selected", "true");
    await expect(combobox(page)).toHaveAttribute("aria-activedescendant", "palette-option-0");
    // The preview pane shows the active page.
    await expect(palette(page).getByRole("complementary", { name: "Preview" })).toContainText("a folder of Markdown notes");
    await page.keyboard.press("Enter");
    await expect(page.locator("main h1.title")).toHaveText("Glossary");
    await expect(palette(page)).toHaveCount(0);
  });

  test("opens a heading match at its heading", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("Control+k");
    await combobox(page).fill("install");
    const match = palette(page).getByRole("group", { name: "Pages" }).getByRole("option").first();
    await expect(match).toContainText("Getting started");
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/Getting%20started\.md#h-install$/);
  });

  test("groups full-text results by note with highlighted matches", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("Control+k");
    await combobox(page).fill("configure");
    const results = palette(page).getByRole("group", { name: "Full-text results" });
    await expect(results.getByRole("option")).toHaveCount(1);
    await expect(results.locator("mark").first()).toHaveText(/configure/i);
    await page.keyboard.press("ArrowDown");
    await page.keyboard.press("ArrowDown");
    await expect(combobox(page)).toHaveAttribute("aria-activedescendant", /palette-option-\d+/);
  });

  test("completes operator values with Tab and runs the query", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("Control+k");
    await combobox(page).fill("tag:gu");
    const completions = palette(page).getByRole("group", { name: "Completions" });
    await expect(completions.getByRole("option")).toHaveText([/guide/]);
    await page.keyboard.press("Tab");
    await expect(combobox(page)).toHaveValue("tag:guide ");
    await expect(combobox(page)).toBeFocused();
    const results = palette(page).getByRole("group", { name: "Full-text results" });
    await expect(results.getByRole("option")).toHaveText([/Home/]);
    // Pages outside the site never complete: scripts/ is not in it.
    await combobox(page).fill("path:scr");
    await expect(palette(page).getByRole("group", { name: "Completions" })).toHaveCount(0);
  });

  test("shows why a query cannot run, with suggestions", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("Control+k");
    await combobox(page).fill("(setup");
    const problem = palette(page).getByRole("alert");
    await expect(problem).toContainText("missing closing `)`");
    await expect(problem).toContainText("add a closing `)`");
  });

  test("Ctrl+Enter opens the linkable results page", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("Control+k");
    await combobox(page).fill("terms");
    await expect(palette(page).getByRole("group", { name: "Full-text results" })).toBeVisible();
    await page.keyboard.press("Control+Enter");
    await expect(page).toHaveURL(/search\?q=terms/);
    await expect(page.getByRole("heading", { level: 1, name: "Search" })).toBeVisible();
  });
});

test.describe("palette focus and keys", () => {
  test.beforeEach(async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
  });

  test("keeps focus inside while open and returns it to where it was", async ({ page }) => {
    await openHome(page);
    const crumb = page.getByRole("navigation", { name: "On this page" }).getByRole("link").first();
    await crumb.focus();
    await page.keyboard.press("Control+k");
    await expect(combobox(page)).toBeFocused();
    await expect(page.locator(".shell")).toHaveAttribute("inert", "");
    for (const key of ["Tab", "Tab", "Shift+Tab", "Shift+Tab", "Shift+Tab"]) {
      await page.keyboard.press(key);
      const inShell = await page.evaluate(() => document.activeElement?.closest(".shell") !== null);
      expect(inShell, `focus left the palette after ${key}`).toBe(false);
    }
    await combobox(page).focus();
    await page.keyboard.press("Escape");
    await expect(palette(page)).toHaveCount(0);
    await expect(crumb).toBeFocused();
    await expect(page.locator(".shell")).not.toHaveAttribute("inert", "");
  });

  test("leaves Enter and the arrows to an input method while it composes", async ({ page }) => {
    await openHome(page);
    await page.keyboard.press("Control+k");
    await combobox(page).fill("glos");
    await expect(palette(page).getByRole("group", { name: "Pages" }).getByRole("option").first()).toContainText("Glossary");
    for (const key of ["ArrowDown", "Enter"]) {
      await combobox(page).dispatchEvent("keydown", { key, isComposing: true, keyCode: 229, bubbles: true });
    }
    await expect(palette(page)).toBeVisible();
    await expect(combobox(page)).toHaveAttribute("aria-activedescendant", "palette-option-0");
    await expect(page.locator("main h1.title")).toHaveText("Home");
  });

  test("types / into a text field instead of opening the palette", async ({ page }) => {
    await page.goto(`${VAULT}/search?q=terms`);
    const field = page.getByRole("searchbox", { name: "Search the vault" });
    await field.focus();
    await page.keyboard.press("End");
    await page.keyboard.type("/x");
    await expect(field).toHaveValue("terms/x");
    await expect(palette(page)).toHaveCount(0);
  });
});

test.describe("results page", () => {
  test("lists notes with their sections, highlighted, and is accessible", async ({ page }) => {
    await page.goto(`${VAULT}/search?q=terms`);
    const first = page.locator(".hits > li").first();
    await expect(first.locator("a.title")).toHaveText("Glossary");
    await expect(first.locator("mark").first()).toHaveText(/terms/i);
    await expect(page.getByText(/^\d+\+? notes?$/)).toBeVisible();
    expect(await axe(page)).toEqual([]);
    await page.emulateMedia({ colorScheme: "dark" });
    expect(await axe(page)).toEqual([]);
    await page.keyboard.press("Control+k");
    await combobox(page).fill("terms");
    await expect(palette(page).locator("mark").first()).toBeVisible();
    expect(await axe(page)).toEqual([]);
    await page.keyboard.press("Escape");
    await page.goto(`${VAULT}/search?q=${encodeURIComponent("tag:")}`);
    await expect(page.getByRole("alert")).toContainText("`tag:` needs a value");
  });
});

test.describe("search palette on a phone", () => {
  test.beforeEach(async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
  });

  test("fills the screen, offers operator chips and no preview", async ({ page }) => {
    await openHome(page);
    await page.getByRole("button", { name: /Search/ }).click();
    const box = await palette(page).boundingBox();
    expect(box?.width).toBe(390);
    expect(box?.height).toBe(844);
    await expect(palette(page).getByRole("complementary", { name: "Preview" })).toHaveCount(0);
    const chips = palette(page).getByRole("toolbar", { name: "Search operators" });
    await chips.getByRole("button", { name: "tag:" }).click();
    await expect(combobox(page)).toHaveValue("tag:");
    await page.keyboard.type("start");
    await expect(palette(page).getByRole("group", { name: "Full-text results" }).getByRole("option")).toHaveText([
      /Home/,
    ]);
    expect(await axe(page)).toEqual([]);
    await palette(page).getByRole("group", { name: "Full-text results" }).getByRole("option").first().click();
    await expect(page.locator("main h1.title")).toHaveText("Home");
  });
});
