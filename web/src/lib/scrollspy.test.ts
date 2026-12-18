import { describe, expect, it } from "vitest";
import { activeHeading } from "./scrollspy";

describe("scroll spy", () => {
  it("picks the last heading scrolled past the offset, else the first", () => {
    const tops = [
      { id: "a", top: -400 },
      { id: "b", top: 40 },
      { id: "c", top: 600 },
    ];
    expect(activeHeading(tops, 96)).toBe("b");
    expect(activeHeading(tops, 0)).toBe("a");
    expect(activeHeading([{ id: "a", top: 300 }], 96)).toBe("a");
    expect(activeHeading([], 96)).toBeNull();
  });

  it("takes the last heading on screen once the page is scrolled to its end", () => {
    const tops = [
      { id: "a", top: 40 },
      { id: "b", top: 300 },
      { id: "c", top: 900 },
    ];
    expect(activeHeading(tops, 96, 700)).toBe("b");
    expect(activeHeading(tops, 96, null)).toBe("a");
  });
});
