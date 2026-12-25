import { describe, expect, it } from "vitest";
import { matchTitles, recentKey, recentPages, rememberPage, segments, slugifyFragment, type TitleEntry } from "./palette";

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
    // A name whose lowercase changes length matches without a highlight.
    const odd = matchTitles([{ path: "i.md", title: "İstanbul notes", aliases: [], headings: [] }], "notes");
    expect(odd[0]?.highlight).toEqual([0, 0]);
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
    const scope = recentKey("v", "wiki", "https://me.example/");
    rememberPage(scope, { path: "a.md", title: "A" }, storage);
    rememberPage(scope, { path: "b.md", title: "B" }, storage);
    rememberPage(scope, { path: "a.md", title: "A" }, storage);
    expect(recentPages(scope, storage).map((page) => page.path)).toEqual(["a.md", "b.md"]);
    // Another site or reader sees none of them.
    expect(recentPages(recentKey("v", "all", "https://me.example/"), storage)).toEqual([]);
    expect(recentPages(recentKey("v", "wiki", null), storage)).toEqual([]);
    store.set(scope, "not json");
    expect(recentPages(scope, storage)).toEqual([]);
  });
});

describe("slugifyFragment", () => {
  it("gives a heading the renderer's id: h-, lowercase, dashes, letters of any script", () => {
    expect(slugifyFragment("Café Über-Größe!")).toBe("h-café-über-größe");
    expect(slugifyFragment("  A  B\tc ")).toBe("h-a-b-c");
    expect(slugifyFragment("日本語 見出し")).toBe("h-日本語-見出し");
    expect(slugifyFragment("?!")).toBe("h-section");
  });
});
