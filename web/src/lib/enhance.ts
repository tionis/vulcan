// Behaviour on server HTML (docs/specs/wiki-shell.md §5.1): one idempotent
// `enhance(root)` that returns its cleanup, so the same pass serves notes,
// folder pages, previews and live updates. Each change remembers what it
// replaced, and the cleanup puts it back exactly.

import { t } from "./strings";

const cleanups = new WeakMap<Element, () => void>();

/**
 * Enhances the rendered HTML below `root`: tables scroll inside a
 * focusable, labelled box, code blocks get a copy button, and headings with
 * an id get an anchor link. Callouts come marked up by the renderer, the
 * foldable ones as `<details>`. Enhancing again first undoes the last
 * pass, so twice is the same as once.
 */
export function enhance(root: Element): () => void {
  cleanups.get(root)?.();
  const undo: (() => void)[] = [];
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

/** The foldable callouts below `root`, in document order. */
function foldables(root: Element): HTMLDetailsElement[] {
  return [...root.querySelectorAll<HTMLDetailsElement>("details.callout")];
}

/** Whether each foldable callout below `root` is open, in document order. */
export function foldState(root: Element): boolean[] {
  return foldables(root).map((callout) => callout.open);
}

/**
 * Opens and folds the foldable callouts below `root` as `state` (from
 * {@link foldState}) says, so a note shown again after a live change keeps
 * the callouts the reader opened or folded. A different number of foldable
 * callouts means the note changed shape: then they stay as written.
 */
export function restoreFolds(root: Element, state: readonly boolean[]): void {
  const callouts = foldables(root);
  if (callouts.length !== state.length) return;
  callouts.forEach((callout, index) => {
    callout.open = state[index]!;
  });
}

/**
 * Opens the folded callouts around `element`, so a link to a heading inside
 * one shows it. Returns whether any was opened.
 */
export function reveal(element: Element): boolean {
  let opened = false;
  for (let at = element.parentElement; at; at = at.parentElement) {
    if (at instanceof HTMLDetailsElement && !at.open) {
      at.open = true;
      opened = true;
    }
  }
  return opened;
}
