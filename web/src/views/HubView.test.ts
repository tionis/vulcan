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
  vi.stubGlobal("fetch", (input: URL | string, init?: RequestInit) => {
    const url = new URL(String(input));
    const route = url.pathname.replace(/^.*\/hub\/api\//, "");
    calls.push(`${route}${url.search}${init?.body ? ` ${String(init.body)}` : ""}`);
    // A later page is stubbed as `<route>?after=<n>`.
    const after = url.searchParams.get("after");
    const key = after === null ? route : `${route}?after=${after}`;
    const body = routes[key] ?? { error: { code: "not_found", message: key } };
    return Promise.resolve(new Response(JSON.stringify(body), { status: key in routes ? 200 : 404 }));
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

  const thread = {
    id: "t1",
    title: "Standup",
    started_for: "@owner",
    state: "open",
    posts: 2,
    participants: [],
    created_at: "2026-12-19T09:00:00Z",
    updated_at: "2026-12-19T09:00:00Z",
    last_position: 9,
  };
  const post = (id: string, position: number) => ({
    id,
    position,
    thread: "t1",
    sender: { display: "bot", grant: "bot" },
    kind: "message",
    body: id,
    priority: "normal",
    time: "2026-12-19T09:00:00Z",
  });

  it("marks a thread read through the newest post it shows and updates the count", async () => {
    // Post 9 arrived after the page was read: it is not marked.
    const calls = stubHub({
      "threads/t1": { thread, posts: [post("p5", 5), post("p7", 7)] },
      "threads/t1/read": { thread: "t1", position: 7, unread: 24 },
    });
    vault.unread = 25;
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "t", id: "t1" } });
    await settle();
    const marks = calls.filter((call) => call.startsWith("threads/t1/read?"));
    expect(marks).toHaveLength(1);
    expect(marks[0]).toMatch(/ \{"through":7\}$/);
    expect(vault.unread).toBe(24);
    expect(document.body.querySelector("h1")?.textContent).toBe("Standup");
  });

  it("marks nothing while the page is hidden, and marks once it is looked at", async () => {
    let state: DocumentVisibilityState = "hidden";
    vi.spyOn(document, "visibilityState", "get").mockImplementation(() => state);
    const calls = stubHub({
      "threads/t1": { thread, posts: [post("p7", 7)] },
      "threads/t1/read": { thread: "t1", position: 7, unread: 0 },
    });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "t", id: "t1" } });
    await settle();
    expect(calls.filter((call) => call.startsWith("threads/t1/read?"))).toHaveLength(0);
    state = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
    await settle();
    expect(calls.filter((call) => call.startsWith("threads/t1/read?"))).toHaveLength(1);
    vi.restoreAllMocks();
  });

  it("lists the inbox again when the unread count drops elsewhere", async () => {
    const calls = stubHub({
      "inbox/threads": { threads: [], position: 0, read_through: 0, unread: 0, total_threads: 0, unread_items: 2 },
    });
    vault.unread = 2;
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "inbox", id: null } });
    await settle();
    const listed = () => calls.filter((call) => call.startsWith("inbox/threads?")).length;
    expect(listed()).toBe(1);
    vault.unread = 1;
    await settle();
    expect(listed()).toBe(2);
    vault.unread = 4;
    await settle();
    expect(listed()).toBe(2);
  });

  it("shows one count and a way to clear a change left after the threads were read", async () => {
    const calls = stubHub({
      "inbox/threads": {
        threads: [],
        position: 3,
        read_through: 9,
        unread: 0,
        total_threads: 0,
        unread_items: 1,
        events: [{ position: 9, kind: "changes", time: "2026-12-19T09:00:00Z", changes: [{ path: "A.md", change: "modified" }] }],
      },
      inbox: { items: [], position: 9, next_position: 9, has_more: false, unread: 0 },
    });
    vault.unread = 25;
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "inbox", id: null } });
    await settle();
    const tabs = [...document.body.querySelectorAll("nav.tabs a")].map((tab) => tab.textContent);
    expect(tabs).toContain("Inbox (1)");
    expect(document.body.textContent).toContain("1 unread");
    expect(document.body.textContent).toContain("A.md");
    const button = [...document.body.querySelectorAll("button")].find((each) => each.textContent === "Mark these read");
    expect(button).toBeDefined();
    button?.click();
    await settle();
    expect(calls.some((call) => call.startsWith("inbox?") && call.includes("mark_read_through=9"))).toBe(true);
  });

  it("shows a long thread's later posts on request and reads them too", async () => {
    const calls = stubHub({
      "threads/t1": { thread, posts: [post("p5", 5), post("p7", 7)], next_after: 7, has_more: true },
      "threads/t1?after=7": { thread, posts: [post("p9", 9)], next_after: null, has_more: false },
      "threads/t1/read": { thread: "t1", position: 9, unread: 0 },
    });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "t", id: "t1" } });
    await settle();
    const marks = () => calls.filter((call) => call.startsWith("threads/t1/read?"));
    expect(marks().at(-1)).toMatch(/ \{"through":7\}$/);
    const more = [...document.body.querySelectorAll("button")].find(
      (button) => button.textContent === t("hub.loadMore"),
    );
    expect(more).toBeDefined();
    more?.click();
    await settle();
    expect(document.body.querySelectorAll(".post")).toHaveLength(3);
    expect(marks().at(-1)).toMatch(/ \{"through":9\}$/);
    expect(
      [...document.body.querySelectorAll("button")].some((button) => button.textContent === t("hub.loadMore")),
    ).toBe(false);
  });

  it("keeps the pages it loaded when a live change reloads the thread", async () => {
    const routes: Record<string, unknown> = {
      "threads/t1": { thread, posts: [post("p5", 5), post("p7", 7)], next_after: 7, has_more: true },
      "threads/t1?after=7": { thread, posts: [post("p9", 9)], next_after: null, has_more: false },
      "threads/t1/read": { thread: "t1", position: 9, unread: 0 },
    };
    stubHub(routes);
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "t", id: "t1" } });
    await settle();
    [...document.body.querySelectorAll("button")].find((button) => button.textContent === t("hub.loadMore"))?.click();
    await settle();
    expect(document.body.querySelectorAll(".post")).toHaveLength(3);
    // The last page was full: a new post starts a page of its own. The thread was
    // loaded to its end, so it is loaded to its end again and the post shows.
    routes["threads/t1?after=7"] = { thread, posts: [post("p9", 9)], next_after: 9, has_more: true };
    routes["threads/t1?after=9"] = { thread, posts: [post("p11", 11)], next_after: null, has_more: false };
    vault.hubEvents = [
      ...vault.hubEvents,
      { position: 11, type: "post.created", data: { thread: "t1" } } as never,
    ];
    await settle();
    expect(document.body.querySelectorAll(".post")).toHaveLength(4);
  });

  const row = (id: string, extra: Record<string, unknown> = {}) => ({
    ...thread,
    id,
    title: `Thread ${id}`,
    audience: "eric",
    starter: { display: "ops-agent", grant: "ops-agent" },
    ...extra,
  });

  it("groups threads by project, pinned first, and never says direct", async () => {
    stubHub({
      me: { human: "eric", signed_in: true },
      threads: {
        threads: [
          row("a", { project: "shop", shown_type: "report", report_kind: "bug", no_owner: true }),
          row("b"),
          row("c", { project: "infra", shown_type: "incident", waiting_on_me: true, waiting_on: "eric" }),
          row("d", { project: "shop", pinned: true }),
        ],
      },
    });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "threads", id: null } });
    await settle();
    const groups = [...document.body.querySelectorAll("details.group > summary")].map((each) => each.textContent);
    expect(groups).toEqual(["infra (1)", "shop (2)", "No project (1)"]);
    const shop = [...document.body.querySelectorAll("details.group")][1]!;
    expect([...shop.querySelectorAll(".thread-row strong")].map((each) => each.textContent)).toEqual([
      "Thread d",
      "Thread a",
    ]);
    const text = document.body.textContent ?? "";
    expect(text).toContain("infra · Incident · ops-agent → you");
    expect(text).toContain("waiting on you");
    expect(text).toContain("shop · Report · bug · ops-agent → you");
    expect(text).toContain("no owner");
    expect(text).not.toContain("direct");
    // Only the report without a task offers Make task.
    const make = [...document.body.querySelectorAll("button")].filter((each) => each.textContent === "Make task");
    expect(make).toHaveLength(1);
  });

  it("shows only what waits on the reader in Waiting on me", async () => {
    stubHub({
      me: { human: "eric" },
      threads: { threads: [row("a", { waiting_on_me: true }), row("b")] },
    });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "threads", id: null } });
    await settle();
    const select = document.body.querySelector<HTMLSelectElement>("select[aria-label=View]")!;
    select.value = "waiting";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect([...document.body.querySelectorAll(".thread-row strong")].map((each) => each.textContent)).toEqual([
      "Thread a",
    ]);
  });

  it("pins, archives and makes a task through the hub API", async () => {
    const calls = stubHub({
      me: { human: "eric" },
      threads: { threads: [row("a", { shown_type: "report" })] },
      "threads/a/meta": { thread: row("a", { pinned: true }), changes: { pinned: true } },
      "threads/a/make-task": { task: { path: "Tasks/A.md", slug: "a", title: "Thread a" }, thread: row("a") },
    });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "threads", id: null } });
    await settle();
    const click = (label: string): void =>
      [...document.body.querySelectorAll("button")].find((each) => each.textContent === label)!.click();
    click("Pin");
    await settle();
    click("Archive");
    await settle();
    click("Make task");
    await settle();
    expect(calls.filter((call) => call.startsWith("threads/a/"))).toEqual([
      'threads/a/meta?vault=v {"fields":{"pinned":true}}',
      'threads/a/meta?vault=v {"fields":{"archived":true}}',
      "threads/a/make-task?vault=v {}",
    ]);
  });

  it("says how many asks resolving withdraws, and who to whom on the thread", async () => {
    stubHub({
      me: { human: "eric" },
      "threads/t1": {
        thread: { ...thread, project: "vulcan", audience: "@dispatcher", starter: { display: "eric", grant: "w", human: "eric" } },
        posts: [post("p1", 1)],
        own_pending_asks: 2,
      },
      "threads/t1/read": { thread: "t1", position: 1, unread: 0 },
    });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "t", id: "t1" } });
    await settle();
    const text = document.body.textContent ?? "";
    expect(text).toContain("resolve (withdraws 2 of your asks)");
    expect(text).toContain("vulcan · Chat · you → @dispatcher");
    expect(text).not.toContain("direct");
  });

  it("offers Archive and Pin only to people and triage", async () => {
    stubHub({
      me: { human: null, grant: "agent@box", triage: false },
      threads: { threads: [row("a")] },
    });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "threads", id: null } });
    await settle();
    const labels = (): string[] => [...document.body.querySelectorAll(".menu-items button")].map((b) => b.textContent ?? "");
    expect(labels()).toEqual(["Rename", "Set project"]);
    unmount(mounted!);
    document.body.innerHTML = "";
    stubHub({ me: { human: null, triage: true }, threads: { threads: [row("a")] } });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "threads", id: null } });
    await settle();
    expect(labels()).toEqual(["Rename", "Set project", "Archive", "Pin"]);
  });

  it("lists resolved threads in the Resolved view", async () => {
    const calls = stubHub({ me: { human: "eric" }, threads: { threads: [row("a", { state: "resolved" })] } });
    mounted = mount(HubView, { target: document.body, props: { vaultId: "v", section: "threads", id: null } });
    await settle();
    const select = document.body.querySelector<HTMLSelectElement>("select[aria-label=View]")!;
    select.value = "resolved";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(calls.some((call) => call.startsWith("threads?") && call.includes("state=resolved"))).toBe(true);
    expect(document.body.textContent).toContain("Thread a");
  });
});
