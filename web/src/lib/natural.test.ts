import { describe, expect, it } from "vitest";
import { naturalCompare, naturalSort } from "./natural";

describe("natural sort", () => {
  it("orders numbers by value and ignores case", () => {
    expect(naturalSort(["Setup 10", "setup 9", "Setup 1", "Alpha", "beta"], (each) => each)).toEqual([
      "Alpha",
      "beta",
      "Setup 1",
      "setup 9",
      "Setup 10",
    ]);
  });

  it("is total: names equal but for case still have an order", () => {
    expect(naturalCompare("a", "A")).not.toBe(0);
    expect(Math.sign(naturalCompare("a", "A"))).toBe(-Math.sign(naturalCompare("A", "a")));
    expect(naturalCompare("x2", "x2")).toBe(0);
  });
});
