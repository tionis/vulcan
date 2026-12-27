// Co-editing end to end (roadmap 14.1, 16.5; docs/design/web-coediting.md
// §13): two browser contexts typing into one note, an outside write while
// it is open, going offline and back, the listener killed and restarted,
// a reader who sees edits and cannot type, a note HedgeDoc holds, axe, and
// no console or CSP errors. The spec runs its own listener over a copy of
// the fixture vault (e2e/.run-coedit/), since it kills and restarts it; the
// reader uses the sign-in project's remote (serve-signin.mjs) with service
// tokens, the only listener where two profiles share one process.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Browser, type BrowserContext, type Page } from "@playwright/test";
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const run = join(here, ".run-coedit");
const vault = join(run, "vault");
const binary = resolve(process.env.VULCAN_BIN ?? join(here, "..", "..", "target", "debug", "vulcan"));
const port = Number(process.env.E2E_COEDIT_PORT ?? 38772);
const base = `http://127.0.0.1:${port}/mcp/app/`;
// The HedgeDoc test server (hedgesync-testserver); the held-note test needs it.
const hedgedocServer = resolve(
  process.env.HEDGESYNC_TESTSERVER ?? join(here, "..", "..", "target", "hedgesync", "debug", "hedgesync-testserver"),
);
const signinPort = Number(process.env.E2E_SIGNIN_PORT ?? 38768);
const signinBase = `https://127.0.0.1:${signinPort}/mcp/app/`;

const edit = (path: string): string => `${base}default/e/${path.split("/").map(encodeURIComponent).join("/")}`;
const file = (path: string): string => readFileSync(join(vault, path), "utf8");

let listener: ChildProcess | null = null;
const helpers: ChildProcess[] = [];

async function startListener(): Promise<void> {
  listener = spawn(binary, ["--root", vault, "mcp", "--transport", "http", "--bind", `127.0.0.1:${port}`], {
    stdio: "inherit",
    env: { ...process.env, VULCAN_DEVICE_NAME: "e2e" },
  });
  for (let attempt = 0; attempt < 200; attempt++) {
    try {
      const response = await fetch(`${base}api/me`);
      if (response.ok) return;
    } catch {
      // not listening yet
    }
    await new Promise((done) => setTimeout(done, 100));
  }
  throw new Error("the co-editing listener did not start");
}

async function killListener(): Promise<void> {
  const process = listener;
  listener = null;
  if (!process || process.exitCode !== null) return;
  const exited = new Promise((done) => process.once("exit", done));
  process.kill("SIGKILL");
  await exited;
}

test.beforeAll(async () => {
  rmSync(run, { recursive: true, force: true });
  cpSync(join(here, "fixtures", "vault"), vault, { recursive: true });
  mkdirSync(join(vault, ".vulcan"), { recursive: true });
  copyFileSync(join(here, "fixtures", "config.toml"), join(vault, ".vulcan", "config.toml"));
  mkdirSync(join(vault, "Pads"), { recursive: true });
  for (const name of ["Together", "Outside", "Offline", "Restart", "Axe", "Gone", "Renamed"]) {
    writeFileSync(join(vault, "Pads", `${name}.md`), `# ${name}\n\nFirst line.\n`);
  }
  writeFileSync(join(vault, "Pads", "Big.md"), `# Big\n\n${"x".repeat((1 << 20) + 10)}\n`);
  const scan = spawnSync(binary, ["--root", vault, "scan"], { stdio: "inherit" });
  if (scan.status !== 0) throw new Error(`could not scan the co-editing vault with ${binary}`);
  await startListener();
});

test.afterAll(async () => {
  for (const helper of helpers) helper.kill("SIGTERM");
  if (listener) {
    const process = listener;
    const exited = new Promise((done) => process.once("exit", done));
    process.kill("SIGTERM");
    await exited;
  }
});

function watchConsole(page: Page): string[] {
  const problems: string[] = [];
  page.on("console", (message) => {
    // Connections cut by a killed listener or by going offline are logged by the browser.
    const cut = /WebSocket|ERR_INTERNET_DISCONNECTED|ERR_CONNECTION_REFUSED|ERR_CONNECTION_RESET|ERR_INCOMPLETE_CHUNKED_ENCODING/;
    if (message.type() === "error" && !cut.test(message.text())) {
      problems.push(message.text());
    }
  });
  page.on("pageerror", (error) => problems.push(error.message));
  return problems;
}

async function openEditor(browser: Browser, path: string): Promise<{ context: BrowserContext; page: Page; problems: string[] }> {
  const context = await browser.newContext();
  const page = await context.newPage();
  const problems = watchConsole(page);
  await page.goto(edit(path));
  await expect(page.getByRole("status")).toHaveText("Saved");
  return { context, page, problems };
}

const editor = (page: Page) => page.locator(".cm-content");

/** Types at the end of the text. */
async function typeAtEnd(page: Page, text: string): Promise<void> {
  await editor(page).click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.type(text);
}

const count = (haystack: string, needle: string): number => haystack.split(needle).length - 1;

test.describe("co-editing", () => {
  test("two people type into one note and the file holds both once", async ({ browser }) => {
    const one = await openEditor(browser, "Pads/Together.md");
    const two = await openEditor(browser, "Pads/Together.md");
    await typeAtEnd(one.page, "\nAda was here.");
    await expect(editor(two.page)).toContainText("Ada was here.");
    await typeAtEnd(two.page, "\nGrace too.");
    await expect(editor(one.page)).toContainText("Grace too.");
    // Each sees the other's cursor, named, and both are listed as present.
    await expect(one.page.locator(".cm-peer-caret")).toHaveCount(1);
    await expect(one.page.getByRole("region", { name: "Here now" }).getByRole("listitem")).toHaveCount(2);
    await expect(one.page.getByRole("status")).toHaveText("Saved");
    await one.context.close();
    await two.context.close();
    await expect.poll(() => file("Pads/Together.md"), { timeout: 15_000 }).toContain("Grace too.");
    const text = file("Pads/Together.md");
    expect(count(text, "Ada was here.")).toBe(1);
    expect(count(text, "Grace too.")).toBe(1);
    expect(one.problems).toEqual([]);
    expect(two.problems).toEqual([]);
  });

  test("a write to the file while it is open reaches both editors without losing their typing", async ({ browser }) => {
    const one = await openEditor(browser, "Pads/Outside.md");
    const two = await openEditor(browser, "Pads/Outside.md");
    await typeAtEnd(one.page, "\nTyped in the browser.");
    await expect(editor(two.page)).toContainText("Typed in the browser.");
    await expect.poll(() => file("Pads/Outside.md"), { timeout: 15_000 }).toContain("Typed in the browser.");
    writeFileSync(join(vault, "Pads", "Outside.md"), file("Pads/Outside.md").replace("# Outside\n", "# Outside\n\nAn agent's line.\n"));
    for (const page of [one.page, two.page]) {
      await expect(editor(page)).toContainText("An agent's line.");
      await expect(editor(page)).toContainText("Typed in the browser.");
    }
    await typeAtEnd(two.page, "\nAfter the agent.");
    await expect.poll(() => file("Pads/Outside.md"), { timeout: 15_000 }).toContain("After the agent.");
    const text = file("Pads/Outside.md");
    expect(count(text, "An agent's line.")).toBe(1);
    expect(count(text, "Typed in the browser.")).toBe(1);
    await one.context.close();
    await two.context.close();
  });

  test("an editor offline keeps typing and merges once when it is back", async ({ browser }) => {
    const one = await openEditor(browser, "Pads/Offline.md");
    const two = await openEditor(browser, "Pads/Offline.md");
    await one.context.setOffline(true);
    await expect(one.page.getByRole("status")).toHaveText(/^Offline/);
    await typeAtEnd(one.page, "\nWritten offline.");
    await expect(one.page.getByRole("status")).toHaveText(/Offline, \d+ unsaved changes/);
    await typeAtEnd(two.page, "\nWritten online.");
    await one.context.setOffline(false);
    await expect(one.page.getByRole("status")).toHaveText("Saved", { timeout: 20_000 });
    await expect(editor(two.page)).toContainText("Written offline.");
    await expect(editor(one.page)).toContainText("Written online.");
    await expect.poll(() => file("Pads/Offline.md"), { timeout: 15_000 }).toContain("Written offline.");
    const text = file("Pads/Offline.md");
    expect(count(text, "Written offline.")).toBe(1);
    expect(count(text, "Written online.")).toBe(1);
    await one.context.close();
    await two.context.close();
  });

  test("the listener killed while someone types comes back and loses and doubles nothing", async ({ browser }) => {
    const one = await openEditor(browser, "Pads/Restart.md");
    await typeAtEnd(one.page, "\nBefore the crash.");
    await expect(one.page.getByRole("status")).toHaveText("Saved");
    await killListener();
    await expect(one.page.getByRole("status")).toHaveText(/^Offline/);
    await typeAtEnd(one.page, "\nDuring the outage.");
    await startListener();
    await expect(one.page.getByRole("status")).toHaveText("Saved", { timeout: 30_000 });
    await expect.poll(() => file("Pads/Restart.md"), { timeout: 15_000 }).toContain("During the outage.");
    const text = file("Pads/Restart.md");
    expect(count(text, "Before the crash.")).toBe(1);
    expect(count(text, "During the outage.")).toBe(1);
    expect(one.problems).toEqual([]);
    await one.context.close();
  });

  test("an over-size note says so instead of opening", async ({ page }) => {
    await page.goto(edit("Pads/Big.md"));
    await expect(page.getByRole("alert")).toContainText("cannot be edited here");
    await expect(page.getByRole("link", { name: "Back to the note" })).toBeVisible();
  });

  test("a note deleted outside Vulcan can be recreated where it was", async ({ browser }) => {
    const one = await openEditor(browser, "Pads/Gone.md");
    await typeAtEnd(one.page, "\nKeep me.");
    await expect.poll(() => file("Pads/Gone.md"), { timeout: 15_000 }).toContain("Keep me.");
    rmSync(join(vault, "Pads", "Gone.md"));
    // After the rename grace (10 s) finds no note holding its text.
    await expect(one.page.getByRole("heading", { name: "The note is gone" })).toBeVisible({ timeout: 20_000 });
    await expect(one.page.getByRole("status")).toContainText("moved or deleted outside Vulcan");
    await one.page.getByRole("button", { name: "Recreate here" }).click();
    await expect(one.page.getByRole("status")).toHaveText("Saved");
    await typeAtEnd(one.page, "\nAfter recreating.");
    await expect.poll(() => (existsSync(join(vault, "Pads", "Gone.md")) ? file("Pads/Gone.md") : ""), {
      timeout: 15_000,
    }).toContain("After recreating.");
    expect(count(file("Pads/Gone.md"), "Keep me.")).toBe(1);
    await one.context.close();
  });

  test("a note renamed outside Vulcan takes its editor along", async ({ browser }) => {
    const one = await openEditor(browser, "Pads/Renamed.md");
    await typeAtEnd(one.page, "\nBefore the rename.");
    await expect.poll(() => file("Pads/Renamed.md"), { timeout: 15_000 }).toContain("Before the rename.");
    await expect(one.page.getByRole("status")).toHaveText("Saved");
    mkdirSync(join(vault, "Pads", "Done"), { recursive: true });
    renameSync(join(vault, "Pads", "Renamed.md"), join(vault, "Pads", "Done", "Renamed.md"));
    await expect(one.page).toHaveURL(/Pads\/Done\/Renamed/, { timeout: 15_000 });
    await expect(one.page.getByRole("status")).toHaveText("Saved");
    await expect(editor(one.page)).toContainText("Before the rename.");
    await typeAtEnd(one.page, "\nAfter the rename.");
    await expect.poll(() => file("Pads/Done/Renamed.md"), { timeout: 15_000 }).toContain("After the rename.");
    expect(existsSync(join(vault, "Pads", "Renamed.md"))).toBe(false);
    expect(one.problems).toEqual([]);
    await one.context.close();
  });

  test("passes axe with someone else present", async ({ browser }) => {
    const one = await openEditor(browser, "Pads/Axe.md");
    const two = await openEditor(browser, "Pads/Axe.md");
    await typeAtEnd(two.page, "\nHello.");
    await expect(one.page.locator(".cm-peer-caret")).toHaveCount(1);
    const results = await new AxeBuilder({ page: one.page }).withTags(["wcag2a", "wcag2aa"]).analyze();
    expect(results.violations).toEqual([]);
    expect(one.problems).toEqual([]);
    await one.context.close();
    await two.context.close();
  });

  test("a note HedgeDoc holds opens read-only, naming HedgeDoc but not its address", async ({ browser }) => {
    // CI builds it (ci.yml); elsewhere the test is skipped without it.
    test.skip(!existsSync(hedgedocServer) && !process.env.CI, `needs the HedgeDoc test server at ${hedgedocServer}`);
    const server = spawn(hedgedocServer, [JSON.stringify({ pad: "From HedgeDoc.\n" })], {
      stdio: ["pipe", "pipe", "inherit"],
    });
    helpers.push(server);
    const url = await new Promise<string>((done) => {
      server.stdout?.once("data", (chunk: Buffer) => done(chunk.toString().split("\n")[0]!.trim()));
    });
    writeFileSync(
      join(vault, ".vulcan", "config.toml"),
      `${readFileSync(join(here, "fixtures", "config.toml"), "utf8")}\n[integrations.hedgedoc.profiles.pad]\nserver_url = "${url}"\ncookie_store = false\n`,
    );
    writeFileSync(join(vault, "Pads", "Shared.md"), "---\nhedgedoc: pad\n---\nFrom HedgeDoc.\n");
    spawnSync(binary, ["--root", vault, "scan"], { stdio: "inherit" });
    const share = spawn(binary, ["--root", vault, "hedgedoc", "share", "Pads/Shared.md"], { stdio: "inherit" });
    helpers.push(share);
    const context = await browser.newContext();
    const page = await context.newPage();
    const problems = watchConsole(page);
    await expect(async () => {
      await page.goto(edit("Pads/Shared.md"));
      await expect(page.getByRole("status")).toHaveText("Read only: HedgeDoc is editing this note", { timeout: 2_000 });
    }).toPass({ timeout: 20_000 });
    await expect(page.locator(".cm-content")).toBeHidden();
    await expect(page.locator("main")).toContainText("From HedgeDoc.");
    expect(await page.content()).not.toContain(url);
    expect(problems).toEqual([]);
    await context.close();
  });
});

test.describe("co-editing as a reader", () => {
  test("a read-only profile sees edits live and cannot type", async ({ browser }) => {
    const tokens = join(here, ".run-signin");
    const writer = await browser.newContext({
      ignoreHTTPSErrors: true,
      extraHTTPHeaders: { Authorization: `Bearer ${readFileSync(join(tokens, "agent-token"), "utf8").trim()}` },
    });
    const reader = await browser.newContext({
      ignoreHTTPSErrors: true,
      extraHTTPHeaders: { Authorization: `Bearer ${readFileSync(join(tokens, "reader-token"), "utf8").trim()}` },
    });
    const path = `${signinBase}e2e/e/wiki/Reference/Glossary.md`;
    const writing = await writer.newPage();
    await writing.goto(path);
    await expect(writing.getByRole("status")).toHaveText("Saved");
    const reading = await reader.newPage();
    const problems = watchConsole(reading);
    await reading.goto(path);
    await expect(reading.getByRole("status")).toHaveText(/^Read only: your access/);
    await typeAtEnd(writing, "\nSeen by the reader.");
    await expect(editor(reading)).toContainText("Seen by the reader.");
    await editor(reading).click({ force: true });
    await reading.keyboard.type("nope");
    await expect(editor(reading)).not.toContainText("nope");
    await expect(editor(reading)).toHaveAttribute("contenteditable", "false");
    expect(problems).toEqual([]);
    await writer.close();
    await reader.close();
  });
});
