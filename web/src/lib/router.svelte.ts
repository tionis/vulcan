// The current route and site, kept in step with the address bar.
import { parseRoute, parseSite, routePath, type Route } from "./route";
import { withSite } from "./sites";
import { beginNavigation, followFragment, saveScroll, savedScroll } from "./navigation";

const base = new URL(document.baseURI);

function current(): Route {
  const below = location.pathname.startsWith(base.pathname)
    ? location.pathname.slice(base.pathname.length)
    : "";
  return parseRoute(below, location.search);
}

/**
 * `route`, the site the address names (`null`: the vault's default), and a
 * count of navigations, which views watch to settle.
 */
export const router = $state({ route: current(), site: parseSite(location.search), visits: 0 });

// Scrolling back is the app's: the browser would restore before the page is there.
history.scrollRestoration = "manual";

function update(): void {
  router.route = current();
  router.site = parseSite(location.search);
  router.visits += 1;
}

/** Adds a history entry for `target`, keeping how far the page it leaves was scrolled. */
function push(target: URL, replace: boolean): void {
  saveScroll();
  if (replace) history.replaceState(null, "", target);
  else history.pushState(null, "", target);
  // Replacing the entry (a search as it is typed) keeps scroll and focus.
  if (!replace) beginNavigation("push");
  update();
}

/**
 * Shows `route` in `site` (the current one unless given), adding a history
 * entry unless `replace`, at the heading `fragment` names if given.
 */
export function go(
  route: Route,
  replace = false,
  site: string | null = router.site,
  fragment: string | null = null,
): void {
  const target = new URL(routePath(route, site), base);
  if (fragment) target.hash = fragment;
  // A heading of the page shown: no new page, only the scroll.
  if (fragment && target.pathname === location.pathname && target.search === location.search) {
    history.pushState(null, "", target);
    followFragment(target.hash);
    return;
  }
  push(target, replace);
}

/** The vault the address shows, if any. */
const currentVault = (): string | null =>
  router.route.view === "missing" ? null : router.route.vault;

/**
 * Gives the links below `root` (a rendered note) the current site, so a
 * link opened in a new tab or copied keeps it as a click does, and points
 * its links within the note at the page shown.
 */
export function keepSite(root: HTMLElement): void {
  for (const anchor of root.querySelectorAll<HTMLAnchorElement>("a[href]")) {
    // A link within the note (`[[#Heading]]`) is a bare fragment, which the
    // `<base>` would resolve against the app's root: it names this page.
    const raw = anchor.getAttribute("href") ?? "";
    if (raw.startsWith("#")) {
      anchor.setAttribute("href", `${location.pathname}${location.search}${raw}`);
      continue;
    }
    const url = new URL(anchor.href, location.href);
    if (url.origin !== location.origin || !url.pathname.startsWith(base.pathname)) continue;
    const kept = withSite(url, base, router.site, currentVault());
    if (kept !== url) anchor.setAttribute("href", kept.pathname + kept.search + kept.hash);
  }
}

/** The address of `route` in `site` (the current one unless given), for links. */
export function href(route: Route, site: string | null = router.site): string {
  const url = new URL(routePath(route, site), base);
  return url.pathname + url.search;
}

window.addEventListener("popstate", () => {
  // A fragment link within the page is the browser's own; only a new page settles.
  const before = `${router.route.view}:${JSON.stringify(router.route)}:${router.site}`;
  const route = current();
  const site = parseSite(location.search);
  if (`${route.view}:${JSON.stringify(route)}:${site}` === before) return;
  beginNavigation("pop", savedScroll());
  update();
});
window.addEventListener("hashchange", () => followFragment(location.hash));
let saving = 0;
window.addEventListener(
  "scroll",
  () => {
    clearTimeout(saving);
    saving = window.setTimeout(saveScroll, 150);
  },
  { passive: true },
);
window.addEventListener("pagehide", saveScroll);

// Same-origin links below the base are handled here instead of reloading.
// Links in rendered notes are vault paths without a site: they keep the
// current one.
document.addEventListener("click", (event) => {
  if (event.defaultPrevented || event.button !== 0) return;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const anchor = (event.target as Element | null)?.closest("a");
  if (!anchor || anchor.target || anchor.hasAttribute("download")) return;
  const url = new URL(anchor.href, location.href);
  if (url.origin !== location.origin || !url.pathname.startsWith(base.pathname)) return;
  // A fragment of the page shown: the browser scrolls to it.
  if (url.hash !== "" && url.pathname === location.pathname && url.search === location.search) return;
  event.preventDefault();
  push(withSite(url, base, router.site, currentVault()), false);
});

/** An address within the page shown, for fragment links (the `<base>` points elsewhere). */
export const fragmentHref = (id: string): string =>
  `${location.pathname}${location.search}#${encodeURIComponent(id)}`;
