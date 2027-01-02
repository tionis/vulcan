import { describe, expect, it } from "vitest";
import { parseRoute, parseSite, routePath, type Route } from "./route";

describe("routes", () => {
  it("parses every view", () => {
    expect(parseRoute("")).toEqual({ view: "home", vault: null });
    expect(parseRoute("grimoire/")).toEqual({ view: "home", vault: "grimoire" });
    expect(parseRoute("grimoire/n/wiki/Home%20Page.md")).toEqual({
      view: "note",
      vault: "grimoire",
      path: "wiki/Home Page.md",
    });
    expect(parseRoute("grimoire/search", "?q=hub+web")).toEqual({
      view: "search",
      vault: "grimoire",
      query: "hub web",
    });
    // Needs me is the hub's default page.
    expect(parseRoute("grimoire/hub")).toEqual({
      view: "hub",
      vault: "grimoire",
      section: "needs-me",
      id: null,
    });
    expect(parseRoute("grimoire/hub/ask/01ASK")).toEqual({
      view: "hub",
      vault: "grimoire",
      section: "ask",
      id: "01ASK",
    });
    expect(parseRoute("grimoire/hub/threads/01ABC")).toEqual({
      view: "hub",
      vault: "grimoire",
      section: "threads",
      id: "01ABC",
    });
    expect(parseRoute("grimoire/properties/due%20date")).toEqual({
      view: "properties",
      vault: "grimoire",
      key: "due date",
    });
    expect(parseRoute("grimoire/f/wiki/Big%20Ideas")).toEqual({
      view: "folder",
      vault: "grimoire",
      path: "wiki/Big Ideas",
    });
    expect(parseRoute("grimoire/f/")).toEqual({ view: "folder", vault: "grimoire", path: "" });
    expect(parseRoute("grimoire/c/Boards/Road%20map.canvas")).toEqual({
      view: "canvas",
      vault: "grimoire",
      path: "Boards/Road map.canvas",
    });
    expect(parseRoute("grimoire/c/")).toEqual({ view: "home", vault: "grimoire" });
    expect(parseRoute("grimoire/new")).toEqual({ view: "new", vault: "grimoire", folder: null });
    expect(parseRoute("grimoire/new", "?folder=wiki%2FIdeas")).toEqual({
      view: "new",
      vault: "grimoire",
      folder: "wiki/Ideas",
    });
    expect(parseRoute("grimoire/m/wiki/Home%20Page.md")).toEqual({
      view: "manage",
      vault: "grimoire",
      path: "wiki/Home Page.md",
    });
    expect(parseRoute("grimoire/m/")).toEqual({ view: "home", vault: "grimoire" });
    expect(parseRoute("grimoire/d/Drawings/Field%20map.excalidraw")).toEqual({
      view: "drawing",
      vault: "grimoire",
      path: "Drawings/Field map.excalidraw",
    });
    expect(parseRoute("grimoire/d/")).toEqual({ view: "home", vault: "grimoire" });
    expect(parseRoute("grimoire/h/wiki/Home%20Page.md")).toEqual({
      view: "history",
      vault: "grimoire",
      path: "wiki/Home Page.md",
    });
    expect(parseRoute("grimoire/h/")).toEqual({ view: "home", vault: "grimoire" });
    expect(parseRoute("grimoire/e/wiki/Home%20Page.md")).toEqual({
      view: "edit",
      vault: "grimoire",
      path: "wiki/Home Page.md",
    });
    expect(parseRoute("grimoire/e/")).toEqual({ view: "home", vault: "grimoire" });
    expect(parseRoute("grimoire/changes")).toEqual({ view: "changes", vault: "grimoire" });
    expect(parseRoute("grimoire/admin")).toEqual({ view: "admin", vault: "grimoire", section: "vaults" });
    expect(parseRoute("grimoire/admin/health")).toEqual({ view: "admin", vault: "grimoire", section: "health" });
    expect(parseRoute("grimoire/bogus")).toEqual({ view: "missing", path: "grimoire/bogus" });
    // The Pair page `vulcan hub pair` prints names no vault.
    expect(parseRoute("pair")).toEqual({ view: "pair", vault: null });
    expect(parseRoute("grimoire/pair")).toEqual({ view: "pair", vault: "grimoire" });
    expect(parseRoute("pair/n/a.md")).toEqual({ view: "note", vault: "pair", path: "a.md" });
  });

  it("round-trips paths with spaces, slashes and reserved characters", () => {
    const routes: Route[] = [
      { view: "home", vault: null },
      { view: "folder", vault: "v", path: "a b/c#d" },
      { view: "folder", vault: "v", path: "" },
      { view: "home", vault: "my vault" },
      { view: "note", vault: "v", path: "a b/c#d?.md" },
      { view: "canvas", vault: "v", path: "a b/c#d?.canvas" },
      { view: "drawing", vault: "v", path: "a b/c#d?.excalidraw.md" },
      { view: "search", vault: "v", query: "tag:#x & y" },
      { view: "graph", vault: "v" },
      { view: "tags", vault: "v", tag: "project/vulcan" },
      { view: "tags", vault: "v", tag: null },
      { view: "properties", vault: "v", key: null },
      { view: "properties", vault: "v", key: "a/b c" },
      { view: "hub", vault: "v", section: "threads", id: "01X" },
      { view: "hub", vault: "v", section: "ask", id: "01ASK" },
      { view: "work", vault: "v", slug: null },
      { view: "work", vault: "v", slug: "ship it+1" },
      { view: "new", vault: "v", folder: null },
      { view: "new", vault: "v", folder: "a b/c&d" },
      { view: "manage", vault: "v", path: "a b/c#d?.md" },
      { view: "history", vault: "v", path: "a b/c#d?.md" },
      { view: "edit", vault: "v", path: "a b/c#d?.md" },
      { view: "changes", vault: "v" },
      { view: "admin", vault: "v", section: "health" },
      { view: "pair", vault: null },
      { view: "pair", vault: "v" },
    ];
    for (const route of routes) {
      const [path, search] = routePath(route).split("?");
      expect(parseRoute(path ?? "", search ? `?${search}` : "")).toEqual(route);
    }
  });

  it("keeps the site in the query, out of the vault path", () => {
    expect(parseSite("")).toBeNull();
    expect(parseSite("?site=")).toBeNull();
    expect(parseSite("?q=x&site=wiki")).toBe("wiki");
    expect(routePath({ view: "note", vault: "v", path: "wiki/A b.md" }, "wiki")).toBe(
      "v/n/wiki/A%20b.md?site=wiki",
    );
    expect(routePath({ view: "search", vault: "v", query: "x" }, "my site")).toBe(
      "v/search?q=x&site=my+site",
    );
    expect(routePath({ view: "note", vault: "v", path: "a.md" }, null)).toBe("v/n/a.md");
    // The hub and the vault list have no site.
    expect(routePath({ view: "hub", vault: "v", section: "inbox", id: null }, "wiki")).toBe(
      "v/hub/inbox",
    );
    expect(routePath({ view: "work", vault: "v", slug: "a b" }, "wiki")).toBe("v/work/a%20b");
    expect(routePath({ view: "admin", vault: "v", section: "vaults" }, "wiki")).toBe("v/admin/vaults");
    expect(routePath({ view: "home", vault: null }, "wiki")).toBe("");
    const [path, search] = routePath({ view: "search", vault: "v", query: "a&b" }, "wiki").split("?");
    expect(parseRoute(path ?? "", `?${search}`)).toEqual({ view: "search", vault: "v", query: "a&b" });
    expect(parseSite(`?${search}`)).toBe("wiki");
  });
});
