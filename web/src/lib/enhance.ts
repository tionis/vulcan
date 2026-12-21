// Behaviour on server HTML (docs/specs/wiki-shell.md §5.1): one idempotent
// `enhance(root)` that returns its cleanup, so the same pass serves notes,
// folder pages, previews and live updates. Each change remembers what it
// replaced, and the cleanup puts it back exactly.

import { t } from "./strings";

const CALLOUT = /^\s*\[!([\w-]+)\]([+-]?)[ \t]*/;

const cleanups = new WeakMap<Element, () => void>();

/**
 * Enhances the rendered HTML below `root`: tables scroll inside a
 * focusable, labelled box, code blocks get a copy button, headings with
 * an id get an anchor link, and Obsidian callouts (`> [!type]±`) are
 * marked up, foldable when they say so. Enhancing again first undoes the
 * last pass, so twice is the same as once.
 */
export function enhance(root: Element): () => void {
  cleanups.get(root)?.();
  const undo: (() => void)[] = [];
  // Callouts first: their undo puts back a copy taken before the rest.
  callouts(root, undo);
  tables(root, undo);
  codeBlocks(root, undo);
  headingAnchors(root, undo);
  const cleanup = (): void => {
    if (cleanups.get(root) !== cleanup) return;
    cleanups.delete(root);
    for (const step of undo.reverse()) step();
  };
  cleanups.set(root, cleanup);
  return cleanup;
}

function tables(root: Element, undo: (() => void)[]): void {
  let index = 0;
  for (const table of root.querySelectorAll("table")) {
    index += 1;
    if (table.parentElement?.classList.contains("table-box")) continue;
    const box = document.createElement("div");
    box.className = "table-box";
    box.setAttribute("role", "region");
    box.tabIndex = 0;
    const caption = table.querySelector("caption")?.textContent?.trim();
    box.setAttribute(
      "aria-label",
      caption ? t("enhance.tableNamed", { name: caption }) : t("enhance.table", { index }),
    );
    table.replaceWith(box);
    box.append(table);
    undo.push(() => box.replaceWith(table));
  }
}

function codeBlocks(root: Element, undo: (() => void)[]): void {
  // Without the Clipboard API (plain HTTP) a button could only fail.
  if (typeof navigator.clipboard?.writeText !== "function") return;
  for (const pre of root.querySelectorAll("pre")) {
    const code = pre.querySelector("code");
    const button = document.createElement("button");
    button.type = "button";
    button.className = "copy-code";
    button.textContent = t("enhance.copy");
    button.setAttribute("aria-label", t("enhance.copyLabel"));
    let reset = 0;
    const show = (key: "enhance.copied" | "enhance.copyFailed"): void => {
      button.textContent = t(key);
      clearTimeout(reset);
      reset = window.setTimeout(() => (button.textContent = t("enhance.copy")), 2000);
    };
    const copy = (): void => {
      navigator.clipboard.writeText(codeText(pre, code, button)).then(
        () => show("enhance.copied"),
        () => show("enhance.copyFailed"),
      );
    };
    button.addEventListener("click", copy);
    const classes = pre.getAttribute("class");
    pre.classList.add("has-copy");
    pre.prepend(button);
    undo.push(() => {
      clearTimeout(reset);
      button.remove();
      if (classes === null) pre.removeAttribute("class");
      else pre.setAttribute("class", classes);
    });
  }
}

/** The text a code block copies: its `<code>`, else the block without the button. */
export function codeText(pre: Element, code: Element | null, button: Element): string {
  if (code) return code.textContent ?? "";
  return [...pre.childNodes]
    .filter((node) => node !== button)
    .map((node) => node.textContent ?? "")
    .join("");
}

function headingAnchors(root: Element, undo: (() => void)[]): void {
  for (const heading of root.querySelectorAll("h1[id], h2[id], h3[id], h4[id], h5[id], h6[id]")) {
    const anchor = document.createElement("a");
    anchor.className = "heading-anchor";
    // The page's `<base>` points at the app's root: a bare `#id` would leave the page.
    anchor.href = `${location.pathname}${location.search}#${encodeURIComponent(heading.id)}`;
    anchor.textContent = "#";
    // The outline is the keyboard's way to a section; this is the mouse's.
    anchor.setAttribute("aria-hidden", "true");
    anchor.tabIndex = -1;
    heading.append(anchor);
    undo.push(() => anchor.remove());
  }
}

let calloutCount = 0;

function callouts(root: Element, undo: (() => void)[]): void {
  for (const quote of root.querySelectorAll("blockquote")) {
    const alert = [...quote.classList].find((name) => name.startsWith("markdown-alert-"));
    const first = quote.firstElementChild;
    const marker = first?.tagName === "P" ? CALLOUT.exec(first.textContent ?? "") : null;
    if (!alert && !marker) continue;
    const original = quote.cloneNode(true) as HTMLElement;
    const type = (marker?.[1] ?? alert!.slice("markdown-alert-".length)).toLowerCase();
    const fold = marker?.[2] ?? "";
    const title = document.createElement("div");
    title.className = "callout-title";
    if (marker && first) {
      stripMarker(first, marker[0].length);
      moveFirstLine(first, title);
      if (first.childNodes.length === 0 || (first.textContent ?? "").trim() === "") first.remove();
    }
    if ((title.textContent ?? "").trim() === "") title.textContent = type.charAt(0).toUpperCase() + type.slice(1);
    const content = document.createElement("div");
    content.className = "callout-content";
    content.id = `callout-${++calloutCount}`;
    content.append(...quote.childNodes);
    quote.classList.add("callout");
    quote.dataset.callout = type;
    quote.append(title, content);
    if (fold !== "") foldable(quote, title, content, fold === "-");
    undo.push(() => quote.replaceWith(original));
  }
}

/** Removes the first `length` characters of `element`'s text, across nodes. */
function stripMarker(element: Element, length: number): void {
  let left = length;
  const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
  while (left > 0 && walker.nextNode()) {
    const text = walker.currentNode as Text;
    const cut = Math.min(left, text.data.length);
    text.data = text.data.slice(cut);
    left -= cut;
  }
}

/** Moves `element`'s nodes up to its first line break into `target`. */
function moveFirstLine(element: Element, target: Element): void {
  while (element.firstChild) {
    const node = element.firstChild;
    if (node instanceof HTMLBRElement) {
      node.remove();
      return;
    }
    if (node.nodeType === Node.TEXT_NODE) {
      const text = node as Text;
      const cut = text.data.indexOf("\n");
      if (cut >= 0) {
        target.append(text.data.slice(0, cut));
        text.data = text.data.slice(cut + 1);
        return;
      }
    }
    target.append(node);
  }
}

function foldable(quote: HTMLElement, title: HTMLElement, content: HTMLElement, folded: boolean): void {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "callout-fold";
  button.setAttribute("aria-controls", content.id);
  button.setAttribute("aria-label", `${t("enhance.fold")}: ${(title.textContent ?? "").trim()}`);
  const set = (open: boolean): void => {
    button.setAttribute("aria-expanded", String(open));
    content.hidden = !open;
    quote.classList.toggle("is-collapsed", !open);
  };
  button.addEventListener("click", () => set(content.hidden === true));
  title.prepend(button);
  quote.classList.add("is-collapsible");
  set(!folded);
}

/** Whether each foldable callout below `root` is open, in document order. */
export function foldState(root: Element): boolean[] {
  return [...root.querySelectorAll(".callout.is-collapsible")].map(
    (quote) => !quote.classList.contains("is-collapsed"),
  );
}

/**
 * Opens and folds the foldable callouts below `root` as `state` (from
 * {@link foldState}) says, so a note shown again after a live change keeps
 * the callouts the reader opened or folded. A different number of foldable
 * callouts means the note changed shape: then they stay as written.
 */
export function restoreFolds(root: Element, state: readonly boolean[]): void {
  const quotes = [...root.querySelectorAll(".callout.is-collapsible")];
  if (quotes.length !== state.length) return;
  quotes.forEach((quote, index) => {
    if (quote.classList.contains("is-collapsed") !== state[index]) return;
    quote.querySelector<HTMLButtonElement>(":scope > .callout-title > .callout-fold")?.click();
  });
}

/**
 * Opens the folded callouts around `element`, so a link to a heading inside
 * one shows it. Returns whether any was opened.
 */
export function reveal(element: Element): boolean {
  let opened = false;
  for (let at = element.parentElement; at; at = at.parentElement) {
    if (!at.classList.contains("callout") || !at.classList.contains("is-collapsed")) continue;
    const fold = at.querySelector<HTMLButtonElement>(":scope > .callout-title > .callout-fold");
    if (fold) {
      fold.click();
      opened = true;
    }
  }
  return opened;
}
