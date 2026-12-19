import { describe, expect, it } from "vitest";
import type { Ask } from "./hub";
import {
  applyNeeds,
  decisionLogLine,
  escapeLogText,
  filtersKey,
  forgetOtherReaders,
  loadFilters,
  marksBySlug,
  NO_FILTERS,
  saveFilters,
  taskLabel,
  workQuery,
  type WorkItem,
} from "./work";

class MemoryStorage {
  values = new Map<string, string>();
  get length(): number {
    return this.values.size;
  }
  clear(): void {
    this.values.clear();
  }
  getItem(key: string): string | null {
    return this.values.get(key) ?? null;
  }
  key(index: number): string | null {
    return [...this.values.keys()][index] ?? null;
  }
  removeItem(key: string): void {
    this.values.delete(key);
  }
  setItem(key: string, value: string): void {
    this.values.set(key, value);
  }
}

const item = (slug: string): WorkItem => ({
  slug,
  path: `Tasks/${slug}.md`,
  title: slug,
  status: "open",
  closed: false,
  priority: "normal",
});

describe("work", () => {
  it("keeps each person's filters per vault", () => {
    const storage = new MemoryStorage() as unknown as Storage;
    const eric = filtersKey("my vault", "eric");
    expect(eric).not.toBe(filtersKey("my vault", "anna"));
    expect(loadFilters(eric, storage)).toEqual(NO_FILTERS);
    saveFilters(eric, { ...NO_FILTERS, project: "Apollo", needs: true }, storage);
    expect(loadFilters(eric, storage)).toEqual({ ...NO_FILTERS, project: "Apollo", needs: true });
    expect(loadFilters(filtersKey("my vault", "anna"), storage)).toEqual(NO_FILTERS);
    storage.setItem(eric, '{"state":"sideways","project":3}');
    expect(loadFilters(eric, storage)).toEqual(NO_FILTERS);
    storage.setItem(eric, "not json");
    expect(loadFilters(eric, storage)).toEqual(NO_FILTERS);
  });

  it("forgets other readers' filters once someone else reads", () => {
    const storage = new MemoryStorage() as unknown as Storage;
    saveFilters(filtersKey("v", "eric"), { ...NO_FILTERS, project: "Apollo" }, storage);
    saveFilters(filtersKey("w", "eric"), { ...NO_FILTERS, tag: "ops" }, storage);
    saveFilters(filtersKey("v", "anna"), { ...NO_FILTERS, owner: "Anna" }, storage);
    storage.setItem("vulcan.recent.x", "[]");
    forgetOtherReaders("anna", storage);
    expect(loadFilters(filtersKey("v", "eric"), storage)).toEqual(NO_FILTERS);
    expect(loadFilters(filtersKey("w", "eric"), storage)).toEqual(NO_FILTERS);
    expect(loadFilters(filtersKey("v", "anna"), storage).owner).toBe("Anna");
    expect(storage.getItem("vulcan.recent.x")).toBe("[]");
    // Signed out: nobody's filters stay but those of readers not signed in.
    forgetOtherReaders(null, storage);
    expect(loadFilters(filtersKey("v", "anna"), storage)).toEqual(NO_FILTERS);
  });

  it("asks the server for every filter but needs", () => {
    expect(workQuery(NO_FILTERS)).toEqual({ state: "open" });
    expect(workQuery({ ...NO_FILTERS, owner: "Eric", tag: "ops", needs: true, state: "all" })).toEqual({
      state: "all",
      owner: "Eric",
      tag: "ops",
    });
  });

  it("filters to what needs the reader", () => {
    const marks = marksBySlug([
      { slug: "a", threads: 1, needs_me: 2 },
      { slug: "b", threads: 3, needs_me: 0 },
    ]);
    const items = [item("a"), item("b"), item("c")];
    expect(applyNeeds(items, marks, false)).toEqual(items);
    expect(applyNeeds(items, marks, true).map((each) => each.slug)).toEqual(["a"]);
  });

  it("shows a hidden reference without its slug", () => {
    expect(taskLabel({ state: "hidden" })).toBe("a task note");
    expect(taskLabel({ state: "linked", slug: "s", title: "Ship it" })).toBe("Ship it");
    expect(taskLabel({ state: "unsynced", slug: "s" })).toBe("s (task note not yet synced)");
    expect(taskLabel({ state: "missing", slug: "s" })).toBe("s (task note missing)");
  });

  it("offers a log line for answered decisions only", () => {
    const ask = {
      type: "decision",
      state: "answered",
      title: "Release day",
      answer: { choice: "Friday", by: { display: "eric", grant: "web" }, at: "", retract_until: "" },
    } as unknown as Ask;
    expect(decisionLogLine(ask)).toBe("Decision: Release day: Friday");
    expect(decisionLogLine({ ...ask, state: "pending" })).toBeNull();
    expect(decisionLogLine({ ...ask, type: "question" })).toBeNull();
  });

  it("escapes what an agent chose so a log line adds no tag, link, field or HTML", () => {
    const ask = {
      type: "decision",
      state: "answered",
      title: "Ship #public [[Open task]] [budget:: 40k] <b>x</b> `y` %%z%%",
      answer: { choice: "yes #secret", by: { display: "eric", grant: "web" }, at: "", retract_until: "" },
    } as unknown as Ask;
    // The same line the hub's Rust test writes and indexes without a tag, link or field.
    expect(decisionLogLine(ask)).toBe(
      "Decision: Ship \\#public \\[\\[Open task\\]\\] \\[budget\\:\\: 40k\\] \\<b\\>x\\</b\\> \\`y\\` \\%\\%z\\%\\%: yes \\#secret",
    );
    expect(escapeLogText("a\\b")).toBe("a\\\\b");
  });
});
