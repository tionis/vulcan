// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import { fragmentTarget } from "./navigation";

describe("fragment targets", () => {
  const root = document.createElement("div");
  root.innerHTML =
    "<h2 id='next-steps'>Next steps<a class='heading-anchor'>#</a></h2><h3 id='x'>Über uns</h3>";

  it("finds an id, or a heading by its text as Obsidian links name it", () => {
    expect(fragmentTarget(root, "#next-steps")?.tagName).toBe("H2");
    expect(fragmentTarget(root, "#Next%20steps")?.id).toBe("next-steps");
    expect(fragmentTarget(root, "#%C3%9Cber%20uns")?.id).toBe("x");
    expect(fragmentTarget(root, "#nowhere")).toBeNull();
    expect(fragmentTarget(root, "")).toBeNull();
  });
});

describe("settling a navigation", () => {
  it("focuses the title without saying it twice, and announces other targets", async () => {
    const { beginNavigation, settle } = await import("./navigation");
    vi.useFakeTimers();
    document.body.innerHTML = "<div id='route-announcer'></div><h1>Glossary</h1><main></main>";
    const region = document.getElementById("route-announcer")!;
    const heading = document.querySelector("h1")!;
    settle(null, "Home", "Wiki"); // the first page settles quietly
    beginNavigation("push");
    settle(heading, "Glossary", "Wiki");
    vi.runAllTimers();
    expect(document.activeElement).toBe(heading);
    expect(document.title).toBe("Glossary · Wiki");
    expect(region.textContent).toBe("");
    beginNavigation("push");
    settle(document.querySelector("main"), "Search", "Wiki");
    vi.runAllTimers();
    expect(region.textContent).toBe("Search · Wiki");
    vi.useRealTimers();
  });
});
