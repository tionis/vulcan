import { describe, expect, it } from "vitest";
import { diffLines, lines, sideBySide, type DiffOp } from "./diff";

const kinds = (ops: DiffOp[]): string => ops.map((op) => `${op.kind[0]}:${op.text}`).join(" ");

describe("lines", () => {
  it("drops only the empty line after a final newline", () => {
    expect(lines("")).toEqual([]);
    expect(lines("a\nb\n")).toEqual(["a", "b"]);
    expect(lines("a\r\nb")).toEqual(["a", "b"]);
    expect(lines("a\n\n")).toEqual(["a", ""]);
  });
});

describe("diffLines", () => {
  it("finds the shortest edit", () => {
    expect(kinds(diffLines("a\nb\nc\n", "a\nx\nc\n"))).toBe("s:a d:b a:x s:c");
    expect(kinds(diffLines("a\nb\nc\nd\n", "b\nc\nd\ne\n"))).toBe("d:a s:b s:c s:d a:e");
    expect(kinds(diffLines("", "new\n"))).toBe("a:new");
    expect(kinds(diffLines("old\n", ""))).toBe("d:old");
    expect(kinds(diffLines("same\n", "same\n"))).toBe("s:same");
  });

  it("keeps every line of both sides in order", () => {
    const before = "one\ntwo\nthree\nfour\nfive\nsix\n";
    const after = "zero\ntwo\nthree and a half\nfour\nsix\nseven\n";
    const ops = diffLines(before, after);
    expect(ops.filter((op) => op.kind !== "add").map((op) => op.text)).toEqual(lines(before));
    expect(ops.filter((op) => op.kind !== "del").map((op) => op.text)).toEqual(lines(after));
    expect(ops.filter((op) => op.kind === "same").map((op) => op.text)).toEqual(["two", "four", "six"]);
  });
});

describe("sideBySide", () => {
  it("pairs deletions with the additions after them, numbering each side", () => {
    const rows = sideBySide(diffLines("a\nb\nc\n", "a\nB\nB2\nc\n"));
    expect(rows).toEqual([
      { kind: "same", left: { number: 1, text: "a" }, right: { number: 1, text: "a" } },
      { kind: "change", left: { number: 2, text: "b" }, right: { number: 2, text: "B" } },
      { kind: "add", left: null, right: { number: 3, text: "B2" } },
      { kind: "same", left: { number: 3, text: "c" }, right: { number: 4, text: "c" } },
    ]);
  });

  it("folds unchanged runs down to the context around changes", () => {
    const before = Array.from({ length: 20 }, (_, index) => `line ${index + 1}`).join("\n");
    const after = before.replace("line 10", "line ten");
    const rows = sideBySide(diffLines(before, after), 2);
    expect(rows.map((row) => (row.kind === "fold" ? `fold ${row.count}` : row.kind))).toEqual([
      "fold 7",
      "same",
      "same",
      "change",
      "same",
      "same",
      "fold 8",
    ]);
  });

  it("is empty when nothing changed", () => {
    expect(sideBySide(diffLines("a\nb\n", "a\nb\n"))).toEqual([]);
  });
});
