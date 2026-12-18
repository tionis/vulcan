// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { frontmatterTags, leadingTitle } from "./titles";

const article = (html: string): HTMLElement => {
  const root = document.createElement("article");
  root.innerHTML = html;
  return root;
};

describe("the leading title", () => {
  it("is the first H1 when it says the title", () => {
    const root = article("<h1 id='home'>Home  Page</h1><p>Text</p>");
    expect(leadingTitle(root, "Home Page", true)?.id).toBe("home");
  });

  it("is kept when the note says otherwise, or the article starts elsewhere", () => {
    expect(leadingTitle(article("<h1>Home</h1>"), "Home", false)).toBeNull();
    expect(leadingTitle(article("<p>Intro</p><h1>Home</h1>"), "Home", true)).toBeNull();
    expect(leadingTitle(article("<h1>Other</h1>"), "Home", true)).toBeNull();
    expect(leadingTitle(article("<h2>Home</h2>"), "Home", true)).toBeNull();
  });
});

describe("frontmatter tags", () => {
  it("reads lists and strings, without # and duplicates", () => {
    expect(frontmatterTags({ tags: ["#a", "b", "a", 3] })).toEqual(["a", "b"]);
    expect(frontmatterTags({ tags: "x, #y z" })).toEqual(["x", "y", "z"]);
    expect(frontmatterTags({ tag: "solo" })).toEqual(["solo"]);
    expect(frontmatterTags(null)).toEqual([]);
  });
});
