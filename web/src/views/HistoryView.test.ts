// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import HistoryView from "./HistoryView.svelte";
import ChangesView from "./ChangesView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

interface Call {
  route: string;
  query: URLSearchParams;
  body: Record<string, unknown> | null;
}

type Answer = (call: Call) => [number, unknown];

/** Answers the app API by route with `answers`, recording every call. */
function stubApi(answers: Record<string, Answer>): Call[] {
  const calls: Call[] = [];
  vi.stubGlobal("fetch", async (input: URL | string, init?: RequestInit) => {
    const url = new URL(String(input));
    const route = url.pathname.replace(/^.*\/api\/[^/]+\//, "");
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : null;
    const call = { route, query: url.searchParams, body };
    calls.push(call);
    const [status, answer] = answers[route]?.(call) ?? [404, { error: { code: "not_found", message: "no" } }];
    return new Response(JSON.stringify(answer), { status });
  });
  return calls;
}

async function settled(): Promise<void> {
  for (let round = 0; round < 10; round++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
  flushSync();
}

const PATH = "Projects/Alpha.md";
const note = { path: PATH, title: "Alpha", content_hash: "h1" };

const entry = (commit: string, summary: string | null, extra: Record<string, unknown> = {}) => ({
  commit: commit.repeat(40).slice(0, 40),
  short: commit.repeat(12).slice(0, 12),
  author: "Ana",
  committed_at: "2026-12-20T10:00:00+00:00",
  summary,
  redacted: summary === null,
  path: PATH,
  deleted: false,
  files: [PATH],
  ...extra,
});

const newest = entry("c", "Third");
const middle = entry("b", null);
const oldest = entry("a", "First", { path: "Drafts/Alpha.md" });

function button(text: string): HTMLButtonElement {
  return [...document.querySelectorAll("button")].find((each) => each.textContent?.includes(text))!;
}

describe("HistoryView", () => {
  it("lists the timeline page by page, hidden messages hidden, renames named", async () => {
    stubApi({
      note: () => [200, note],
      history: ({ query }) =>
        query.get("skip") === "2"
          ? [200, { path: PATH, entries: [oldest], next: null, pending: false, unavailable: null }]
          : [200, { path: PATH, entries: [newest, middle], next: 2, pending: false, unavailable: null }],
    });
    mounted = mount(HistoryView, { target: document.body, props: { vaultId: "v", path: PATH } });
    await settled();
    expect(document.querySelector("h1")?.textContent).toBe("History of Alpha");
    const items = () => [...document.querySelectorAll(".timeline > li")].map((li) => li.textContent ?? "");
    expect(items()).toHaveLength(2);
    expect(items()[1]).toContain("Message hidden");
    expect(document.body.textContent).toContain("No changes since the last commit.");
    button("Show older commits").click();
    await settled();
    expect(items()).toHaveLength(3);
    expect(items()[2]).toContain("as Drafts/Alpha.md");
    expect(document.body.textContent).not.toContain("Show older commits");
  });

  it("shows the pending change and a commit's changes side by side", async () => {
    const calls = stubApi({
      note: () => [200, note],
      history: () => [200, { path: PATH, entries: [newest, middle], next: null, pending: true, unavailable: null }],
      pending: () => [
        200,
        {
          note: PATH,
          pending: true,
          from: { ...newest, content: "# Alpha\n\nThird.\n" },
          to: { commit: null, path: PATH, content: "# Alpha\n\nFourth, unsaved.\n" },
        },
      ],
      "history/diff": () => [
        200,
        {
          note: PATH,
          from: { ...middle, content: "# Alpha\n\nSecond.\n" },
          to: { ...newest, content: "# Alpha\n\nThird.\n" },
        },
      ],
    });
    mounted = mount(HistoryView, { target: document.body, props: { vaultId: "v", path: PATH } });
    await settled();
    const pending = document.querySelector('section[aria-labelledby="pending-title"] table')!;
    expect(pending.querySelector("del")?.textContent).toContain("Third.");
    expect(pending.querySelector("ins")?.textContent).toContain("Fourth, unsaved.");
    expect(pending.querySelector("thead")?.textContent).toContain("Current file");

    document.querySelectorAll<HTMLButtonElement>(".timeline button")[0]!.click();
    await settled();
    const diff = calls.find((call) => call.route === "history/diff")!;
    expect(diff.query.get("from")).toBe(middle.commit);
    expect(diff.query.get("to")).toBe(newest.commit);
    const compared = document.querySelector('section[aria-labelledby="compare-title"] table')!;
    expect(compared.querySelector("del")?.textContent).toContain("Second.");
    expect(compared.querySelector("ins")?.textContent).toContain("Third.");
  });

  it("restores a version only after the preview, with the hash it read", async () => {
    let restored = false;
    const calls = stubApi({
      note: () => [200, note],
      history: () => [
        200,
        { path: PATH, entries: [newest, middle], next: null, pending: restored, unavailable: null },
      ],
      pending: () => [
        200,
        { note: PATH, pending: true, from: { ...newest, content: "Third.\n" }, to: { commit: null, path: PATH, content: "Second.\n" } },
      ],
      "notes/restore": ({ body }) => {
        if (body?.dry_run !== true) restored = true;
        return [200, { path: PATH, commit: middle.commit, dry_run: body?.dry_run === true, would_change: true, content_hash: "h9" }];
      },
    });
    mounted = mount(HistoryView, { target: document.body, props: { vaultId: "v", path: PATH } });
    await settled();
    document.querySelectorAll<HTMLButtonElement>(".timeline li")[1]!.querySelectorAll("button")[1]!.click();
    await settled();
    expect(document.body.textContent).toContain("Restoring replaces the note's text");
    button("Restore this version").click();
    await settled();
    expect(calls.filter((call) => call.route === "notes/restore").map((call) => call.body)).toEqual([
      { path: PATH, commit: middle.commit, dry_run: true },
      { path: PATH, commit: middle.commit, expected_hash: "h9" },
    ]);
    expect(document.querySelector(".ok")?.textContent).toContain("Restored the version");
    expect(document.querySelector('section[aria-labelledby="pending-title"] table')).not.toBeNull();
  });

  it("says why there is no history, and shows a hidden note as missing", async () => {
    stubApi({
      note: () => [200, note],
      history: () => [200, { path: PATH, entries: [], next: null, pending: false, unavailable: "git_not_permitted" }],
    });
    mounted = mount(HistoryView, { target: document.body, props: { vaultId: "v", path: PATH } });
    await settled();
    expect(document.body.textContent).toContain("does not include the vault's Git history");
    unmount(mounted);

    stubApi({});
    mounted = mount(HistoryView, { target: document.body, props: { vaultId: "v", path: "Private/Secret.md" } });
    await settled();
    expect(document.body.textContent).toContain("There is no note Private/Secret.md you can read");
  });
});

describe("ChangesView", () => {
  it("lists the readable files with uncommitted changes, notes linking to their history", async () => {
    stubApi({
      pending: () => [
        200,
        {
          files: [
            { path: "Home.md", untracked: false, exists: true },
            { path: "Projects/New.md", untracked: true, exists: true },
            { path: "Old.md", untracked: false, exists: false },
          ],
          unavailable: null,
        },
      ],
    });
    mounted = mount(ChangesView, { target: document.body, props: { vaultId: "v" } });
    await settled();
    const links = [...document.querySelectorAll("li a")].map((link) => link.getAttribute("href"));
    expect(links).toHaveLength(2);
    expect(links[0]).toContain("v/h/Home.md");
    expect(document.body.textContent).toContain("Projects/New.md · new");
    expect(document.body.textContent).toContain("Old.md · deleted");
  });
});
