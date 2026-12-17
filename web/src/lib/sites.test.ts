import { describe, expect, it } from "vitest";
import {
  allSite,
  crumbs,
  currentSite,
  siteParam,
  stripRoot,
  underRoot,
  visibleProperties,
  withSite,
  type SiteInfo,
} from "./sites";

const wiki: SiteInfo = {
  name: "wiki",
  title: "Grimoire",
  root: "wiki",
  home: "wiki/Home.md",
  properties: { show: [], hide: [] },
};
const sites = [allSite, wiki];

describe("currentSite", () => {
  it("prefers the address, then the vault's default, then all", () => {
    expect(currentSite(sites, "wiki", null)).toBe(wiki);
    expect(currentSite(sites, "wiki", "all")).toBe(allSite);
    expect(currentSite(sites, "all", "wiki")).toBe(wiki);
    expect(currentSite(sites, "wiki", "gone")).toBe(wiki);
    expect(currentSite(undefined, undefined, "wiki")).toEqual(allSite);
  });

  it("leaves the default site out of the address", () => {
    expect(siteParam("wiki", "wiki")).toBeNull();
    expect(siteParam("all", "wiki")).toBe("all");
    expect(siteParam("all", undefined)).toBeNull();
    expect(siteParam("wiki", undefined)).toBe("wiki");
  });
});

describe("withSite", () => {
  const base = new URL("https://h.example/mcp/app/");
  const at = (path: string) => new URL(path, base);

  it("keeps the current site on links that name none", () => {
    expect(withSite(at("g/n/AGENTS.md"), base, "wiki").href).toBe(
      "https://h.example/mcp/app/g/n/AGENTS.md?site=wiki",
    );
    expect(withSite(at("g/search?q=x"), base, "wiki").search).toBe("?q=x&site=wiki");
  });

  it("leaves links alone that name a site, have none to keep, or are not wiki routes", () => {
    expect(withSite(at("g/n/a.md?site=all"), base, "wiki").search).toBe("?site=all");
    expect(withSite(at("g/n/a.md"), base, null).search).toBe("");
    expect(withSite(at("g/hub/inbox"), base, "wiki").search).toBe("");
    expect(withSite(at(""), base, "wiki").search).toBe("");
  });
});

describe("labels", () => {
  it("strips the root inside the site only", () => {
    expect(underRoot("wiki/a.md", "wiki")).toBe(true);
    expect(underRoot("wiki-x/a.md", "wiki")).toBe(false);
    expect(underRoot("a.md", "")).toBe(true);
    expect(stripRoot("wiki/Guides/A.md", "wiki")).toBe("Guides/A.md");
    expect(stripRoot("wikis/A.md", "wiki")).toBe("wikis/A.md");
    expect(stripRoot("a/b.md", "")).toBe("a/b.md");
  });

  it("builds breadcrumbs without the root, keeping vault paths", () => {
    expect(crumbs("wiki/Guides/Deep/A.md", "wiki")).toEqual([
      { path: "wiki/Guides", label: "Guides" },
      { path: "wiki/Guides/Deep", label: "Deep" },
    ]);
    expect(crumbs("wiki/A.md", "wiki")).toEqual([]);
    expect(crumbs("scripts/x/A.md", "wiki")).toEqual([
      { path: "scripts", label: "scripts" },
      { path: "scripts/x", label: "x" },
    ]);
  });

  it("shows properties per the site's show and hide lists", () => {
    const entries: [string, number][] = [
      ["status", 1],
      ["owner", 2],
      ["review", 3],
    ];
    expect(visibleProperties(entries, { show: [], hide: ["review"] })).toEqual([
      ["status", 1],
      ["owner", 2],
    ]);
    expect(visibleProperties(entries, { show: ["owner", "missing", "status"], hide: ["status"] })).toEqual([
      ["owner", 2],
    ]);
  });
});
