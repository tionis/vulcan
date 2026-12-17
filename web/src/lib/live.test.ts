import { describe, expect, it } from "vitest";
import { changeEffect, patchNotes, touches } from "./live";

const note = (path: string) => ({ path, filename: path, aliases: [] });

describe("vault changes", () => {
  it("tells list changes from content changes", () => {
    const effect = changeEffect({
      generation: 1,
      paths: [
        { path: "a.md", change: "modified" },
        { path: "img.png", change: "added" },
      ],
    });
    expect(effect.listChanged).toBe(false);
    expect([...effect.modified]).toEqual(["a.md", "img.png"]);
    const added = changeEffect({ generation: 2, paths: [{ path: "new.md", change: "added" }] });
    expect(added.listChanged).toBe(true);
    const gone = changeEffect({ generation: 3, paths: [{ path: "old.md", change: "deleted" }] });
    expect(gone.listChanged).toBe(true);
    expect(gone.deleted.has("old.md")).toBe(true);
  });

  it("patches the note list without refetching it", () => {
    const effect = changeEffect({
      generation: 1,
      paths: [
        { path: "gone.md", change: "deleted" },
        { path: "new/n.md", change: "added" },
        { path: "kept.md", change: "modified" },
        { path: "pic.png", change: "added" },
      ],
    });
    const patched = patchNotes([note("gone.md"), note("kept.md")], effect).map((each) => each.path);
    expect(patched).toEqual(["kept.md", "new/n.md"]);
  });

  it("refetches a page when it or its neighbours change, or notes come and go", () => {
    const modified = (path: string) =>
      changeEffect({ generation: 1, paths: [{ path, change: "modified" }] });
    expect(touches(modified("a.md"), "a.md", [])).toBe(true);
    expect(touches(modified("b.md"), "a.md", ["b.md"])).toBe(true);
    expect(touches(modified("c.md"), "a.md", ["b.md"])).toBe(false);
    const added = changeEffect({ generation: 2, paths: [{ path: "c.md", change: "added" }] });
    expect(touches(added, "a.md", [])).toBe(true);
  });
});
