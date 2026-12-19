// The wiki shell end to end (docs/specs/wiki-shell.md §9 slice 3): layout,
// explorer, article header, outline, enhancements, folder pages, the phone
// switch, the 404 page, accessibility (axe) and screenshots at three widths
// in light and dark. The listener runs over e2e/fixtures/vault (serve.mjs).
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

const VAULT = "default";
const WIDTHS = [390, 900, 1400] as const;
const SCHEMES = ["light", "dark"] as const;

/** Fails the test on any console error, Content-Security-Policy violations included. */
function watchConsole(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(message.text());
  });
  page.on("pageerror", (error) => problems.push(error.message));
  return problems;
}

/** The WCAG 2.1 A and AA problems axe finds on the page as it is now. */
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

test.describe("note frame", () => {
  test("shows the title once, folded properties and tags as pills", async ({ page }) => {
    const problems = watchConsole(page);
    await openHome(page);
    await expect(page.locator("main h1:visible")).toHaveCount(1);
    await expect(page.locator("article h1")).toBeHidden();
    const properties = page.locator("details.properties");
    await expect(properties).not.toHaveAttribute("open", "");
    await properties.locator("summary").click();
    await expect(properties.locator("dt")).toHaveText(["status"]);
    await expect(page.locator(".title-block .pill")).toHaveText(["#start", "#guide"]);
    await expect(page).toHaveTitle("Home · Field Guide");
    expect(problems).toEqual([]);
  });

  test("enhances the article: table boxes, copy buttons, callouts, unresolved links", async ({ page }) => {
    await openHome(page);
    const box = page.getByRole("region", { name: "Table 1" });
    await expect(box).toHaveAttribute("tabindex", "0");
    await expect(page.locator("pre .copy-code")).toHaveCount(1);
    const folded = page.locator('.callout[data-callout="tip"]');
    const fold = folded.locator(".callout-fold");
    await expect(fold).toHaveAttribute("aria-expanded", "false");
    await expect(folded.locator(".callout-content")).toBeHidden();
    await fold.click();
    await expect(folded.locator(".callout-content")).toBeVisible();
    expect(await axe(page)).toEqual([]);
    await expect(page.locator('.callout[data-callout="note"] .callout-fold')).toHaveCount(0);
    await expect(page.locator("article a.is-unresolved")).toHaveText("Nowhere at all");
  });

  test("outlines the headings and follows the reading position", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 700 });
    await openHome(page);
    const outline = page.getByRole("navigation", { name: "On this page" });
    await expect(outline.getByRole("link")).toHaveText([
      "What is here",
      "Working with code",
      "A deeper heading",
      "Last words",
    ]);
    await outline.getByRole("link", { name: "Last words" }).click();
    await expect(page).toHaveURL(/#last-words$/);
    await expect(outline.getByRole("link", { name: "Last words" })).toHaveAttribute(
      "aria-current",
      "location",
    );
  });

  test("a link to a heading in a folded callout opens it", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 700 });
    await page.goto(`${VAULT}/n/wiki/Reference/Glossary.md`);
    await expect(page.locator("main h1.title")).toHaveText("Glossary");
    const hidden = page.locator("article h3", { hasText: "Hidden term" });
    await expect(hidden).toBeHidden();
    await page.locator("article").getByRole("link", { name: "the hidden term" }).click();
    await expect(hidden).toBeVisible();
    await expect(hidden).toBeInViewport();
    await expect(page.locator('.callout[data-callout="example"] .callout-fold')).toHaveAttribute(
      "aria-expanded",
      "true",
    );
  });

  test("a note's own H1 under a different title becomes a section heading", async ({ page }) => {
    await page.goto(`${VAULT}/n/wiki/Reference/Glossary.md`);
    await expect(page.locator("main h1.title")).toHaveText("Glossary");
    await expect(page.locator("main h1")).toHaveCount(1);
    await expect(page.locator("article h2#terms")).toContainText("Terms");
  });

  test("breadcrumbs lead to folder pages", async ({ page }) => {
    await page.goto(`${VAULT}/n/wiki/Guides/Setup%2010.md`);
    const crumbs = page.getByRole("navigation", { name: "Breadcrumbs" });
    await expect(crumbs.getByRole("link")).toHaveText(["Field Guide", "All the guides"]);
    await crumbs.getByRole("link", { name: "All the guides" }).click();
    await expect(page).toHaveURL(/\/f\/wiki\/Guides$/);
    await expect(page.locator("main h1.title")).toHaveText("All the guides");
  });
});

test.describe("explorer", () => {
  test("is a tree with natural order, folder-note titles and arrow keys", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await openHome(page);
    const tree = page.getByRole("tree", { name: "Notes" });
    const guides = tree.getByRole("treeitem", { name: "All the guides" });
    await expect(guides).toHaveAttribute("aria-expanded", "false");
    await guides.focus();
    await page.keyboard.press("ArrowRight");
    await expect(guides).toHaveAttribute("aria-expanded", "true");
    await page.keyboard.press("ArrowRight");
    await expect(tree.getByRole("treeitem", { name: "Getting started" })).toBeFocused();
    const items = tree.locator('[role="treeitem"][aria-level="2"]');
    await expect(items).toHaveText(["Getting started", "Setup 9", "Setup 10"]);
    await page.keyboard.press("ArrowLeft");
    await expect(guides).toBeFocused();
    await page.keyboard.press("ArrowLeft");
    await expect(guides).toHaveAttribute("aria-expanded", "false");
    // The open state is remembered.
    await page.keyboard.press("ArrowRight");
    await page.reload();
    await expect(page.getByRole("treeitem", { name: "All the guides" })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
  });

  test("closes the folder that holds the page shown", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(`${VAULT}/n/wiki/Guides/Setup%2010.md`);
    await expect(page.locator("main h1.title")).toHaveText("Setup 10");
    const tree = page.getByRole("tree", { name: "Notes" });
    const guides = tree.getByRole("treeitem", { name: "All the guides" });
    await expect(guides).toHaveAttribute("aria-expanded", "true");
    await guides.locator(".chevron").click();
    await expect(guides).toHaveAttribute("aria-expanded", "false");
    await expect(page).toHaveURL(/Setup%2010\.md$/);
    await guides.focus();
    await page.keyboard.press("ArrowRight");
    await expect(guides).toHaveAttribute("aria-expanded", "true");
    await page.keyboard.press("ArrowLeft");
    await expect(guides).toHaveAttribute("aria-expanded", "false");

    // On the folder's own page, too.
    await page.goto(`${VAULT}/f/wiki/Guides`);
    await expect(guides).toHaveAttribute("aria-expanded", "true");
    await guides.focus();
    await page.keyboard.press("ArrowLeft");
    await expect(guides).toHaveAttribute("aria-expanded", "false");
  });

  test("pages a large folder and keeps the keyboard quick", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await openHome(page);
    const tree = page.getByRole("tree", { name: "Notes" });
    const archive = tree.getByRole("treeitem", { name: "Archive" });
    await archive.focus();
    await page.keyboard.press("ArrowRight");
    const entries = tree.locator('[role="treeitem"][aria-level="2"]');
    await expect(entries).toHaveCount(101);
    const more = tree.getByRole("treeitem", { name: "Show 100 more (of 150)" });
    await more.focus();
    await page.keyboard.press("Enter");
    await expect(entries).toHaveCount(201);
    await expect(tree.getByRole("treeitem", { name: "Entry 101", exact: true })).toBeFocused();
    await tree.getByRole("treeitem", { name: "Show 50 more (of 50)" }).click();
    await expect(entries).toHaveCount(250);
    // The page shown is always among the rows, however deep in the folder.
    await page.goto(`${VAULT}/n/wiki/Archive/Entry%20240.md`);
    await expect(tree.getByRole("treeitem", { name: "Entry 240", exact: true })).toHaveAttribute(
      "aria-current",
      "page",
    );
  });

  test("opens folder pages that list what the folder holds", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(`${VAULT}/f/wiki/Guides`);
    await expect(page.locator("main h1.title")).toHaveText("All the guides");
    await expect(page.locator("main article")).toContainText("Every guide, in reading order.");
    await expect(page.locator(".pages a")).toHaveText(["Getting started", "Setup 9", "Setup 10"]);
    await expect(page.getByRole("treeitem", { name: "All the guides" })).toHaveAttribute(
      "aria-current",
      "page",
    );
  });
});

test.describe("pages that are not there", () => {
  test("a missing note and a missing address show the 404 page", async ({ page }) => {
    await page.goto(`${VAULT}/n/Nope.md`);
    await expect(page.locator("main h1")).toHaveText("Not found");
    expect(await axe(page)).toEqual([]);
    await page.goto(`${VAULT}/bogus/route`);
    await expect(page.locator("main h1")).toHaveText("Page not found");
    await page.goto(`${VAULT}/f/wiki/Nowhere`);
    await expect(page.locator("main h1")).toHaveText("No such folder");
  });
});

test.describe("navigation", () => {
  test("a skip link, focus on the new page's title and an announcement", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await openHome(page);
    await page.keyboard.press("Tab");
    await expect(page.getByRole("link", { name: "Skip to content" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.locator("main#main")).toBeFocused();
    await page.getByRole("link", { name: "Getting started" }).first().click();
    await expect(page.locator("main h1.title")).toHaveText("Getting started");
    await expect(page.locator("main h1.title")).toBeFocused();
    // The focused title says it: the announcer does not repeat it.
    await expect(page.locator("#route-announcer")).toHaveText("");
    await expect(page).toHaveTitle("Getting started · Field Guide");
  });

  test("the skip link stays on the page after a client navigation", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await openHome(page);
    await page.locator("article").getByRole("link", { name: "Glossary" }).click();
    await expect(page.locator("main h1.title")).toHaveText("Glossary");
    await page.getByRole("link", { name: "Skip to content" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("main#main")).toBeFocused();
    await expect(page).toHaveURL(/Glossary\.md$/);
    await expect(page.locator("main h1.title")).toHaveText("Glossary");
  });

  test("going back restores where the page was scrolled", async ({ page }) => {
    await page.setViewportSize({ width: 900, height: 400 });
    await openHome(page);
    await page.evaluate(() => window.scrollTo(0, 500));
    // The position is kept once scrolling settles.
    await expect
      .poll(() => page.evaluate(() => (history.state as { scrollY?: number } | null)?.scrollY))
      .toBe(500);
    await page.locator("article").getByRole("link", { name: "Glossary" }).click();
    await expect(page.locator("main h1.title")).toHaveText("Glossary");
    expect(await page.evaluate(() => window.scrollY)).toBe(0);
    await page.goBack();
    await expect(page.locator("main h1.title")).toHaveText("Home");
    await expect.poll(() => page.evaluate(() => Math.round(window.scrollY))).toBeGreaterThan(400);
  });

  test("a reload comes back to where the page was scrolled", async ({ page }) => {
    await page.setViewportSize({ width: 900, height: 400 });
    await openHome(page);
    await page.evaluate(() => window.scrollTo(0, 500));
    await expect
      .poll(() => page.evaluate(() => (history.state as { scrollY?: number } | null)?.scrollY))
      .toBe(500);
    await page.reload();
    await expect(page.locator("main h1.title")).toHaveText("Home");
    await expect.poll(() => page.evaluate(() => Math.round(window.scrollY))).toBe(500);
  });
});

test.describe("phone", () => {
  test("switches between wiki and hub and opens the explorer as a drawer", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 800 });
    await openHome(page);
    const switcher = page.getByRole("navigation", { name: "Wiki, hub or work" });
    await expect(switcher.getByRole("link", { name: "Wiki" })).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("tree", { name: "Notes" })).toBeHidden();
    const menu = page.getByRole("button", { name: "Open folders and pages" });
    await menu.click();
    await expect(page.getByRole("tree", { name: "Notes" })).toBeVisible();
    expect(await axe(page)).toEqual([]);
    await page.keyboard.press("Escape");
    await expect(page.getByRole("tree", { name: "Notes" })).toBeHidden();
    await expect(menu).toBeFocused();
    await switcher.getByRole("link", { name: "Hub" }).click();
    await expect(page).toHaveURL(/\/hub\/needs-me$/);
    await expect(switcher.getByRole("link", { name: "Hub" })).toHaveAttribute("aria-current", "page");
    await switcher.getByRole("link", { name: "Work" }).click();
    await expect(page).toHaveURL(/\/work$/);
    await expect(switcher.getByRole("link", { name: "Work" })).toHaveAttribute("aria-current", "page");
  });
});

test.describe("work", () => {
  test("lists task notes with counts and filters kept across reloads", async ({ page }) => {
    const problems = watchConsole(page);
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(`${VAULT}/work`);
    await expect(page.locator("main h1")).toHaveText("Work");
    await expect(page.locator(".counts")).toHaveText("1 open · 1 closed");
    const items = page.locator("ul.items > li > a");
    await expect(items).toHaveText(["Ship the guide"]);
    await expect(page.locator("ul.items .meta").first()).toContainText("Field Guide");
    await expect(page.locator("ul.items .meta").first()).toContainText("Mara");
    const filters = page.getByRole("form", { name: "Filter work" });
    await filters.getByLabel("Show").selectOption("all");
    await expect(items).toHaveText(["Print the maps", "Ship the guide"]);
    await filters.getByLabel("Project").selectOption("Logistics");
    await expect(items).toHaveText(["Print the maps"]);
    await expect(page.locator(".counts")).toHaveText("0 open · 1 closed");
    expect(await axe(page)).toEqual([]);
    await page.reload();
    await expect(page.getByRole("form", { name: "Filter work" }).getByLabel("Project")).toHaveValue(
      "Logistics",
    );
    await expect(items).toHaveText(["Print the maps"]);
    // Needs me narrows to tasks with asks waiting for the reader; none wait here.
    await page.getByRole("form", { name: "Filter work" }).getByLabel("Needs me").check();
    await expect(page.getByText("No task note you can read matches.")).toBeVisible();
    expect(problems.filter((problem) => !problem.includes("404"))).toEqual([]);
  });

  test("opens a task's item page with the rendered note and its threads", async ({ page }) => {
    const problems = watchConsole(page);
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(`${VAULT}/work`);
    await expect(page.locator("ul.items .meta").first()).toContainText("1 threads");
    await page.getByRole("link", { name: "Ship the guide" }).click();
    await expect(page).toHaveURL(/\/work\/ship-guide$/);
    await expect(page.locator("main h1").first()).toHaveText("Ship the guide");
    await expect(page.locator("main article.prose")).toContainText("Publish the field guide");
    await expect(page.locator("main article.prose")).toContainText("drafted the outline");
    const threads = page.getByRole("region", { name: "Threads" });
    await expect(threads.getByRole("heading", { name: /Guide review/ })).toBeVisible();
    await expect(threads).toContainText("Release day #public [[Home]]");
    expect(await axe(page)).toEqual([]);
    // "Add to Log" is for people: this loopback connection is not one, so the hub refuses and
    // the note keeps its log as it was.
    await threads.getByRole("button", { name: "Add to Log" }).click();
    await expect(threads.locator(".logged")).toContainText("only a person");
    await page.reload();
    await expect(page.locator("main article.prose")).not.toContainText("Release day");
    expect(problems.filter((problem) => !problem.includes("403"))).toEqual([]);
    await page.goto(`${VAULT}/work/no-such-task`);
    await expect(page.getByText("There is no task note with this slug you can read.")).toBeVisible();
  });
});

test.describe("drawer", () => {
  test("takes focus to the page's row and leaves the page behind inert", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 800 });
    await page.goto(`${VAULT}/n/wiki/Guides/Setup%2010.md`);
    await expect(page.locator("main h1.title")).toHaveText("Setup 10");
    await page.getByRole("button", { name: "Open folders and pages" }).click();
    const row = page.getByRole("treeitem", { name: "Setup 10" });
    await expect(row).toBeFocused();
    await expect(page.locator("main#main")).toHaveAttribute("inert", "");
    const box = await row.boundingBox();
    expect(box?.height ?? 0).toBeGreaterThanOrEqual(32);
    const chevron = await page.getByRole("treeitem", { name: "All the guides" }).locator(".chevron").boundingBox();
    expect(Math.min(chevron?.width ?? 0, chevron?.height ?? 0)).toBeGreaterThanOrEqual(32);
    await page.keyboard.press("Escape");
    await expect(page.locator("main#main")).not.toHaveAttribute("inert", "");
  });
});

for (const scheme of SCHEMES) {
  for (const width of WIDTHS) {
    test(`is accessible and looks right at ${width} px, ${scheme}`, async ({ page }) => {
      const problems = watchConsole(page);
      await page.emulateMedia({ colorScheme: scheme, reducedMotion: "reduce" });
      await page.setViewportSize({ width, height: 900 });
      for (const [name, path, title] of [
        ["note", `${VAULT}/`, "Home"],
        ["folder", `${VAULT}/f/wiki/Guides`, "All the guides"],
      ] as const) {
        await page.goto(path);
        await expect(page.locator("main h1.title")).toHaveText(title);
        await page.screenshot({
          path: `test-results/screenshots/${name}-${width}-${scheme}.png`,
          fullPage: true,
        });
        expect(await axe(page)).toEqual([]);
      }
      expect(problems).toEqual([]);
    });
  }
}
