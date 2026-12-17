import { describe, expect, it } from "vitest";
import { PreviewCache, previewTarget } from "./preview";

const base = new URL("https://wiki.example/mcp/app/");

describe("preview targets", () => {
  it("are app links to notes in the open vault", () => {
    expect(previewTarget("/mcp/app/my%20notes/n/Projects/Alpha.md", base, "my notes")).toEqual({
      path: "Projects/Alpha.md",
      heading: null,
    });
    expect(previewTarget("/mcp/app/v/n/A.md#later-on", base, "v")).toEqual({
      path: "A.md",
      heading: "later-on",
    });
  });

  it("are nothing else", () => {
    expect(previewTarget("/mcp/app/v/tags/x", base, "v")).toBeNull();
    expect(previewTarget("/mcp/app/other/n/A.md", base, "v")).toBeNull();
    expect(previewTarget("https://elsewhere.example/mcp/app/v/n/A.md", base, "v")).toBeNull();
    expect(previewTarget("/mcp/app/api/v/files/a.png", base, "v")).toBeNull();
    expect(previewTarget("/hub/", base, "v")).toBeNull();
  });
});

describe("the preview cache", () => {
  it("fetches each target once until cleared", async () => {
    const loads: string[] = [];
    const cache = new PreviewCache(async (target) => {
      loads.push(target.path);
      return target.path.toUpperCase();
    });
    expect(await cache.get({ path: "a.md", heading: null })).toBe("A.MD");
    expect(await cache.get({ path: "a.md", heading: null })).toBe("A.MD");
    await cache.get({ path: "a.md", heading: "h" });
    expect(loads).toEqual(["a.md", "a.md"]);
    cache.clear();
    await cache.get({ path: "a.md", heading: null });
    expect(loads).toHaveLength(3);
  });

  it("forgets failures and keeps to its limit", async () => {
    let fail = true;
    const loads: string[] = [];
    const cache = new PreviewCache(async (target) => {
      if (fail) throw new Error("offline");
      loads.push(target.path);
      return target.path;
    }, 2);
    await expect(cache.get({ path: "a.md", heading: null })).rejects.toThrow("offline");
    await Promise.resolve();
    expect(cache.size).toBe(0);
    fail = false;
    expect(await cache.get({ path: "a.md", heading: null })).toBe("a.md");
    await cache.get({ path: "b.md", heading: null });
    await cache.get({ path: "a.md", heading: null }); // a is now the most recent
    await cache.get({ path: "c.md", heading: null });
    expect(cache.size).toBe(2);
    await cache.get({ path: "a.md", heading: null });
    await cache.get({ path: "b.md", heading: null }); // dropped, so fetched again
    expect(loads).toEqual(["a.md", "b.md", "c.md", "b.md"]);
  });
});
