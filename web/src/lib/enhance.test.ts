// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { enhance } from "./enhance";

const HTML = [
  "<h2 id='intro'>Intro</h2>",
  "<table><tr><th>A</th></tr><tr><td>1</td></tr></table>",
  "<pre><code>let x = 1;</code></pre>",
  "<blockquote><p>[!tip]- Folded title\nHidden body</p><p>More</p></blockquote>",
  "<blockquote><p>[!note] Open</p></blockquote>",
  "<blockquote><p>Just a quote</p></blockquote>",
].join("");

const fresh = (): HTMLElement => {
  const root = document.createElement("article");
  root.innerHTML = HTML;
  document.body.append(root);
  return root;
};

describe("enhance", () => {
  it("boxes tables, adds copy buttons and heading anchors", () => {
    const root = fresh();
    enhance(root);
    const box = root.querySelector(".table-box")!;
    expect(box.getAttribute("role")).toBe("region");
    expect(box.getAttribute("tabindex")).toBe("0");
    expect(box.getAttribute("aria-label")).toBe("Table 1");
    expect(box.querySelector("table")).not.toBeNull();
    expect(root.querySelector("pre > button.copy-code")?.textContent).toBe("Copy");
    const anchor = root.querySelector<HTMLAnchorElement>("#intro > a.heading-anchor")!;
    expect(anchor.getAttribute("href")).toMatch(/#intro$/);
    expect(anchor.getAttribute("aria-hidden")).toBe("true");
  });

  it("marks up callouts and folds those that say so", () => {
    const root = fresh();
    enhance(root);
    const [folded, open, plain] = root.querySelectorAll("blockquote");
    expect(folded!.dataset.callout).toBe("tip");
    expect(folded!.querySelector(".callout-title")?.textContent).toContain("Folded title");
    expect(folded!.querySelector<HTMLElement>(".callout-content")!.hidden).toBe(true);
    const button = folded!.querySelector<HTMLButtonElement>(".callout-fold")!;
    expect(button.getAttribute("aria-expanded")).toBe("false");
    button.click();
    expect(button.getAttribute("aria-expanded")).toBe("true");
    expect(folded!.querySelector<HTMLElement>(".callout-content")!.hidden).toBe(false);
    expect(folded!.querySelector(".callout-content")?.textContent).toContain("Hidden body");
    expect(open!.dataset.callout).toBe("note");
    expect(open!.querySelector(".callout-fold")).toBeNull();
    expect(plain!.classList.contains("callout")).toBe(false);
  });

  it("is idempotent, and its cleanup restores the HTML", () => {
    const root = fresh();
    const original = root.innerHTML;
    enhance(root);
    const once = root.innerHTML.replace(/callout-\d+/g, "callout-n");
    const cleanup = enhance(root);
    expect(root.innerHTML.replace(/callout-\d+/g, "callout-n")).toBe(once);
    expect(root.querySelectorAll(".copy-code")).toHaveLength(1);
    expect(root.querySelectorAll(".table-box")).toHaveLength(1);
    cleanup();
    expect(root.innerHTML).toBe(original);
    // A stale cleanup does nothing after a newer pass.
    const newer = enhance(root);
    cleanup();
    expect(root.querySelectorAll(".copy-code")).toHaveLength(1);
    newer();
    expect(root.innerHTML).toBe(original);
  });
});
