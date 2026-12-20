// Threads grouped by project, the row menu and Make task end to end
// (docs/specs/hub-rethink.md §9.3). Make task writes a task note into the
// fixture vault, so this file sorts after the Work tests in shell.spec.ts,
// which count the vault's task notes. Being last, it first waits for the
// listener's request slots: event streams of closed pages hold theirs until
// the next keepalive (15 s), and the suite's earlier pages can fill all 64.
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

/** Waits until a burst of requests is admitted, none refused for the request limit. */
async function slotsFree(request: APIRequestContext, baseURL: string | undefined): Promise<void> {
  const me = new URL("api/me", baseURL).href;
  await expect
    .poll(
      async () => {
        const statuses = await Promise.all(
          Array.from({ length: 16 }, async () => (await request.get(me)).status()),
        );
        return statuses.every((status) => status !== 503);
      },
      { timeout: 30_000, intervals: [1_000] },
    )
    .toBe(true);
}

test("Threads groups by project and Make task links a task note", async ({ page, request, baseURL }) => {
  const problems: string[] = [];
  page.on("pageerror", (error) => problems.push(error.message));
  await slotsFree(request, baseURL);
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

  // Pinning from the menu puts the thread first.
  await page.locator(".menu summary").click();
  await page.getByRole("button", { name: "Pin" }).click();
  await expect(page.locator("main")).toContainText("pinned");
  expect(problems).toEqual([]);
});
