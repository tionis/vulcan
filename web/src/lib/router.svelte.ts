// The current route and site, kept in step with the address bar.
import { parseRoute, parseSite, routePath, type Route } from "./route";
import { withSite } from "./sites";

const base = new URL(document.baseURI);

function current(): Route {
  const below = location.pathname.startsWith(base.pathname)
    ? location.pathname.slice(base.pathname.length)
    : "";
  return parseRoute(below, location.search);
}

/** `route`, and the site the address names (`null`: the vault's default). */
export const router = $state({ route: current(), site: parseSite(location.search) });

function update(): void {
  router.route = current();
  router.site = parseSite(location.search);
}

/**
 * Shows `route` in `site` (the current one unless given), adding a history
 * entry unless `replace`.
 */
export function go(route: Route, replace = false, site: string | null = router.site): void {
  const target = new URL(routePath(route, site), base);
  if (replace) history.replaceState(null, "", target);
  else history.pushState(null, "", target);
  update();
}

/** The vault the address shows, if any. */
const currentVault = (): string | null =>
  router.route.view === "missing" ? null : router.route.vault;

/**
 * Gives the links below `root` (a rendered note) the current site, so a
 * link opened in a new tab or copied keeps it as a click does.
 */
export function keepSite(root: HTMLElement): void {
  for (const anchor of root.querySelectorAll<HTMLAnchorElement>("a[href]")) {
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

window.addEventListener("popstate", update);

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
  event.preventDefault();
  history.pushState(null, "", withSite(url, base, router.site, currentVault()));
  update();
});
