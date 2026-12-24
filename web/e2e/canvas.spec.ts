// The canvas view end to end (roadmap 18.5): a JSON Canvas from the
// fixture vault listed in the explorer and drawn read-only, with rendered
// text, a resolved note, an unavailable file, a link and labelled edges;
// panning and zooming; and no console or CSP errors on the way.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

const VAULT = "default";
const CANVAS = `${VAULT}/c/wiki/Maps/Field%20map.canvas`;

function watchConsole(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(message.text());
  });
  page.on("pageerror", (error) => problems.push(error.message));
  return problems;
}

test.describe("canvas", () => {
  test("is listed in the explorer and opens in the canvas view", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(`${VAULT}/`);
    const tree = page.getByRole("tree", { name: "Notes" });
    await tree.getByRole("treeitem", { name: "Maps" }).locator(".chevron").click();
    const row = tree.getByRole("treeitem", { name: /Field map/ });
    await expect(row.locator(".kind")).toHaveText("canvas");
    await row.click();
    await expect(page).toHaveURL(/\/c\/wiki\/Maps\/Field%20map\.canvas$/);
    await expect(page.locator("main h1")).toHaveText("Field map");
    await expect(row).toHaveAttribute("aria-current", "page");
  });

  test("draws its nodes and edges, and follows a file node to its note", async ({ page }) => {
    const problems = watchConsole(page);
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(CANVAS);
    const region = page.getByRole("region", { name: "Canvas Field map" });
    await expect(region).toBeVisible();
    await expect(page.locator(".controls")).toContainText("5 cards · 2 connections");

    const intro = region.locator('[data-node="intro"]');
    await expect(intro.locator("h2")).toContainText("Start here");
    await expect(intro.getByRole("link", { name: "Getting started" })).toHaveAttribute(
      "href",
      /\/n\/wiki\/Guides\/Getting%20started\.md$/,
    );
    const guide = region.locator('[data-node="guide"]');
    await expect(guide.locator(".file-title")).toHaveText("Getting started › Install");
    await expect(guide).toContainText("Install the tools.");
    await expect(guide).not.toContainText("Configure them.");
    await expect(region.locator('[data-node="gone"]')).toContainText("Not available");
    const link = region.locator('[data-node="site"] a');
    await expect(link).toHaveText("jsoncanvas.org");
    await expect(link).toHaveAttribute("target", "_blank");
    await expect(region.locator('[data-node="area"] .group-label')).toHaveText("Getting going");
    await expect(region.locator("[data-edge]")).toHaveCount(2);
    await expect(region.locator(".edge-label")).toHaveText(["then"]);

    const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa"]).analyze();
    expect(results.violations.map((each) => `${each.id}: ${each.help}`)).toEqual([]);

    await guide.locator(".file-title").click();
    await expect(page).toHaveURL(/\/n\/wiki\/Guides\/Getting%20started\.md$/);
    await expect(page.locator("main h1.title")).toHaveText("Getting started");
    expect(problems).toEqual([]);
  });

  test("pans by dragging and zooms with the buttons and the keyboard", async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto(CANVAS);
    const region = page.getByRole("region", { name: "Canvas Field map" });
    const world = region.locator(".world");
    await expect(region.locator('[data-node="intro"]')).toBeVisible();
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
    await page.keyboard.press("+");
    await expect(zoom).not.toHaveText(fitted ?? "");
  });

  test("a missing canvas says so", async ({ page }) => {
    await page.goto(`${VAULT}/c/wiki/Nowhere.canvas`);
    await expect(page.locator("main .error")).toHaveText(
      "There is no canvas wiki/Nowhere.canvas you can read in this vault.",
    );
  });
});
