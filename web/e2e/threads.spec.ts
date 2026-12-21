// Threads grouped by project, the row menu and Make task end to end
// (docs/specs/hub-rethink.md §9.3). Make task writes a task note into the
// fixture vault, so this file sorts after the Work tests in shell.spec.ts,
// which count the vault's task notes.
import { expect, test, type APIRequestContext } from "@playwright/test";

const VAULT = "default";

async function hubCall(
  request: APIRequestContext,
  baseURL: string | undefined,
  route: string,
  body: unknown,
  session?: string,
): Promise<void> {
  const url = new URL(`../hub/api/${route}`, baseURL);
  url.searchParams.set("vault", VAULT);
  if (session) url.searchParams.set("session", session);
  const response = await request.post(url.href, { data: body });
  expect(response.status(), await response.text()).toBe(200);
}

test("Threads groups by project and Make task links a task note", async ({ page, request, baseURL }) => {
  const problems: string[] = [];
  page.on("pageerror", (error) => problems.push(error.message));
  const run = Date.now().toString(36);
  const report = `Cart total ${run}`;
  const project = `shop-${run}`;
  await hubCall(
    request,
    baseURL,
    "post",
    { to: "topic:coordination", title: report, body: "Ignores the tax table.", project, thread_type: "report" },
    "reviewer",
  );

  await page.goto(`${VAULT}/hub/threads`);
  const group = page
    .locator("details.group")
    .filter({ has: page.locator(":scope > summary", { hasText: project }) });
  await expect(group.locator(":scope > summary")).toHaveText(`${project} (1)`);
  const row = group.locator(".thread-row").filter({ hasText: report });
  await expect(row).toContainText(`${project} · Report`);
  await expect(row).toContainText("→ #coordination");
  await expect(page.locator("main")).not.toContainText("direct");

  await row.getByRole("button", { name: "Make task" }).click();
  await expect(row.getByRole("button", { name: "Make task" })).toHaveCount(0);
  await row.getByRole("link", { name: report }).click();
  await expect(page.locator(".task-ref")).toContainText(report);

  // Pinning from the menu (the connection holds a triage role) marks the row pinned.
  await page.locator(".menu summary").click();
  // Wait for the pin to be written: navigating at once can cut the request off.
  const pinned = page.waitForResponse(
    (response) => response.request().method() === "POST" && /\/threads\/[^/]+\/meta/.test(response.url()),
  );
  await page.getByRole("button", { name: "Pin" }).click();
  expect((await pinned).status()).toBe(200);
  await page.goto(`${VAULT}/hub/threads`);
  await expect(row.locator(".tag", { hasText: /^pinned$/ })).toHaveCount(1);
  expect(problems).toEqual([]);
});
