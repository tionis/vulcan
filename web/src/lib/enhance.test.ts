// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { codeText, enhance, foldState, restoreFolds, reveal } from "./enhance";

const HTML = [
  "<h2 id='intro'>Intro</h2>",
  "<table><tr><th>A</th></tr><tr><td>1</td></tr></table>",
  "<pre><code>let x = 1;</code></pre>",
  '<details class="callout" data-callout="tip" data-callout-fold="-"><summary class="callout-title"><span class="callout-title-inner">Folded title</span></summary><div class="callout-content"><p>Hidden body</p><p>More</p></div></details>',
  '<div class="callout" data-callout="note"><div class="callout-title"><div class="callout-title-inner">Open</div></div><div class="callout-content"></div></div>',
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

  it("leaves the renderer's callouts as they are", () => {
    const root = fresh();
    enhance(root);
    const folded = root.querySelector<HTMLDetailsElement>("details.callout")!;
    expect(folded.dataset.callout).toBe("tip");
    expect(folded.open).toBe(false);
    expect(foldState(root)).toEqual([false]);
    expect(root.querySelector("blockquote")!.classList.contains("callout")).toBe(false);
  });

  it("is idempotent, and its cleanup restores the HTML", () => {
    const root = fresh();
    const original = root.innerHTML;
    enhance(root);
    const once = root.innerHTML;
    const cleanup = enhance(root);
    expect(root.innerHTML).toBe(once);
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
    const inner = `<details class="callout" data-callout="info" data-callout-fold="-"><summary class="callout-title"><span class="callout-title-inner">Inside</span></summary><div class="callout-content"><h3 id='deep'>Deep</h3><pre><code>x</code></pre><table><tbody><tr><td>1</td></tr></tbody></table></div></details>`;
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
    root.innerHTML = `<details class="callout" data-callout="tip" data-callout-fold="-"><summary class="callout-title"><span class="callout-title-inner">Folded</span></summary><div class="callout-content"><h3 id='inside'>Inside</h3></div></details>`;
    document.body.append(root);
    enhance(root);
    const heading = root.querySelector("#inside")!;
    const callout = root.querySelector<HTMLDetailsElement>("details.callout")!;
    expect(callout.open).toBe(false);
    expect(reveal(heading)).toBe(true);
    expect(callout.open).toBe(true);
    expect(reveal(heading)).toBe(false);
  });

  it("keeps the callouts the reader opened or folded across a new pass", () => {
    const root = document.createElement("article");
    const html = `<details class="callout" data-callout="tip" data-callout-fold="-"><summary class="callout-title"><span class="callout-title-inner">One</span></summary><div class="callout-content"><p>a</p></div></details><details class="callout" data-callout="note" data-callout-fold="+" open=""><summary class="callout-title"><span class="callout-title-inner">Two</span></summary><div class="callout-content"><p>b</p></div></details>`;
    root.innerHTML = html;
    document.body.append(root);
    let cleanup = enhance(root);
    expect(foldState(root)).toEqual([false, true]);
    for (const callout of root.querySelectorAll<HTMLDetailsElement>("details.callout")) {
      callout.open = !callout.open;
    }
    const state = foldState(root);
    expect(state).toEqual([true, false]);
    cleanup();
    root.innerHTML = html;
    cleanup = enhance(root);
    expect(foldState(root)).toEqual([false, true]);
    restoreFolds(root, state);
    expect(foldState(root)).toEqual([true, false]);
    // A note that changed shape keeps its callouts as written.
    restoreFolds(root, [false]);
    expect(foldState(root)).toEqual([true, false]);
    cleanup();
  });
});
