// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { vault } from "../lib/store.svelte";
import { allSite } from "../lib/sites";
import DrawingView from "./DrawingView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
  vault.id = null;
  vault.site = allSite;
});

const PNG = "data:image/png;base64,iVBORw0KGgo=";

const drawing = {
  path: "Drawings/Map.excalidraw",
  title: "Map",
  site: "all",
  format: "excalidraw",
  background: "#fffce8",
  elements: [
    {
      id: "box",
      type: "rectangle",
      x: 0,
      y: 0,
      width: 200,
      height: 100,
      angle: Math.PI / 2,
      stroke_color: "#1971c2",
      background_color: "#a5d8ff",
      fill_style: "hachure",
      stroke_width: 2,
      stroke_style: "dashed",
      opacity: 50,
      roundness: { type: 3 },
      link: { status: "note", path: "A.md", title: "Alpha", heading: "Goals", href: "/app/v/n/A.md" },
    },
    {
      id: "label",
      type: "text",
      x: 10,
      y: 40,
      width: 180,
      height: 25,
      text: "Quokka\nhabitats",
      font_size: 20,
      font_family: 5,
      text_align: "center",
      stroke_color: "url(https://evil.example/x)",
    },
    { id: "round", type: "ellipse", x: 300, y: 0, width: 80, height: 40, background_color: "#ffc9c9", fill_style: "solid" },
    { id: "gem", type: "diamond", x: 400, y: 0, width: 60, height: 60, link: { status: "external", url: "https://example.com/page" } },
    { id: "bad", type: "diamond", x: 500, y: 0, width: 60, height: 60, link: { status: "external", url: "javascript:alert(1)" } },
    { id: "gone", type: "diamond", x: 600, y: 0, width: 60, height: 60, link: { status: "unavailable" } },
    {
      id: "arrow",
      type: "arrow",
      x: 200,
      y: 50,
      width: 100,
      height: 0,
      points: [
        [0, 0],
        [100, 0],
      ],
      start_arrowhead: null,
      end_arrowhead: "triangle",
    },
    { id: "pen", type: "freedraw", x: 0, y: 200, width: 50, height: 20, points: [[0, 0], [10, 10], [20, 5], [50, 20]] },
    { id: "pic", type: "image", x: 0, y: 300, width: 40, height: 40, image: { status: "embedded", href: PNG } },
    { id: "nopic", type: "image", x: 100, y: 300, width: 40, height: 40, image: { status: "unavailable" } },
    { id: "f", type: "frame", x: -20, y: -20, width: 800, height: 400, name: "Overview" },
  ],
};

function stubApi(body: unknown = drawing, status = 200): string[] {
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

const shape = (id: string) => document.querySelector<SVGGElement>(`[data-element="${id}"]`)!;
const link = (id: string) => document.querySelector<HTMLElement>(`[data-link="${id}"]`);

describe("DrawingView", () => {
  it("draws every element as SVG in the drawing's order and style", async () => {
    const calls = stubApi();
    mounted = mount(DrawingView, { target: document.body, props: { vaultId: "v", path: drawing.path } });
    await settled();
    expect(calls).toEqual(["v/excalidraw/Drawings/Map.excalidraw?site=all"]);
    expect(document.querySelector("h1")?.textContent).toBe("Map");
    expect(document.querySelector(".controls")?.textContent).toContain("11 elements");
    const viewport = document.querySelector<HTMLElement>(".viewport")!;
    expect(viewport.getAttribute("aria-label")).toBe("Drawing Map");
    expect(viewport.style.backgroundColor).not.toBe("");

    const order = [...document.querySelectorAll<SVGGElement>("[data-element]")].map((each) => each.dataset.element);
    expect(order).toEqual(["box", "label", "round", "gem", "bad", "gone", "arrow", "pen", "pic", "nopic", "f"]);

    const box = shape("box");
    expect(box.getAttribute("stroke")).toBe("#1971c2");
    expect(box.getAttribute("stroke-dasharray")).toBe("8 10");
    expect(box.getAttribute("opacity")).toBe("0.5");
    expect(box.getAttribute("transform")).toBe("rotate(90 100 50)");
    const rect = box.querySelector("rect")!;
    expect(rect.getAttribute("rx")).toBe("25");
    // Hachure is a line pattern, referenced by the page's own address.
    expect(rect.getAttribute("fill")).toMatch(/^url\(.*#drawing-fill-0\)$/);
    expect(document.querySelector("pattern#drawing-fill-0 line")?.getAttribute("stroke")).toBe("#a5d8ff");

    const label = shape("label").querySelector("text")!;
    expect([...label.querySelectorAll("tspan")].map((each) => each.textContent)).toEqual(["Quokka", "habitats"]);
    expect(label.getAttribute("text-anchor")).toBe("middle");
    expect(label.getAttribute("font-family")).toContain("cursive");
    // Anything but a plain colour is dropped.
    expect(shape("label").getAttribute("stroke")).toBe("none");

    expect(shape("round").querySelector("ellipse")?.getAttribute("fill")).toBe("#ffc9c9");
    expect(shape("gem").querySelector("path")?.getAttribute("d")).toMatch(/^M 430 0 L 460 30/);
    const heads = shape("arrow").querySelectorAll("path.head");
    expect(heads).toHaveLength(1);
    expect(heads[0]!.getAttribute("fill")).toBe("#1e1e1e");
    expect(shape("pen").querySelector("path")?.getAttribute("d")).toMatch(/ C /);

    expect(shape("pic").querySelector("image")?.getAttribute("href")).toBe(PNG);
    expect(shape("nopic").querySelector("image")).toBeNull();
    expect(shape("nopic").textContent).toContain("Not available");
    expect(shape("f").querySelector(".frame-name")?.textContent).toBe("Overview");
  });

  it("lays element links over their elements as app links", async () => {
    stubApi();
    mounted = mount(DrawingView, { target: document.body, props: { vaultId: "v", path: drawing.path } });
    await settled();
    const note = link("box") as HTMLAnchorElement;
    expect(note.tagName).toBe("A");
    expect(note.getAttribute("href")).toBe("/app/v/n/A.md");
    expect(note.getAttribute("aria-label")).toBe("Open Alpha › Goals");
    expect(note.getAttribute("target")).toBeNull();
    expect(note.style.left).toBe("0px");
    expect(note.style.width).toBe("200px");
    expect(note.style.transform).toContain("rotate(");

    const web = link("gem") as HTMLAnchorElement;
    expect(web.getAttribute("href")).toBe("https://example.com/page");
    expect(web.getAttribute("target")).toBe("_blank");
    expect(web.getAttribute("rel")).toContain("noopener");
    // A script address and an unavailable target are never linked.
    expect(link("bad")?.tagName).toBe("SPAN");
    expect(link("gone")?.tagName).toBe("SPAN");
    expect(link("gone")?.getAttribute("title")).toBe("Not available");
    expect(document.querySelectorAll("a.link")).toHaveLength(2);
  });

  it("zooms on the shared surface", async () => {
    stubApi();
    mounted = mount(DrawingView, { target: document.body, props: { vaultId: "v", path: drawing.path } });
    await settled();
    const zoom = () => document.querySelector("output.zoom")?.textContent;
    expect(zoom()).toBe("100%");
    document.querySelector<HTMLButtonElement>('button[aria-label="Zoom in"]')!.click();
    flushSync();
    expect(zoom()).toBe("125%");
    expect(document.querySelector<HTMLElement>(".world")!.style.transform).toContain("scale(1.25)");
  });

  it("says when there is no such drawing", async () => {
    stubApi({ error: { code: "not_found", message: "no drawing" } }, 404);
    mounted = mount(DrawingView, {
      target: document.body,
      props: { vaultId: "v", path: "Drawings/Gone.excalidraw.md" },
    });
    await settled();
    expect(document.querySelector(".error")?.textContent).toBe(
      "There is no drawing Drawings/Gone.excalidraw.md you can read in this vault.",
    );
    expect(document.querySelector("h1")?.textContent).toBe("Gone");
  });

  it("says when a drawing is empty", async () => {
    stubApi({ ...drawing, elements: [] });
    mounted = mount(DrawingView, { target: document.body, props: { vaultId: "v", path: drawing.path } });
    await settled();
    expect(document.querySelector("main, body")?.textContent).toContain("This drawing is empty.");
    expect(document.querySelector("svg.drawing")).toBeNull();
  });
});
