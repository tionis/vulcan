// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { codeText, enhance, foldState, restoreFolds, reveal } from "./enhance";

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

  it("is exact inside callouts: twice is once, and the cleanup restores the HTML", () => {
    const root = document.createElement("article");
    const inner =
      "<blockquote><p>[!info]- Inside</p><h3 id='deep'>Deep</h3>" +
      "<pre><code>x</code></pre><table><tr><td>1</td></tr></table></blockquote>";
    root.innerHTML = inner;
    const parsed = root.innerHTML;
    document.body.append(root);
    enhance(root);
    const cleanup = enhance(root);
    const callout = root.querySelector(".callout")!;
    expect(callout.querySelectorAll(".copy-code")).toHaveLength(1);
    expect(callout.querySelectorAll(".heading-anchor")).toHaveLength(1);
    expect(callout.querySelectorAll(".table-box")).toHaveLength(1);
    cleanup();
    expect(root.innerHTML).toBe(parsed);
  });

  it("copies a block without <code> without the button's label", () => {
    const pre = document.createElement("pre");
    pre.innerHTML = "<button>Copy</button>plain text";
    expect(codeText(pre, null, pre.querySelector("button")!)).toBe("plain text");
  });

  it("opens the folded callouts around a heading a link names", () => {
    const root = document.createElement("article");
    root.innerHTML = "<blockquote><p>[!tip]- Folded</p><h3 id='inside'>Inside</h3></blockquote>";
    document.body.append(root);
    enhance(root);
    const heading = root.querySelector("#inside")!;
    expect(root.querySelector<HTMLElement>(".callout-content")!.hidden).toBe(true);
    expect(reveal(heading)).toBe(true);
    expect(root.querySelector<HTMLElement>(".callout-content")!.hidden).toBe(false);
    expect(reveal(heading)).toBe(false);
  });

  it("keeps the callouts the reader opened or folded across a new pass", () => {
    const root = document.createElement("article");
    const html =
      "<blockquote><p>[!tip]- One</p><p>a</p></blockquote>" +
      "<blockquote><p>[!note]+ Two</p><p>b</p></blockquote>";
    root.innerHTML = html;
    document.body.append(root);
    let cleanup = enhance(root);
    expect(foldState(root)).toEqual([false, true]);
    for (const button of root.querySelectorAll<HTMLButtonElement>(".callout-fold")) button.click();
    const state = foldState(root);
    expect(state).toEqual([true, false]);
    cleanup();
    root.innerHTML = html;
    cleanup = enhance(root);
    expect(foldState(root)).toEqual([false, true]);
    restoreFolds(root, state);
    expect(foldState(root)).toEqual([true, false]);
    const [first, second] = root.querySelectorAll(".callout-fold");
    expect(first!.getAttribute("aria-expanded")).toBe("true");
    expect(second!.getAttribute("aria-expanded")).toBe("false");
    // A note that changed shape keeps its callouts as written.
    restoreFolds(root, [false]);
    expect(foldState(root)).toEqual([true, false]);
    cleanup();
  });
});
