// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { fragmentTarget } from "./navigation";

describe("fragment targets", () => {
  const root = document.createElement("div");
  root.innerHTML =
    "<h2 id='next-steps'>Next steps<a class='heading-anchor'>#</a></h2><h3 id='x'>Über uns</h3>";

  it("finds an id, or a heading by its text as Obsidian links name it", () => {
    expect(fragmentTarget(root, "#next-steps")?.tagName).toBe("H2");
    expect(fragmentTarget(root, "#Next%20steps")?.id).toBe("next-steps");
    expect(fragmentTarget(root, "#%C3%9Cber%20uns")?.id).toBe("x");
    expect(fragmentTarget(root, "#nowhere")).toBeNull();
    expect(fragmentTarget(root, "")).toBeNull();
  });
});
