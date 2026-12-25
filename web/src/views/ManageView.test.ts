// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import ManageView from "./ManageView.svelte";
import NewNoteView from "./NewNoteView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

interface Call {
  route: string;
  body: Record<string, unknown> | null;
}

/** Answers the app API by route with `answers`, recording every call. */
function stubApi(answers: Record<string, (body: Record<string, unknown> | null) => [number, unknown]>): Call[] {
  const calls: Call[] = [];
  vi.stubGlobal("fetch", async (input: URL | string, init?: RequestInit) => {
    const route = new URL(String(input)).pathname.replace(/^.*\/api\/[^/]+\//, "");
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : null;
    calls.push({ route, body });
    const [status, answer] = answers[route]?.(body) ?? [404, { error: { code: "not_found", message: "no" } }];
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

const note = { path: "Projects/Alpha.md", title: "Alpha", content_hash: "h1" };

function input(name: string, value: string): void {
  const field = document.querySelector<HTMLInputElement>(`[name="${name}"]`)!;
  field.value = value;
  field.dispatchEvent(new Event("input", { bubbles: true }));
  field.dispatchEvent(new Event("change", { bubbles: true }));
}

describe("ManageView", () => {
  it("previews the links a delete breaks and deletes with the hash it read", async () => {
    const calls = stubApi({
      note: () => [200, note],
      "notes/delete": (body) => [
        200,
        {
          path: note.path,
          dry_run: body?.dry_run === true,
          deleted: body?.dry_run !== true,
          backlink_count: 1,
          backlinks: [{ source_path: "Home.md", raw_text: "[[Alpha]]", link_kind: "wikilink", display_text: null }],
        },
      ],
    });
    mounted = mount(ManageView, { target: document.body, props: { vaultId: "v", path: note.path } });
    await settled();
    expect(document.body.textContent).toContain("leaves 1 link broken");
    expect(document.body.textContent).toContain("Home.md");
    const button = [...document.querySelectorAll("button")].find((each) => each.textContent?.includes("Delete this note"))!;
    button.click();
    await settled();
    const applied = calls.filter((call) => call.route === "notes/delete");
    expect(applied.map((call) => call.body)).toEqual([
      { path: note.path, dry_run: true },
      { path: note.path, expected_hash: "h1" },
    ]);
  });

  it("moves only after previewing the rewrites for that destination", async () => {
    const calls = stubApi({
      note: () => [200, note],
      "notes/delete": () => [403, { error: { code: "permission_denied", message: "no destructive" } }],
      "notes/move": (body) => [
        200,
        {
          dry_run: body?.dry_run === true,
          source_path: note.path,
          destination_path: "Done/Alpha.md",
          rewritten_files: [{ path: "Home.md", changes: [{ before: "[[Projects/Alpha]]", after: "[[Done/Alpha]]" }] }],
        },
      ],
    });
    mounted = mount(ManageView, { target: document.body, props: { vaultId: "v", path: note.path } });
    await settled();
    // A refused delete says why instead of offering the button.
    expect(document.body.textContent).toContain("Cannot delete: no destructive");
    input("destination", "Done/Alpha");
    document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settled();
    expect(document.body.textContent).toContain("rewrites links in 1 note");
    expect(document.querySelector("del")?.textContent).toBe("[[Projects/Alpha]]");
    const apply = [...document.querySelectorAll("button")].find((each) => each.textContent?.includes("Move to"))!;
    apply.click();
    await settled();
    expect(calls.filter((call) => call.route === "notes/move").map((call) => call.body)).toEqual([
      { path: note.path, destination: "Done/Alpha.md", dry_run: true },
      { path: note.path, destination: "Done/Alpha.md" },
    ]);
  });

  it("shows a note the reader may not read as missing", async () => {
    stubApi({});
    mounted = mount(ManageView, { target: document.body, props: { vaultId: "v", path: "Private/Secret.md" } });
    await settled();
    expect(document.body.textContent).toContain("There is no note Private/Secret.md you can read");
  });
});

describe("NewNoteView", () => {
  it("creates a note with a template and captures into the inbox", async () => {
    const calls = stubApi({
      templates: () => [200, { templates: [{ name: "Meeting.md", source: "obsidian", path: "Templates/Meeting.md" }] }],
      "notes/create": (body) => [200, { path: body?.path }],
      inbox: () => [200, { path: "Inbox.md", appended: true }],
    });
    mounted = mount(NewNoteView, { target: document.body, props: { vaultId: "v", folder: "Projects" } });
    await settled();
    expect(document.querySelector<HTMLInputElement>('[name="folder"]')!.value).toBe("Projects");
    input("name", "Gamma");
    input("template", "Meeting.md");
    await settled();
    expect(document.body.textContent).toContain("Will be created as Projects/Gamma.md");
    document.querySelectorAll("form")[0]!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settled();
    expect(calls.find((call) => call.route === "notes/create")?.body).toEqual({
      path: "Projects/Gamma.md",
      template: "Meeting.md",
    });

    input("capture", "an idea");
    await settled();
    document.querySelectorAll("form")[1]!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settled();
    expect(calls.find((call) => call.route === "inbox")?.body).toEqual({ text: "an idea" });
    expect(document.querySelector('[role="status"]')?.textContent).toContain("Added to Inbox.md.");
  });
});
