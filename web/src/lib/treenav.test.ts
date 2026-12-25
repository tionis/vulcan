import { describe, expect, it } from "vitest";
import { buildTree } from "./tree";
import { folderId, folderPaths, moreId, TREE_PAGE, treeKey, visibleRows } from "./treenav";

const note = (path: string, extra: Record<string, unknown> = {}) => ({
  path,
  filename: path.split("/").pop() ?? path,
  aliases: [],
  ...extra,
});

const tree = buildTree(["a/x.md", "a/b/y.md", "c.md", "d/z.md"].map((path) => note(path)));

describe("visible rows", () => {
  it("lists folders first, then notes, descending only into open folders", () => {
    expect(visibleRows(tree, new Set()).map((row) => row.id)).toEqual(["a/", "d/", "c.md"]);
    const rows = visibleRows(tree, new Set(["a", "a/b"]));
    expect(rows.map((row) => [row.id, row.level, row.parent])).toEqual([
      ["a/", 1, null],
      ["a/b/", 2, "a/"],
      ["a/b/y.md", 3, "a/b/"],
      ["a/x.md", 2, "a/"],
      ["d/", 1, null],
      ["c.md", 1, null],
    ]);
    expect(rows[0]).toMatchObject({ folder: true, expanded: true, position: 1, siblings: 3 });
    expect(rows[5]).toMatchObject({ folder: false, position: 3, siblings: 3 });
  });

  it("marks a canvas's row", () => {
    const rows = visibleRows(
      buildTree([note("c.md")], "", [
        { path: "M.canvas", title: "M" },
        { path: "S.excalidraw", title: "S", kind: "drawing" },
      ]),
      new Set(),
    );
    expect(rows.map((row) => [row.id, row.canvas ?? false, row.drawing ?? false])).toEqual([
      ["c.md", false, false],
      ["M.canvas", true, false],
      ["S.excalidraw", false, true],
    ]);
  });
});

describe("paged rows", () => {
  const big = buildTree(
    Array.from({ length: TREE_PAGE * 2 + 5 }, (_, index) => note(`big/n${index}.md`)),
  );

  it("shows a page of a large folder and a row for the rest", () => {
    const rows = visibleRows(big, new Set(["big"]));
    expect(rows).toHaveLength(TREE_PAGE + 2);
    const more = rows[rows.length - 1]!;
    expect(more).toMatchObject({ id: moreId("big"), path: "big", more: TREE_PAGE + 5, level: 2 });
    expect(rows[1]).toMatchObject({ position: 1, siblings: TREE_PAGE + 1 });
  });

  it("shows more when asked, and always the page shown", () => {
    expect(visibleRows(big, new Set(["big"]), new Map([["big", TREE_PAGE * 3]]))).toHaveLength(
      TREE_PAGE * 2 + 6,
    );
    const kept = visibleRows(big, new Set(["big"]), new Map(), `big/n${TREE_PAGE + 50}.md`);
    expect(kept[kept.length - 2]!.id).toBe(`big/n${TREE_PAGE + 50}.md`);
    expect(kept[kept.length - 1]!.more).toBe(TREE_PAGE - 46);
    // The folder that holds the page shown stays among its parent's rows.
    const nested = buildTree([
      ...Array.from({ length: TREE_PAGE + 3 }, (_, index) => note(`f${index}/x.md`)),
    ]);
    const deep = visibleRows(nested, new Set(), new Map(), `f${TREE_PAGE + 1}/x.md`);
    expect(deep.some((row) => row.id === folderId(`f${TREE_PAGE + 1}`))).toBe(true);
  });

  it("lists every folder path", () => {
    expect([...folderPaths(tree)].sort()).toEqual(["a", "a/b", "d"]);
  });
});

describe("tree keys", () => {
  const closed = visibleRows(tree, new Set());
  const open = visibleRows(tree, new Set(["a"]));

  it("moves up, down, home and end", () => {
    expect(treeKey(closed, "a/", "ArrowDown")).toEqual({ kind: "focus", id: "d/" });
    expect(treeKey(closed, "a/", "ArrowUp")).toEqual({ kind: "none" });
    expect(treeKey(closed, "d/", "ArrowUp")).toEqual({ kind: "focus", id: "a/" });
    expect(treeKey(closed, "d/", "End")).toEqual({ kind: "focus", id: "c.md" });
    expect(treeKey(closed, "c.md", "Home")).toEqual({ kind: "focus", id: "a/" });
    expect(treeKey(closed, "c.md", "ArrowDown")).toEqual({ kind: "none" });
  });

  it("opens and enters folders with Right, closes and leaves them with Left", () => {
    expect(treeKey(closed, "a/", "ArrowRight")).toEqual({ kind: "expand", path: "a" });
    expect(treeKey(open, "a/", "ArrowRight")).toEqual({ kind: "focus", id: folderId("a/b") });
    expect(treeKey(open, "a/", "ArrowLeft")).toEqual({ kind: "collapse", path: "a" });
    expect(treeKey(open, "a/x.md", "ArrowLeft")).toEqual({ kind: "focus", id: "a/" });
    expect(treeKey(open, "a/x.md", "ArrowRight")).toEqual({ kind: "none" });
    expect(treeKey(closed, "c.md", "ArrowLeft")).toEqual({ kind: "none" });
  });

  it("opens every sibling folder with *", () => {
    expect(treeKey(closed, "c.md", "*")).toEqual({ kind: "expandSiblings", paths: ["a", "d"] });
  });

  it("jumps to the next row starting with a typed character, wrapping", () => {
    expect(treeKey(closed, "a/", "c")).toEqual({ kind: "focus", id: "c.md" });
    expect(treeKey(closed, "c.md", "A")).toEqual({ kind: "focus", id: "a/" });
    expect(treeKey(closed, "a/", "q")).toEqual({ kind: "none" });
    expect(treeKey(closed, "a/", "Enter")).toEqual({ kind: "none" });
  });

  it("starts at the first row when the focused one is gone", () => {
    expect(treeKey(closed, "gone.md", "ArrowDown")).toEqual({ kind: "focus", id: "a/" });
  });
});
