// The current route, kept in step with the address bar.
import { parseRoute, routePath, type Route } from "./route";

const base = new URL(document.baseURI);

function current(): Route {
  const below = location.pathname.startsWith(base.pathname)
    ? location.pathname.slice(base.pathname.length)
    : "";
  return parseRoute(below, location.search);
}

export const router = $state({ route: current() });

/** Shows `route`, adding a history entry unless `replace`. */
export function go(route: Route, replace = false): void {
  const target = new URL(routePath(route), base);
  if (replace) history.replaceState(null, "", target);
  else history.pushState(null, "", target);
  router.route = current();
}

/** The address of `route`, for links. */
export function href(route: Route): string {
  const url = new URL(routePath(route), base);
  return url.pathname + url.search;
}

window.addEventListener("popstate", () => {
  router.route = current();
});

// Same-origin links below the base are handled here instead of reloading.
document.addEventListener("click", (event) => {
  if (event.defaultPrevented || event.button !== 0) return;
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const anchor = (event.target as Element | null)?.closest("a");
  if (!anchor || anchor.target || anchor.hasAttribute("download")) return;
  const url = new URL(anchor.href, location.href);
  if (url.origin !== location.origin || !url.pathname.startsWith(base.pathname)) return;
  event.preventDefault();
  history.pushState(null, "", url);
  router.route = current();
});
