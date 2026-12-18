import { describe, expect, it } from "vitest";
import { matchTitles, recentPages, rememberPage, segments, type TitleEntry } from "./palette";

const entries: TitleEntry[] = [
  { path: "a/Lantern care.md", title: "Lantern care", aliases: [], headings: ["Wicks"] },
  { path: "Home.md", title: "Home", aliases: ["Start page"], headings: ["The lantern room"] },
  { path: "Lantern.md", title: "Lantern", aliases: [], headings: [] },
  { path: "Old lanterns.md", title: "Old lanterns", aliases: [], headings: [] },
  { path: "Misc.md", title: "Misc", aliases: ["Startup"], headings: [] },
];

describe("instant title matching", () => {
  it("ranks whole and leading title matches, then aliases, then headings", () => {
    expect(matchTitles(entries, "lantern").map((match) => [match.path, match.matched])).toEqual([
      ["Lantern.md", "title"],
      ["a/Lantern care.md", "title"],
      ["Old lanterns.md", "title"],
      ["Home.md", "heading"],
    ]);
    const alias = matchTitles(entries, "start");
    expect(alias.map((match) => match.label)).toEqual(["Startup", "Start page"]);
    expect(alias[0]?.highlight).toEqual([0, 5]);
    expect(matchTitles(entries, "  ")).toEqual([]);
    expect(matchTitles(entries, "lantern", 2)).toHaveLength(2);
  });
});

describe("highlighted snippets", () => {
  it("cuts text into marked and plain runs", () => {
    expect(segments("the Sync engine syncs", [[4, 8], [16, 20]])).toEqual([
      { text: "the ", mark: false },
      { text: "Sync", mark: true },
      { text: " engine ", mark: false },
      { text: "sync", mark: true },
      { text: "s", mark: false },
    ]);
    expect(segments("abc", [[2, 9], [0, 1], [0, 2]])).toEqual([
      { text: "a", mark: true },
      { text: "b", mark: false },
      { text: "c", mark: true },
    ]);
  });
});

describe("recent pages", () => {
  it("keeps the newest first, once each, per vault", () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    } as unknown as Storage;
    rememberPage("v", { path: "a.md", title: "A" }, storage);
    rememberPage("v", { path: "b.md", title: "B" }, storage);
    rememberPage("v", { path: "a.md", title: "A" }, storage);
    expect(recentPages("v", storage).map((page) => page.path)).toEqual(["a.md", "b.md"]);
    expect(recentPages("other", storage)).toEqual([]);
    store.set("vulcan.recent.v", "not json");
    expect(recentPages("v", storage)).toEqual([]);
  });
});
