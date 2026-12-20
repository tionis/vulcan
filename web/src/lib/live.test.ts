import { describe, expect, it } from "vitest";
import { changeEffect, notesMayChange, patchNotes, reconnectDelay, syncLabel, touches } from "./live";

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

  it("reads the note list again when a note is written, for its title", () => {
    const one = (path: string, change: "modified" | "added" | "deleted") =>
      changeEffect({ generation: 1, paths: [{ path, change }] });
    expect(notesMayChange(one("a.md", "modified"))).toBe(true);
    expect(notesMayChange(one("new.md", "added"))).toBe(true);
    expect(notesMayChange(one("pic.png", "modified"))).toBe(false);
    expect(notesMayChange(one("old.md", "deleted"))).toBe(false);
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

describe("sync status", () => {
  it("reads as a word, with the engine's phase and detail on hover", () => {
    expect(syncLabel({ state: "idle", phase: "clean" })).toEqual({ text: "Synced", title: "clean" });
    expect(syncLabel({ state: "syncing", phase: "capture_pending" }).title).toBe("capture pending");
    expect(syncLabel({ state: "error", phase: "offline", detail: "no route to host" })).toEqual({
      text: "Sync failed",
      title: "offline: no route to host",
    });
    expect(syncLabel({ state: "paused", phase: "paused" }).text).toBe("Sync paused");
  });

  it("refreshes what shows a note outside the site, and reloads the list when pages move", () => {
    const effect = changeEffect({
      generation: 1,
      paths: [],
      outside: [
        { path: "AGENTS.md", change: "modified" },
        { path: "old.md", change: "deleted" },
      ],
      site: { joined: ["wiki/Deep.md"], left: [] },
    });
    expect(effect.listChanged).toBe(false);
    expect(effect.membershipChanged).toBe(true);
    expect(touches(effect, "AGENTS.md", [])).toBe(true);
    expect(effect.deleted.has("old.md")).toBe(true);
    expect(changeEffect({ generation: 2, paths: [] }).membershipChanged).toBe(false);
  });
});

describe("reconnecting", () => {
  it("waits 5 s, doubling with each failure, at most a minute", () => {
    expect([0, 1, 2, 3, 4, 5, 50].map(reconnectDelay)).toEqual([
      5_000, 10_000, 20_000, 40_000, 60_000, 60_000, 60_000,
    ]);
    expect(reconnectDelay(-1)).toBe(5_000);
  });
});
