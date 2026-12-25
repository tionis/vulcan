// Note management end to end (roadmap 14.2, docs/specs/web-app.md §8):
// creating a note from a template, moving it with the link-rewrite
// preview, deleting it with the broken-link preview, and inbox capture.
// The loopback listener's connection may write the whole vault; the
// authority checks (write paths, the remote's ceiling, same-origin
// changes) are tested through the HTTP driver in Rust. Every test makes
// its own notes, so the fixture's stay as the other specs expect them.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type APIRequestContext, type Page } from "@playwright/test";

const VAULT = "default";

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

/** A name no earlier run used, for a listener reused between runs. */
const unique = (name: string): string => `${name} ${Date.now().toString(36)}`;

/** The notes a test made, deleted after it so the other specs see the fixture as it is. */
let made: string[] = [];

async function create(request: APIRequestContext, path: string, body: string): Promise<void> {
  made.push(path);
  const response = await request.post(`api/${VAULT}/notes/create`, { data: { path, body } });
  expect(response.status(), await response.text()).toBe(200);
}

test.beforeEach(async ({ page }) => {
  made = [];
  await page.setViewportSize({ width: 1400, height: 900 });
});

test.afterEach(async ({ request }) => {
  for (const path of made) {
    // Already gone (deleted or moved by the test) is fine.
    await request.post(`api/${VAULT}/notes/delete`, { data: { path } });
  }
});

test("creates a note from a template in the folder it was opened from", async ({ page }) => {
  const problems = watchConsole(page);
  await page.goto(`${VAULT}/n/wiki/Guides/Getting%20started.md`);
  await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "New" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("New note");
  await expect(page.locator("main").getByLabel("Folder", { exact: true })).toHaveValue("wiki/Guides");
  expect(await axe(page)).toEqual([]);

  const name = unique("Standup");
  made.push(`wiki/Guides/${name}.md`);
  await page.locator("main").getByLabel("Name", { exact: true }).fill(name);
  await page.locator("main").getByLabel("Template").selectOption("Meeting.md");
  await page.locator("main").getByLabel("Text", { exact: true }).fill("Notes from the call.");
  await expect(page.getByText(`Will be created as wiki/Guides/${name}.md`)).toBeVisible();
  await page.getByRole("button", { name: "Create note" }).click();

  await expect(page).toHaveURL(new RegExp(`/n/wiki/Guides/${encodeURIComponent(name)}\\.md$`));
  await expect(page.locator("article")).toContainText("Agenda");
  await expect(page.locator("article")).toContainText("Notes from the call.");
  // The explorer takes the new page in.
  await expect(page.locator("nav.explorer")).toContainText(name);

  expect(problems).toEqual([]);

  // Creating it again is refused: a create never overwrites (the browser logs the 409).
  await page.goto(`${VAULT}/new?folder=wiki/Guides`);
  await page.locator("main").getByLabel("Name", { exact: true }).fill(name);
  await page.getByRole("button", { name: "Create note" }).click();
  await expect(page.getByRole("alert")).toContainText("already exists");
});

test("moves a note after previewing the links it rewrites", async ({ page, request }) => {
  const problems = watchConsole(page);
  const name = unique("Scratch");
  await create(request, `wiki/Guides/${name}.md`, "# Scratch\n");
  await create(request, `wiki/Guides/${name} links.md`, `See [[wiki/Guides/${name}]].\n`);

  await page.goto(`${VAULT}/n/wiki/Guides/${encodeURIComponent(name)}.md`);
  await page.getByRole("link", { name: "Move or delete" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Move or delete Scratch");
  const destination = page.locator("main").getByLabel("New path");
  await expect(destination).toHaveValue(`wiki/Guides/${name}.md`);
  await destination.fill(`wiki/Reference/${name}`);
  await page.getByRole("button", { name: "Preview" }).click();
  const preview = page.getByRole("status");
  await expect(preview).toContainText("rewrites links in 1 note you can read");
  await expect(preview).toContainText(`wiki/Guides/${name} links.md`);
  await expect(preview.locator("del")).toHaveText(`[[wiki/Guides/${name}]]`);
  expect(await axe(page)).toEqual([]);
  // Nothing moved yet.
  expect((await request.get(`api/${VAULT}/note?path=wiki/Guides/${encodeURIComponent(name)}.md`)).status()).toBe(200);

  made.push(`wiki/Reference/${name}.md`);
  await page.getByRole("button", { name: `Move to wiki/Reference/${name}.md` }).click();
  await expect(page).toHaveURL(new RegExp(`/n/wiki/Reference/${encodeURIComponent(name)}\\.md$`));
  await expect(page.locator("main h1.title")).toHaveText("Scratch");
  expect((await request.get(`api/${VAULT}/note?path=wiki/Guides/${encodeURIComponent(name)}.md`)).status()).toBe(404);
  const linking = await request.get(`api/${VAULT}/note?path=wiki/Guides/${encodeURIComponent(name)} links.md`);
  const links = ((await linking.json()) as { links: { resolved_target_path: string | null }[] }).links;
  expect(links.map((link) => link.resolved_target_path)).toEqual([`wiki/Reference/${name}.md`]);
  expect(problems).toEqual([]);
});

test("deletes a note after previewing the links it breaks", async ({ page, request }) => {
  const problems = watchConsole(page);
  const name = unique("Doomed");
  await create(request, `wiki/Guides/${name}.md`, "# Doomed\n");
  await create(request, `wiki/Guides/${name} fan.md`, `Points at [[${name}]].\n`);

  await page.goto(`${VAULT}/m/wiki/Guides/${encodeURIComponent(name)}.md`);
  const section = page.locator("section", { has: page.getByRole("heading", { name: "Delete" }) });
  await expect(section).toContainText("leaves 1 link broken in a note you can read");
  await expect(section.getByRole("link", { name: `wiki/Guides/${name} fan.md` })).toBeVisible();
  expect(await axe(page)).toEqual([]);

  await section.getByRole("button", { name: "Delete this note" }).click();
  await expect(page.locator("main h1.title")).toHaveText("Home");
  expect((await request.get(`api/${VAULT}/note?path=wiki/Guides/${encodeURIComponent(name)}.md`)).status()).toBe(404);
  expect(problems).toEqual([]);
  // Its manage page now reads as a missing note (the browser logs the 404).
  await page.goto(`${VAULT}/m/wiki/Guides/${encodeURIComponent(name)}.md`);
  await expect(page.getByText(`There is no note wiki/Guides/${name}.md you can read`)).toBeVisible();
});

test("captures into the inbox", async ({ page, request }) => {
  const problems = watchConsole(page);
  const idea = unique("an idea");
  await page.goto(`${VAULT}/new`);
  await page.locator("main").getByLabel("What to capture").fill(idea);
  await page.getByRole("button", { name: "Capture" }).click();
  const done = page.getByRole("status");
  await expect(done).toHaveText("Added to Inbox.md.");
  await expect(page.locator("main").getByLabel("What to capture")).toHaveValue("");
  const inbox = await request.get(`api/${VAULT}/note?path=Inbox.md`);
  expect(((await inbox.json()) as { html: string }).html).toContain(idea);
  await done.getByRole("link").click();
  await expect(page.locator("article")).toContainText(idea);
  expect(problems).toEqual([]);
});

test("refuses a change from another origin", async ({ request }) => {
  const response = await request.post(`api/${VAULT}/inbox`, {
    data: { text: "from elsewhere" },
    headers: { origin: "https://evil.example" },
  });
  // The listener turns a foreign origin away before the change check.
  expect([401, 403]).toContain(response.status());
});
