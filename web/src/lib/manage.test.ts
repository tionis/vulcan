import { describe, expect, it } from "vitest";
import { destinationPath, folderOf, notePathFor } from "./manage";

describe("note management", () => {
  it("finds a note's folder", () => {
    expect(folderOf("Projects/Alpha.md")).toBe("Projects");
    expect(folderOf("a/b/c.md")).toBe("a/b");
    expect(folderOf("Home.md")).toBe("");
  });

  it("names a new note's path from its folder and name", () => {
    expect(notePathFor("Projects", "Gamma")).toBe("Projects/Gamma.md");
    expect(notePathFor("/Projects/", " Gamma.md ")).toBe("Projects/Gamma.md");
    expect(notePathFor("", "Ideas/Later")).toBe("Ideas/Later.md");
    expect(notePathFor("Projects", "  ")).toBeNull();
  });

  it("reads a move's destination", () => {
    expect(destinationPath("Done/Alpha")).toBe("Done/Alpha.md");
    expect(destinationPath("Done/Alpha.MD")).toBe("Done/Alpha.MD");
    expect(destinationPath("")).toBeNull();
  });
});
