import { describe, expect, it } from "vitest";
import { ancestors, buildTree, noteTitle } from "./tree";

const note = (path: string, extra: Record<string, unknown> = {}) => ({
  path,
  filename: path.split("/").pop() ?? path,
  aliases: [],
  ...extra,
});

describe("buildTree", () => {
  it("lists canvases among the notes of their folders, marked", () => {
    const tree = buildTree(
      [note("a/x.md"), note("b.md")],
      "",
      [
        { path: "a/Plan.canvas", title: "Plan" },
        { path: "boards/Map.canvas", title: "Map" },
        { path: "boards/Sketch.excalidraw", title: "Sketch", kind: "drawing" },
      ],
    );
    expect(tree.folders.map((each) => each.path)).toEqual(["a", "boards"]);
    expect(tree.folders[0]!.notes).toEqual([
      { name: "Plan", path: "a/Plan.canvas", canvas: true },
      { name: "x", path: "a/x.md" },
    ]);
    expect(tree.folders[1]!.notes).toEqual([
      { name: "Map", path: "boards/Map.canvas", canvas: true },
      { name: "Sketch", path: "boards/Sketch.excalidraw", drawing: true },
    ]);
  });

  it("nests notes in their folders, folders first, sorted naturally", () => {
    const tree = buildTree(
      ["b.md", "a/x.md", "a/c/z.md", "A2.md", "a/b10.md", "a/b9.md"].map((path) => note(path)),
    );
    expect(tree.notes.map((each) => each.name)).toEqual(["A2", "b"]);
    expect(tree.folders.map((each) => each.path)).toEqual(["a"]);
    const a = tree.folders[0]!;
    expect(a.folders.map((each) => each.path)).toEqual(["a/c"]);
    expect(a.notes.map((each) => each.name)).toEqual(["b9", "b10", "x"]);
    expect(a.folders[0]!.notes).toEqual([{ name: "z", path: "a/c/z.md" }]);
  });

  it("shows titles and lets folder notes name their folders", () => {
    const tree = buildTree([
      note("wiki/Guides/Guides.md", { title: "All the guides", folder_note: "wiki/Guides" }),
      note("wiki/Guides/Setup 10.md", { title: "Setup ten" }),
      note("wiki/Guides/Setup 9.md", { title: "Setup 9" }),
      note("wiki/Lonely/Lonely.md", { title: "Lonely", folder_note: "wiki/Lonely" }),
      note("wiki/Home.md", { title: "Home" }),
    ]);
    const wiki = tree.folders[0]!;
    const guides = wiki.folders.find((each) => each.path === "wiki/Guides")!;
    expect(guides.name).toBe("All the guides");
    expect(guides.note).toBe("wiki/Guides/Guides.md");
    expect(guides.notes.map((each) => each.name)).toEqual(["Setup 9", "Setup ten"]);
    // A folder note alone in its folder stays an ordinary note.
    const lonely = wiki.folders.find((each) => each.path === "wiki/Lonely")!;
    expect(lonely.note).toBeNull();
    expect(lonely.notes.map((each) => each.path)).toEqual(["wiki/Lonely/Lonely.md"]);
  });

  it("starts at a site's root, labels without it, and keeps vault paths", () => {
    const tree = buildTree(
      ["wiki/Home.md", "wiki/Guides/Guide.md", "wiki/Guides/Deep/D.md"].map((path) => note(path)),
      "wiki",
    );
    expect(tree.path).toBe("wiki");
    expect(tree.notes).toEqual([{ name: "Home", path: "wiki/Home.md" }]);
    expect(tree.folders.map((each) => [each.name, each.path])).toEqual([["Guides", "wiki/Guides"]]);
    expect(tree.folders[0]!.folders[0]!.path).toBe("wiki/Guides/Deep");
    // A note outside the root (never listed by the server) still shows.
    const mixed = buildTree(["wiki/A.md", "AGENTS.md", "scripts/x.md"].map((path) => note(path)), "wiki");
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
