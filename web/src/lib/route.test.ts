import { describe, expect, it } from "vitest";
import { parseRoute, routePath, type Route } from "./route";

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
    expect(parseRoute("grimoire/hub")).toEqual({
      view: "hub",
      vault: "grimoire",
      section: "inbox",
      id: null,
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
    expect(parseRoute("grimoire/bogus")).toEqual({ view: "missing", path: "grimoire/bogus" });
  });

  it("round-trips paths with spaces, slashes and reserved characters", () => {
    const routes: Route[] = [
      { view: "home", vault: null },
      { view: "home", vault: "my vault" },
      { view: "note", vault: "v", path: "a b/c#d?.md" },
      { view: "search", vault: "v", query: "tag:#x & y" },
      { view: "graph", vault: "v" },
      { view: "tags", vault: "v", tag: "project/vulcan" },
      { view: "tags", vault: "v", tag: null },
      { view: "properties", vault: "v", key: null },
      { view: "properties", vault: "v", key: "a/b c" },
      { view: "hub", vault: "v", section: "threads", id: "01X" },
    ];
    for (const route of routes) {
      const [path, search] = routePath(route).split("?");
      expect(parseRoute(path ?? "", search ? `?${search}` : "")).toEqual(route);
    }
  });
});
