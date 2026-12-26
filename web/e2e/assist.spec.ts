// The co-editing editor's assistance end to end (roadmap 14.1,
// docs/specs/web-app.md §6, §8): link, heading and tag completion from the
// server, the live preview of unsaved text, and the properties form, whose
// edit reaches a second editor through the shared document. axe and no
// console or CSP errors. Every test makes its own note, so the fixture's
// stay as the other specs expect them.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type APIRequestContext, type Browser, type BrowserContext, type Page } from "@playwright/test";

const VAULT = "default";

/** A name no earlier run used, for a listener reused between runs. */
const unique = (name: string): string => `${name} ${Date.now().toString(36)}`;

let made: string[] = [];

async function create(request: APIRequestContext, path: string, body: string): Promise<void> {
  made.push(path);
  const response = await request.post(`api/${VAULT}/notes/create`, { data: { path, body } });
  expect(response.status(), await response.text()).toBe(200);
}

test.beforeEach(() => {
  made = [];
});

test.afterEach(async ({ request }) => {
  for (const path of made) {
    await request.post(`api/${VAULT}/notes/delete`, { data: { path } });
  }
});

function watchConsole(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error" && !/WebSocket/.test(message.text())) problems.push(message.text());
  });
  page.on("pageerror", (error) => problems.push(error.message));
  return problems;
}

async function openEditor(
  browser: Browser,
  path: string,
): Promise<{ context: BrowserContext; page: Page; problems: string[] }> {
  const context = await browser.newContext({ viewport: { width: 1400, height: 900 } });
  const page = await context.newPage();
  const problems = watchConsole(page);
  await page.goto(`${VAULT}/e/${path.split("/").map(encodeURIComponent).join("/")}`);
  await expect(page.getByRole("status")).toHaveText("Saved");
  return { context, page, problems };
}

const editor = (page: Page) => page.locator(".cm-content");
const tooltip = (page: Page) => page.locator(".cm-tooltip-autocomplete");

/**
 * Accepts the selected completion once it is `label`. CodeMirror ignores a
 * key within 75 ms of the list changing (its `interactionDelay`), which a
 * person never hits but a test does.
 */
async function accept(page: Page, label: string): Promise<void> {
  await expect(tooltip(page).locator("li[aria-selected]")).toContainText(label);
  await page.waitForTimeout(150);
  await page.keyboard.press("Enter");
}

async function typeAtEnd(page: Page, text: string): Promise<void> {
  await editor(page).click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.type(text);
}

const NOTE = "---\nstatus: draft\ntags:\n  - fieldwork\n---\n# Draft\n\nStart.\n";

test("completes links, headings and tags from the server", async ({ browser, request }) => {
  const path = `Assist/${unique("Complete")}.md`;
  await create(request, path, NOTE);
  const one = await openEditor(browser, path);
  await typeAtEnd(one.page, "\nSee [[Getting st");
  await accept(one.page, "Getting started");
  await expect(editor(one.page)).toContainText("See [[Getting started");

  await one.page.keyboard.type("#Conf");
  await accept(one.page, "Configure");
  await expect(editor(one.page)).toContainText("[[Getting started#Configure");

  await one.page.keyboard.type("]] and #fieldw");
  await accept(one.page, "#fieldwork");
  await expect(editor(one.page)).toContainText("and #fieldwork");
  // Plain prose asks nothing.
  await one.page.keyboard.type(" plain words");
  await expect(tooltip(one.page)).toHaveCount(0);
  expect(one.problems).toEqual([]);
  await one.context.close();
});

test("previews the unsaved text beside the editor", async ({ browser, request }) => {
  const path = `Assist/${unique("Preview")}.md`;
  await create(request, path, NOTE);
  const one = await openEditor(browser, path);
  const preview = one.page.getByRole("region", { name: /^Preview of/ });
  await expect(preview).toHaveCount(0);
  await one.page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(one.page.getByRole("button", { name: "Preview", exact: true })).toHaveAttribute("aria-pressed", "true");
  await expect(preview).toContainText("Start.");
  // The frontmatter is not part of the page.
  await expect(preview).not.toContainText("status: draft");
  await typeAtEnd(one.page, "\nLive **bold** words and [[Getting started]].");
  await expect(preview.locator("strong")).toHaveText("bold");
  await expect(preview.getByRole("link", { name: "Getting started" })).toHaveAttribute(
    "href",
    /\/n\/wiki\/Guides\/Getting%20started\.md$/,
  );
  // The choice is kept for the next editor.
  await one.page.reload();
  await expect(one.page.getByRole("status")).toHaveText("Saved");
  await expect(preview).toContainText("Live bold words");
  expect(await axeViolations(one.page)).toEqual([]);
  expect(one.problems).toEqual([]);
  await one.context.close();
});

test("a properties edit reaches a second editor through the shared text", async ({ browser, request }) => {
  const path = `Assist/${unique("Properties")}.md`;
  await create(request, path, NOTE);
  const one = await openEditor(browser, path);
  const two = await openEditor(browser, path);
  const form = one.page.getByRole("region", { name: "Properties" });
  await expect(form.getByLabel("status", { exact: true })).toHaveValue("draft");
  await expect(form.getByRole("list", { name: "tags" })).toContainText("fieldwork");

  await form.getByLabel("status", { exact: true }).fill("final");
  await form.getByLabel("status", { exact: true }).press("Tab");
  await expect(editor(two.page)).toContainText("status: final");

  await form.getByLabel("Add to tags").fill("extra");
  await form.getByLabel("Add to tags").press("Enter");
  await expect(editor(two.page)).toContainText("- extra");

  await form.getByLabel("New property").fill("reviewed");
  await form.getByRole("button", { name: "Add", exact: true }).click();
  await expect(form.getByLabel("reviewed", { exact: true })).toBeVisible();
  await expect(editor(two.page)).toContainText("reviewed:");

  // Typing in the text shows in the other person's form.
  await typeAtEnd(two.page, "\nBody line.");
  await expect(editor(one.page)).toContainText("Body line.");
  await expect(form.getByLabel("status", { exact: true })).toHaveValue("final");

  await form.getByRole("button", { name: "Remove the property reviewed" }).click();
  await expect(editor(two.page)).not.toContainText("reviewed:");

  await expect(one.page.getByRole("status")).toHaveText("Saved");
  await expect
    .poll(async () => (await request.get(`api/${VAULT}/note?path=${encodeURIComponent(path)}&site=all`)).json(), {
      timeout: 15_000,
    })
    .toMatchObject({ frontmatter: { status: "final", tags: ["fieldwork", "extra"] } });
  expect(await axeViolations(one.page)).toEqual([]);
  expect(one.problems).toEqual([]);
  expect(two.problems).toEqual([]);
  await one.context.close();
  await two.context.close();
});

async function axeViolations(page: Page): Promise<string[]> {
  const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"]).analyze();
  return results.violations.map((each) => `${each.id}: ${each.help} (${each.nodes.map((node) => node.target).join(", ")})`);
}
