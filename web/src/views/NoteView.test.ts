// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { openVault, vault } from "../lib/store.svelte";
import { allSite } from "../lib/sites";
import NoteView from "./NoteView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
  vault.id = null;
  vault.site = allSite;
});

const site = {
  name: "guide",
  title: "Field Guide",
  root: "wiki",
  home: null,
  properties: { show: [], hide: [] },
};

const note = {
  path: "wiki/Glossary.md",
  title: "Glossary",
  h1_is_title: false,
  headings: [],
  html: '<details class="callout" data-callout="example" data-callout-fold="-"><summary class="callout-title"><span class="callout-title-inner">Rare terms</span></summary><div class="callout-content"><h3 id="h-hidden-term">Hidden term</h3></div></details>',
  frontmatter: null,
  content_hash: "hash",
  diagnostics: [],
  outline: [],
  links: [],
  backlinks: [],
  info: { word_count: 2 },
};

/** Answers the app API by route; the note list waits for `release`. */
function stubApi(shown: typeof note & { drawing_href?: string } = note): { calls: string[]; release: () => void } {
  const calls: string[] = [];
  let release = (): void => {};
  const listed = new Promise<void>((resolve) => (release = resolve));
  vi.stubGlobal("fetch", async (input: URL | string) => {
    const route = new URL(String(input)).pathname.replace(/^.*\/api\//, "");
    calls.push(route);
    const respond = (body: unknown) => new Response(JSON.stringify(body), { status: 200 });
    if (route.endsWith("/notes")) {
      await listed;
      // The server computes the home over the site's pages.
      return respond({ notes: [{ path: note.path, title: note.title }], site: { ...site, home: note.path } });
    }
    if (route.endsWith("/note")) return respond(shown);
    if (route.endsWith("/history")) return respond({ entries: [] });
    return respond({ nodes: [], edges: [] });
  });
  vi.stubGlobal(
    "EventSource",
    class {
      readyState = 0;
      onopen: (() => void) | null = null;
      onerror: (() => void) | null = null;
      addEventListener(): void {}
      close(): void {}
    },
  );
  return { calls, release };
}

async function settled(): Promise<void> {
  for (let round = 0; round < 10; round++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
  flushSync();
}

describe("NoteView", () => {
  it("keeps the note it shows when the site's note list arrives after it", async () => {
    const { calls, release } = stubApi();
    openVault("default", site);
    mounted = mount(NoteView, { target: document.body, props: { vaultId: "default", path: note.path } });
    await settled();
    const fold = document.querySelector<HTMLDetailsElement>("details.callout");
    expect(fold).not.toBeNull();
    // The reader (or a fragment link) opens the callout before the list is in.
    fold!.open = true;

    release();
    await settled();

    // The site read again is the same site: the note is neither read again
    // nor shown again from blank, which would fold the callout again.
    expect(vault.site.home).toBe(note.path);
    expect(calls.filter((route) => route.endsWith("/note"))).toHaveLength(1);
    expect(document.querySelector("details.callout")).toBe(fold);
    expect(fold!.open).toBe(true);
  });

  it("offers the drawing view on a drawing note's page, and only there", async () => {
    const { release } = stubApi({ ...note, drawing_href: "/app/default/d/wiki/Glossary.md" });
    release();
    openVault("default", site);
    mounted = mount(NoteView, { target: document.body, props: { vaultId: "default", path: note.path } });
    await settled();
    const link = document.querySelector<HTMLAnchorElement>("p.drawing a");
    expect(link?.textContent).toBe("View the drawing");
    expect(link?.getAttribute("href")).toBe("/app/default/d/wiki/Glossary.md");
  });
});
