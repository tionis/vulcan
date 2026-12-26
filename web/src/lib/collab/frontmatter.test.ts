import { describe, expect, it } from "vitest";
import {
  formatEntry,
  formatScalar,
  inferredType,
  parseFrontmatter,
  readScalar,
  removeProperty,
  setProperty,
  type TextChange,
} from "./frontmatter";

const apply = (text: string, change: TextChange | null): string =>
  change ? text.slice(0, change.from) + change.insert + text.slice(change.to) : text;

const NOTE = [
  "---",
  "title: Alpha",
  "rating: 3",
  "done: false",
  "due: 2026-12-24",
  "# a comment",
  "tags:",
  "  - project",
  "  - \"two words\"",
  "aliases: [A, 'B c']",
  "empty:",
  "meta:",
  "  owner: eric",
  "note: |",
  "  block",
  "---",
  "# Alpha",
  "",
].join("\n");

describe("parseFrontmatter", () => {
  it("reads scalars and lists, and keeps what the form cannot edit raw", () => {
    const parsed = parseFrontmatter(NOTE)!;
    const values = Object.fromEntries(parsed.entries.map((entry) => [entry.key, entry.value]));
    expect(values).toEqual({
      title: "Alpha",
      rating: 3,
      done: false,
      due: "2026-12-24",
      tags: ["project", "two words"],
      aliases: ["A", "B c"],
      empty: null,
      meta: undefined,
      note: undefined,
    });
    expect(parsed.entries.find((entry) => entry.key === "aliases")!.flow).toBe(true);
    expect(parsed.entries.find((entry) => entry.key === "meta")!.raw).toBe("meta:\n  owner: eric\n");
    expect(NOTE.slice(parsed.end).startsWith("---\n# Alpha")).toBe(true);
  });

  it("needs a closed block at the very start", () => {
    expect(parseFrontmatter("# Title\n---\na: 1\n---\n")).toBeNull();
    expect(parseFrontmatter("---\na: 1\n")).toBeNull();
    expect(parseFrontmatter("---\n---\n")!.entries).toEqual([]);
    expect(parseFrontmatter("---\r\na: 1\r\n---\r\n")!.entries[0]!.value).toBe(1);
  });

  it("unquotes keys", () => {
    const parsed = parseFrontmatter('---\n"odd: key": 1\n\'it\'\'s\': 2\n---\n')!;
    expect(parsed.entries.map((entry) => entry.key)).toEqual(["odd: key", "it's"]);
  });
});

describe("setProperty", () => {
  it("changes only the value's characters", () => {
    const change = setProperty(NOTE, "title", "Alpine");
    expect(change.insert).toBe("ine");
    expect(apply(NOTE, change)).toContain("title: Alpine\nrating: 3");
  });

  it("rewrites lists in their own style", () => {
    const block = apply(NOTE, setProperty(NOTE, "tags", ["project", "two words", "new"]));
    expect(block).toContain("tags:\n  - project\n  - two words\n  - new\naliases");
    const flow = apply(NOTE, setProperty(NOTE, "aliases", ["A"]));
    expect(flow).toContain("aliases: [A]\nempty:");
    expect(apply(NOTE, setProperty(NOTE, "tags", []))).toContain("tags: []\naliases");
  });

  it("adds a key before the closing fence, or a block to a note without one", () => {
    const added = apply(NOTE, setProperty(NOTE, "status", "open"));
    expect(added).toContain("  block\nstatus: open\n---\n# Alpha");
    expect(apply("# Plain\n", setProperty("# Plain\n", "done", true))).toBe("---\ndone: true\n---\n# Plain\n");
  });

  it("leaves what it cannot read alone", () => {
    const changed = apply(NOTE, setProperty(NOTE, "done", true));
    expect(changed).toContain("meta:\n  owner: eric\nnote: |\n  block\n");
    expect(changed).toContain("# a comment\n");
  });

  it("replaces an entry it cannot read when asked to", () => {
    expect(apply(NOTE, setProperty(NOTE, "meta", "flat"))).toContain("meta: flat\nnote: |");
  });
});

describe("removeProperty", () => {
  it("removes the entry's lines", () => {
    const removed = apply(NOTE, removeProperty(NOTE, "tags"));
    expect(removed).toContain("# a comment\naliases:");
    expect(removeProperty(NOTE, "missing")).toBeNull();
  });
});

describe("formatting", () => {
  it("quotes text YAML would read as something else", () => {
    expect(formatScalar("plain words")).toBe("plain words");
    expect(formatScalar("true")).toBe('"true"');
    expect(formatScalar("42")).toBe('"42"');
    expect(formatScalar("")).toBe('""');
    expect(formatScalar("#tag")).toBe('"#tag"');
    expect(formatScalar("a: b")).toBe('"a: b"');
    expect(formatScalar("[[Link]]")).toBe('"[[Link]]"');
    expect(formatScalar("a, b", true)).toBe('"a, b"');
    expect(formatScalar(" padded")).toBe('" padded"');
    expect(formatScalar(null)).toBe("");
    expect(formatScalar(1.5)).toBe("1.5");
  });

  it("reads back what it writes", () => {
    for (const value of ["true", "42", "", "#tag", "a: b", "[[Link]]", "it's", 'say "hi"', "x #y"]) {
      expect(readScalar(formatScalar(value))).toBe(value);
    }
    expect(formatEntry("empty", null)).toBe("empty:\n");
    expect(formatEntry("odd: key", 1)).toBe('"odd: key": 1\n');
  });

  it("infers a control from a value", () => {
    expect(inferredType(true)).toBe("checkbox");
    expect(inferredType(2)).toBe("number");
    expect(inferredType(["a"])).toBe("list");
    expect(inferredType("2026-12-24")).toBe("date");
    expect(inferredType("2026-12-24T10:00")).toBe("datetime");
    expect(inferredType("words")).toBe("text");
    expect(inferredType(undefined)).toBe("object");
  });
});
