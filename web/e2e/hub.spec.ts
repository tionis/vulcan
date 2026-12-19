// The hub's inbox and thread pages end to end: opening a thread marks it
// read. The tests read the hub as the loopback listener's connection (a
// bearer client, so bodies come without the web session's `body_html`); a
// second session of it posts, so its posts are unread for them.
import { expect, test, type APIRequestContext } from "@playwright/test";

const VAULT = "default";

async function hubCall(
  request: APIRequestContext,
  baseURL: string | undefined,
  route: string,
  body: unknown,
  session?: string,
): Promise<{ thread: { id: string } }> {
  const url = new URL(`../hub/api/${route}`, baseURL);
  url.searchParams.set("vault", VAULT);
  if (session) url.searchParams.set("session", session);
  const response = await request.post(url.href, { data: body });
  expect(response.status(), await response.text()).toBe(200);
  return (await response.json()) as { thread: { id: string } };
}

test("opening a thread marks it read and leaves the others unread", async ({ page, request, baseURL }) => {
  const problems: string[] = [];
  page.on("pageerror", (error) => problems.push(error.message));
  // Unique titles: a reused listener keeps the hub between runs.
  const run = Date.now().toString(36);
  const standup = `Standup ${run}`;
  const other = `Other ${run}`;
  await hubCall(request, baseURL, "subscribe", { topics: ["standup"] });
  await hubCall(
    request,
    baseURL,
    "post",
    { to: "topic:standup", title: standup, body: "Done:\n\n- **shipped** the fix\n\nNext?", expects_reply: true },
    "bot",
  );
  await hubCall(request, baseURL, "post", { to: "topic:standup", title: other, body: "Later." }, "bot");

  // The fixture's setup answers an ask as the listener starts, and for its five-second
  // retract window the inbox holds back everything after it: wait until the posts list.
  const listed = new URL("../hub/api/inbox/threads", baseURL);
  listed.searchParams.set("vault", VAULT);
  await expect
    .poll(async () => JSON.stringify(await (await request.get(listed.href)).json()), { timeout: 15_000 })
    .toContain(standup);

  await page.goto(`${VAULT}/hub/inbox`);
  const rows = page.locator(".thread-row");
  const standupRow = rows.filter({ hasText: standup });
  await expect(standupRow).toHaveCount(1);
  await expect(rows.filter({ hasText: other })).toHaveCount(1);
  await expect(standupRow.locator(".question")).toContainText("shipped");

  await standupRow.getByRole("link", { name: standup }).click();
  await expect(page.locator("main h1")).toHaveText(standup);
  await expect(page.locator(".post").first()).toContainText("shipped");

  await page.goBack();
  await expect(page).toHaveURL(/\/hub\/inbox$/);
  await expect(rows.filter({ hasText: other })).toHaveCount(1);
  await expect(rows.filter({ hasText: standup })).toHaveCount(0);

  // And it stays read after a reload.
  await page.reload();
  await expect(rows.filter({ hasText: other })).toHaveCount(1);
  await expect(rows.filter({ hasText: standup })).toHaveCount(0);
  expect(problems).toEqual([]);
});
