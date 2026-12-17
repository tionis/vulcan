import { describe, expect, it } from "vitest";
import { ancestors, buildTree, homeNote, noteTitle } from "./tree";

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

  it("opens on a root Home, index or README note", () => {
    expect(homeNote([note("x/Home.md"), note("README.md")].map((each) => each))).toBe("README.md");
    expect(homeNote([note("index.md"), note("Home.md")])).toBe("Home.md");
    expect(homeNote([note("x.md")])).toBeNull();
  });
});
