import { describe, expect, it } from "vitest";
import { ancestors, buildTree, noteTitle } from "./tree";

const note = (path: string) => ({ path, filename: path.split("/").pop() ?? path, aliases: [] });

describe("buildTree", () => {
  it("nests notes in their folders, folders first, sorted naturally", () => {
    const tree = buildTree(
      ["b.md", "a/x.md", "a/c/z.md", "A2.md", "a/b10.md", "a/b9.md"].map(note),
    );
    expect(tree.notes.map((each) => each.name)).toEqual(["A2", "b"]);
    expect(tree.folders.map((each) => each.path)).toEqual(["a"]);
    const a = tree.folders[0]!;
    expect(a.folders.map((each) => each.path)).toEqual(["a/c"]);
    expect(a.notes.map((each) => each.name)).toEqual(["b9", "b10", "x"]);
    expect(a.folders[0]!.notes).toEqual([{ name: "z", path: "a/c/z.md" }]);
  });

  it("starts at a site's root, labels without it, and keeps vault paths", () => {
    const tree = buildTree(
      ["wiki/Home.md", "wiki/Guides/Guide.md", "wiki/Guides/Deep/D.md"].map(note),
      "wiki",
    );
    expect(tree.path).toBe("wiki");
    expect(tree.notes).toEqual([{ name: "Home", path: "wiki/Home.md" }]);
    expect(tree.folders.map((each) => [each.name, each.path])).toEqual([["Guides", "wiki/Guides"]]);
    expect(tree.folders[0]!.folders[0]!.path).toBe("wiki/Guides/Deep");
    // A note outside the root (never listed by the server) still shows.
    const mixed = buildTree(["wiki/A.md", "AGENTS.md", "scripts/x.md"].map(note), "wiki");
    expect(mixed.notes.map((each) => each.path)).toEqual(["wiki/A.md", "AGENTS.md"]);
    expect(mixed.folders.map((each) => each.path)).toEqual(["scripts"]);
  });

  it("makes folders whose only content is a subfolder", () => {
    const tree = buildTree([note("deep/er/still/n.md")]);
    expect(tree.folders[0]!.folders[0]!.folders[0]!.path).toBe("deep/er/still");
  });
});

describe("paths", () => {
  it("titles notes by file name without .md", () => {
    expect(noteTitle("a/b/Some Note.md")).toBe("Some Note");
    expect(noteTitle("Top.MD")).toBe("Top");
  });

  it("lists the folders around a note, outermost first", () => {
    expect(ancestors("a/b/c.md")).toEqual(["a", "a/b"]);
    expect(ancestors("c.md")).toEqual([]);
  });
});
