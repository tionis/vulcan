// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { vault } from "../lib/store.svelte";
import { allSite } from "../lib/sites";
import CanvasView from "./CanvasView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
  vault.id = null;
  vault.site = allSite;
});

const canvas = {
  path: "Boards/Plan.canvas",
  title: "Plan",
  site: "all",
  nodes: [
    { id: "g", type: "group", x: -40, y: -40, width: 800, height: 400, label: "Ideas", color: "4" },
    { id: "t", type: "text", x: 0, y: 0, width: 200, height: 100, text: "# Hi", html: '<h1 id="hi">Hi</h1><p>See <a href="/app/v/n/A.md">A</a></p>' },
    {
      id: "f",
      type: "file",
      x: 300,
      y: 0,
      width: 200,
      height: 150,
      file: "A.md",
      subpath: "#Goals",
      ref: { status: "note", path: "A.md", title: "Alpha", heading: "Goals", href: "/app/v/n/A.md", html: "<p>Ship it.</p>", truncated: false },
    },
    { id: "s", type: "file", x: 0, y: 200, width: 200, height: 100, file: "Private/S.md", ref: { status: "unavailable" } },
    { id: "l", type: "link", x: 300, y: 200, width: 200, height: 80, url: "https://www.example.com/page", color: "#ff0000" },
    { id: "x", type: "link", x: 300, y: 300, width: 200, height: 80, url: "javascript:alert(1)" },
  ],
  edges: [
    { id: "e1", from_node: "t", from_side: "right", from_end: "none", to_node: "f", to_side: "left", to_end: "arrow", label: "details", color: "2" },
    { id: "e2", from_node: "s", from_end: "arrow", to_node: "l", to_end: "arrow" },
  ],
};

function stubApi(body: unknown = canvas, status = 200): string[] {
  const calls: string[] = [];
  vi.stubGlobal("fetch", async (input: URL | string) => {
    const url = new URL(String(input));
    calls.push(`${url.pathname.replace(/^.*\/api\//, "")}${url.search}`);
    return new Response(JSON.stringify(body), { status });
  });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe(): void {}
      disconnect(): void {}
    },
  );
  return calls;
}

async function settled(): Promise<void> {
  for (let round = 0; round < 10; round++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
  flushSync();
}

const node = (id: string) => document.querySelector<HTMLElement>(`[data-node="${id}"]`)!;

describe("CanvasView", () => {
  it("draws every node in place, with rendered text, resolved files and edges", async () => {
    const calls = stubApi();
    mounted = mount(CanvasView, { target: document.body, props: { vaultId: "v", path: canvas.path } });
    await settled();
    expect(calls).toEqual(["v/canvas/Boards/Plan.canvas?site=all"]);
    expect(document.querySelector("h1")?.textContent).toBe("Plan");

    const text = node("t");
    expect(text.style.left).toBe("0px");
    expect(text.style.width).toBe("200px");
    expect(text.querySelector("p a")?.getAttribute("href")).toBe("/app/v/n/A.md");

    const file = node("f");
    expect(file.querySelector<HTMLAnchorElement>(".file-title")?.textContent).toBe("Alpha › Goals");
    expect(file.querySelector(".file-title")?.getAttribute("href")).toBe("/app/v/n/A.md");
    expect(file.textContent).toContain("Ship it.");
    expect(node("s").textContent).toContain("Not available");
    expect(node("s").textContent).toContain("Private/S.md");

    // Groups lie beneath the cards, labelled, in the theme's shade of their preset.
    const group = node("g");
    expect(group.querySelector(".group-label")?.textContent).toBe("Ideas");
    expect(group.style.getPropertyValue("--node-color")).toBe("var(--canvas-color-4)");
    const order = [...document.querySelectorAll<HTMLElement>("[data-node]")].map((each) => each.dataset.node);
    expect(order).toEqual(["g", "t", "f", "s", "l", "x"]);

    const link = node("l").querySelector("a")!;
    expect(link.getAttribute("href")).toBe("https://www.example.com/page");
    expect(link.getAttribute("target")).toBe("_blank");
    expect(link.getAttribute("rel")).toContain("noopener");
    expect(link.textContent).toBe("example.com");
    expect(node("l").querySelector(".favicon")?.textContent).toBe("E");
    expect(node("l").style.getPropertyValue("--node-color")).toBe("#ff0000");
    // A script address is shown, never linked.
    expect(node("x").querySelector("a")).toBeNull();

    const first = document.querySelector('[data-edge="e1"]')!;
    expect(first.querySelector("path")?.getAttribute("d")).toMatch(/^M 200 50 C /);
    expect(first.querySelectorAll("polygon")).toHaveLength(1);
    expect(document.querySelectorAll('[data-edge="e2"] polygon')).toHaveLength(2);
    expect(document.querySelector(".edge-label")?.textContent).toBe("details");
  });

  it("zooms with its buttons and the keyboard, and fits again", async () => {
    stubApi();
    mounted = mount(CanvasView, { target: document.body, props: { vaultId: "v", path: canvas.path } });
    await settled();
    const zoom = () => document.querySelector("output.zoom")?.textContent;
    const world = document.querySelector<HTMLElement>(".world")!;
    expect(zoom()).toBe("100%");
    document.querySelector<HTMLButtonElement>('button[aria-label="Zoom in"]')!.click();
    flushSync();
    expect(zoom()).toBe("125%");
    expect(world.style.transform).toContain("scale(1.25)");
    const viewport = document.querySelector<HTMLElement>(".viewport")!;
    viewport.dispatchEvent(new KeyboardEvent("keydown", { key: "-", bubbles: true }));
    flushSync();
    expect(zoom()).toBe("100%");
    const before = world.style.transform;
    viewport.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
    flushSync();
    expect(world.style.transform).not.toBe(before);
    expect(viewport.getAttribute("aria-label")).toBe("Canvas Plan");
  });

  it("says when there is no such canvas", async () => {
    stubApi({ error: { code: "not_found", message: "no canvas" } }, 404);
    mounted = mount(CanvasView, { target: document.body, props: { vaultId: "v", path: "Gone.canvas" } });
    await settled();
    expect(document.querySelector(".error")?.textContent).toBe(
      "There is no canvas Gone.canvas you can read in this vault.",
    );
    expect(document.querySelector("h1")?.textContent).toBe("Gone");
  });
});
