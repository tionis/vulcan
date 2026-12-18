// What a navigation does once the new page is ready: scroll (back to where
// the reader was, to the fragment, or to the top), move focus to the page's
// heading and announce it, so client routing reads like page loads
// (docs/specs/wiki-shell.md §5.2).

import { reveal } from "./enhance";
import { t } from "./strings";

export type NavigationKind = "initial" | "push" | "pop";

interface Pending {
  kind: NavigationKind;
  /** Where a history entry was scrolled to when it was left. */
  scrollY: number | null;
}

// A reload comes back to where the page was: the entry kept its scroll.
let pending: Pending | null = { kind: "initial", scrollY: savedScroll() };

/** Starts a navigation; the page that shows next calls {@link settle}. */
export function beginNavigation(kind: NavigationKind, scrollY: number | null = null): void {
  pending = { kind, scrollY };
}

/** Whether a navigation waits for its page to {@link settle}. */
export const unsettled = (): boolean => pending !== null;

/** Keeps how far the current history entry is scrolled, for coming back. */
export function saveScroll(): void {
  const state = (history.state ?? {}) as Record<string, unknown>;
  history.replaceState({ ...state, scrollY: window.scrollY }, "");
}

/** How far the current history entry was scrolled, when it says. */
export function savedScroll(): number | null {
  const value = (history.state as { scrollY?: unknown } | null)?.scrollY;
  return typeof value === "number" ? value : null;
}

/**
 * The element a fragment names below `root`: by id, else the heading whose
 * text it is (Obsidian links name headings by their text).
 */
export function fragmentTarget(root: ParentNode, hash: string): HTMLElement | null {
  let wanted: string;
  try {
    wanted = decodeURIComponent(hash.replace(/^#/, ""));
  } catch {
    wanted = hash.replace(/^#/, "");
  }
  if (wanted === "") return null;
  const byId = root.querySelector(`[id="${CSS.escape(wanted)}"]`);
  if (byId instanceof HTMLElement) return byId;
  const text = wanted.trim().toLowerCase();
  for (const heading of root.querySelectorAll<HTMLElement>("h1, h2, h3, h4, h5, h6")) {
    const own = [...heading.childNodes]
      .filter((node) => !(node instanceof HTMLElement && node.classList.contains("heading-anchor")))
      .map((node) => node.textContent ?? "")
      .join("")
      .trim()
      .toLowerCase();
    if (own === text) return heading;
  }
  return null;
}

/**
 * Finishes the navigation in progress once its page shows `title`: puts
 * the scroll where it belongs (back where the entry was, to the fragment,
 * or to the top), and after a client navigation moves focus to `focus`
 * (the page's heading). Focus on a heading that says the title is
 * announced by it, so only other targets announce the title as well.
 * Called once per navigation; later calls do nothing.
 */
export function settle(focus: HTMLElement | null, title: string, siteTitle: string): void {
  document.title = title === "" || title === siteTitle ? siteTitle : `${title} · ${siteTitle}`;
  const current = pending;
  if (current === null) return;
  pending = null;
  const target = location.hash ? fragmentTarget(document, location.hash) : null;
  if (current.kind !== "push" && current.scrollY !== null) {
    window.scrollTo(0, current.scrollY);
  } else if (target) {
    reveal(target);
    target.scrollIntoView({ block: "start" });
  } else if (current.kind !== "initial") {
    window.scrollTo(0, 0);
  }
  if (current.kind === "initial") return;
  if (focus) {
    if (!focus.hasAttribute("tabindex")) focus.tabIndex = -1;
    focus.focus({ preventScroll: true });
  }
  if (!focus || (focus.textContent ?? "").trim() !== title.trim()) {
    announce(t("route.loaded", { title: document.title }));
  }
}

/**
 * Follows a fragment link within the page: opens the folded callout the
 * target is in, which the browser cannot scroll to while it is hidden.
 */
export function followFragment(hash: string): void {
  const target = hash ? fragmentTarget(document, hash) : null;
  if (target && reveal(target)) target.scrollIntoView({ block: "start" });
}

/** Says `text` through the route announcer (a polite live region). */
export function announce(text: string): void {
  const region = document.getElementById("route-announcer");
  if (!region) return;
  region.textContent = "";
  // A change after a tick is announced even when the text repeats.
  window.setTimeout(() => (region.textContent = text), 50);
}
