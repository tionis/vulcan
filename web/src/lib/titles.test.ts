// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { demoteHeadings, frontmatterTags, leadingTitle } from "./titles";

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

describe("demoted headings", () => {
  it("makes every H1 but the hidden title an H2, keeping ids and content", () => {
    const root = article("<h1 id='t'>Title</h1><p>x</p><h1 id='g' class='c'>Guides <em>all</em></h1>");
    demoteHeadings(root, root.querySelector("#t"));
    expect(root.querySelector("#t")?.tagName).toBe("H1");
    const demoted = root.querySelector("#g")!;
    expect(demoted.tagName).toBe("H2");
    expect(demoted.className).toBe("c");
    expect(demoted.innerHTML).toBe("Guides <em>all</em>");
  });
});
