// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { vault } from "../lib/store.svelte";
import { t } from "../lib/strings";
import HubView from "./HubView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
  vault.unread = null;
});

/** Answers hub API calls by route (the path after `hub/api/`). */
function stubHub(routes: Record<string, unknown>): string[] {
  const calls: string[] = [];
  vi.stubGlobal("fetch", (input: URL | string) => {
    const url = new URL(String(input));
    const route = url.pathname.replace(/^.*\/hub\/api\//, "");
    calls.push(`${route}${url.search}`);
    const body = routes[route] ?? { error: { code: "not_found", message: route } };
    return Promise.resolve(
      new Response(JSON.stringify(body), { status: route in routes ? 200 : 404 }),
    );
  });
  return calls;
}

async function settle(): Promise<void> {
  for (let round = 0; round < 5; round++) {
    await tick();
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  flushSync();
}

describe("HubView", () => {
  it("says what a subscription does", async () => {
    stubHub({ subscriptions: { subscriptions: [] } });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "subscriptions", id: null } });
    await settle();
    expect(document.body.textContent).toContain(t("hub.subscriptions.about"));
    expect(document.body.textContent).toContain("No subscriptions.");
  });

  it("shows the Hub badge's unread count on the Inbox tab", async () => {
    stubHub({ subscriptions: { subscriptions: [] } });
    vault.unread = 25;
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "subscriptions", id: null } });
    await settle();
    const tabs = [...document.body.querySelectorAll("nav.tabs a")].map((tab) => tab.textContent);
    expect(tabs).toContain("Inbox (25)");
    vault.unread = 0;
    flushSync();
    expect([...document.body.querySelectorAll("nav.tabs a")].map((tab) => tab.textContent)).toContain("Inbox");
  });

  it("marks a thread read when it is opened and updates the unread count", async () => {
    const thread = {
      id: "t1",
      title: "Standup",
      started_for: "@owner",
      state: "open",
      posts: 1,
      participants: [],
      created_at: "2026-12-19T09:00:00Z",
      updated_at: "2026-12-19T09:00:00Z",
      last_position: 7,
    };
    const calls = stubHub({
      "threads/t1": { thread, posts: [] },
      "threads/t1/read": { thread: "t1", position: 7, unread: 24 },
    });
    vault.unread = 25;
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "t", id: "t1" } });
    await settle();
    expect(calls.some((call) => call.startsWith("threads/t1/read?"))).toBe(true);
    expect(vault.unread).toBe(24);
    expect(document.body.querySelector("main h1, h1")?.textContent).toBe("Standup");
  });
});
