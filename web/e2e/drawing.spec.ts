// The drawing view end to end (roadmap 18.8.3): an Excalidraw drawing from
// the fixture vault listed in the explorer and drawn read-only as SVG,
// with shapes, text, an arrow, a frame and an image from the drawing's own
// data; element links followed to their note; panning and zooming on the
// canvas view's surface; and no console or CSP errors on the way.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

const VAULT = "default";
const DRAWING = `${VAULT}/d/wiki/Maps/Field%20sketch.excalidraw`;

function watchConsole(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(message.text());
  });
  page.on("pageerror", (error) => problems.push(error.message));
  return problems;
}

test.describe("drawing", () => {
  test("is listed in the explorer and opens in the drawing view", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(`${VAULT}/`);
    const tree = page.getByRole("tree", { name: "Notes" });
    await tree.getByRole("treeitem", { name: "Maps" }).locator(".chevron").click();
    const row = tree.getByRole("treeitem", { name: /Field sketch/ });
    await expect(row.locator(".kind")).toHaveText("drawing");
    await row.click();
    await expect(page).toHaveURL(/\/d\/wiki\/Maps\/Field%20sketch\.excalidraw$/);
    await expect(page.locator("main h1")).toHaveText("Field sketch");
    await expect(row).toHaveAttribute("aria-current", "page");
  });

  test("draws its elements and follows an element link to its note", async ({ page }) => {
    const problems = watchConsole(page);
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(DRAWING);
    const region = page.getByRole("region", { name: "Drawing Field sketch" });
    await expect(region).toBeVisible();
    await expect(page.locator(".controls")).toContainText("8 elements");

    const order = await region
      .locator("[data-element]")
      .evaluateAll((elements) => elements.map((element) => element.getAttribute("data-element")));
    expect(order).toEqual(["frame", "start", "start-label", "step", "spec", "lost", "pin", "note"]);
    await expect(region.locator('[data-element="start"] rect')).toHaveAttribute("fill", /#drawing-fill-1\)$/);
    await expect(region.locator('[data-element="start-label"] tspan')).toHaveText(["Install first"]);
    await expect(region.locator('[data-element="note"] tspan')).toHaveText(["Bring water", "and a map"]);
    await expect(region.locator('[data-element="step"] path.head')).toHaveCount(1);
    await expect(region.locator('[data-element="frame"] .frame-name')).toHaveText("Field trip");
    // The image comes from the drawing's own data and loads under the CSP.
    const image = region.locator('[data-element="pin"] image');
    await expect(image).toHaveAttribute("href", /^data:image\/png;base64,/);

    const external = region.locator('a[data-link="spec"]');
    await expect(external).toHaveAttribute("href", "https://excalidraw.com");
    await expect(external).toHaveAttribute("target", "_blank");
    await expect(region.locator('[data-link="lost"]')).toHaveAttribute("title", "Not available");
    await expect(region.locator('a[data-link="lost"]')).toHaveCount(0);

    const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa"]).analyze();
    expect(results.violations.map((each) => `${each.id}: ${each.help}`)).toEqual([]);

    const note = region.getByRole("link", { name: "Open Getting started › Install" });
    await expect(note).toHaveAttribute("href", /\/n\/wiki\/Guides\/Getting%20started\.md$/);
    await note.click();
    await expect(page).toHaveURL(/\/n\/wiki\/Guides\/Getting%20started\.md$/);
    await expect(page.locator("main h1.title")).toHaveText("Getting started");
    expect(problems).toEqual([]);
  });

  test("pans by dragging and zooms with the buttons and the keyboard", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(DRAWING);
    const region = page.getByRole("region", { name: "Drawing Field sketch" });
    const world = region.locator(".world");
    await expect(region.locator('[data-element="start"]')).toBeAttached();
    const zoom = page.locator("output.zoom");
    const fitted = await zoom.textContent();

    const before = await world.evaluate((element) => (element as HTMLElement).style.transform);
    const box = (await region.boundingBox())!;
    await page.mouse.move(box.x + 20, box.y + box.height - 20);
    await page.mouse.down();
    await page.mouse.move(box.x + 120, box.y + box.height - 60, { steps: 5 });
    await page.mouse.up();
    const panned = await world.evaluate((element) => (element as HTMLElement).style.transform);
    expect(panned).not.toBe(before);

    await page.getByRole("button", { name: "Zoom in" }).click();
    await expect(zoom).not.toHaveText(fitted ?? "");
    await region.focus();
    await page.keyboard.press("0");
    await expect(zoom).toHaveText(fitted ?? "");
  });

  test("a missing drawing says so", async ({ page }) => {
    await page.goto(`${VAULT}/d/wiki/Nowhere.excalidraw`);
    await expect(page.locator("main .error")).toHaveText(
      "There is no drawing wiki/Nowhere.excalidraw you can read in this vault.",
    );
  });
});
