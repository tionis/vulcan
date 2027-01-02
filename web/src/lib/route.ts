// Client routes, relative to the app's base (`<endpoint>/app/`). Every route
// names its vault, so a link shows the same thing on a remote serving
// several (docs/specs/web-app.md §3).

export type Route =
  | { view: "home"; vault: string | null }
  | { view: "note"; vault: string; path: string }
  /** A JSON Canvas file, drawn (roadmap 18.5). */
  | { view: "canvas"; vault: string; path: string }
  /** An Excalidraw drawing, drawn (roadmap 18.8.3). */
  | { view: "drawing"; vault: string; path: string }
  /** A folder page; `""` is the site's root. */
  | { view: "folder"; vault: string; path: string }
  | { view: "search"; vault: string; query: string }
  | { view: "graph"; vault: string }
  | { view: "tags"; vault: string; tag: string | null }
  | { view: "properties"; vault: string; key: string | null }
  | { view: "hub"; vault: string; section: string; id: string | null }
  /** Work: the task notes, or one task's item page (`slug`). */
  | { view: "work"; vault: string; slug: string | null }
  /** Create a note (in `folder` when given) or capture into the inbox (roadmap 14.2). */
  | { view: "new"; vault: string; folder: string | null }
  /** Move, rename or delete one note, with previews (roadmap 14.2). */
  | { view: "manage"; vault: string; path: string }
  /** One note in the co-editing editor (roadmap 14.1, design web-coediting §11). */
  | { view: "edit"; vault: string; path: string }
  /** One note's history: timeline, diffs, pending changes, restore (roadmap 14.3). */
  | { view: "history"; vault: string; path: string }
  /** The changes not committed yet, across the readable files (roadmap 14.3). */
  | { view: "changes"; vault: string }
  /** The operator views: vault status and daemon health (roadmap 13.2). */
  | { view: "admin"; vault: string; section: string }
  /**
   * Hub pairing's Pair page, where an operator enters an agent's code. Its
   * address is `pair` with no vault (`vulcan hub pair` prints it), or
   * `<vault>/pair`; a vault named `pair` keeps its other pages.
   */
  | { view: "pair"; vault: string | null }
  | { view: "missing"; path: string };

const decode = (segments: string[]): string =>
  segments.map((segment) => decodeURIComponent(segment)).join("/");

/** Parses a path below the base (no leading slash) and its query string. */
export function parseRoute(path: string, search = ""): Route {
  const segments = path.split("/").filter((segment) => segment !== "");
  const [vaultSegment, view, ...rest] = segments;
  if (vaultSegment === undefined) return { view: "home", vault: null };
  if (vaultSegment === "pair" && view === undefined) return { view: "pair", vault: null };
  const vault = decodeURIComponent(vaultSegment);
  const query = new URLSearchParams(search);
  switch (view) {
    case undefined:
      return { view: "home", vault };
    case "n":
      return rest.length > 0
        ? { view: "note", vault, path: decode(rest) }
        : { view: "home", vault };
    case "c":
      return rest.length > 0
        ? { view: "canvas", vault, path: decode(rest) }
        : { view: "home", vault };
    case "d":
      return rest.length > 0
        ? { view: "drawing", vault, path: decode(rest) }
        : { view: "home", vault };
    case "f":
      return { view: "folder", vault, path: decode(rest) };
    case "search":
      return { view: "search", vault, query: query.get("q") ?? "" };
    case "graph":
      return { view: "graph", vault };
    case "tags":
      return { view: "tags", vault, tag: rest.length > 0 ? decode(rest) : null };
    case "properties":
      return { view: "properties", vault, key: rest.length > 0 ? decode(rest) : null };
    case "hub": {
      const [section, ...id] = rest;
      return {
        view: "hub",
        vault,
        // Needs me is the hub's default page (docs/specs/hub-attention.md §7.3).
        section: section ?? "needs-me",
        id: id.length > 0 ? decode(id) : null,
      };
    }
    case "work":
      return { view: "work", vault, slug: rest.length > 0 ? decode(rest) : null };
    case "new":
      return { view: "new", vault, folder: query.get("folder") || null };
    case "m":
      return rest.length > 0
        ? { view: "manage", vault, path: decode(rest) }
        : { view: "home", vault };
    case "e":
      return rest.length > 0
        ? { view: "edit", vault, path: decode(rest) }
        : { view: "home", vault };
    case "h":
      return rest.length > 0
        ? { view: "history", vault, path: decode(rest) }
        : { view: "home", vault };
    case "changes":
      return { view: "changes", vault };
    case "admin":
      return { view: "admin", vault, section: rest[0] ?? "vaults" };
    case "pair":
      return { view: "pair", vault };
    default:
      return { view: "missing", path };
  }
}

/**
 * The site a route shows (`?site=`), or `null` for the vault's default site
 * (docs/specs/wiki-shell.md §2.4). A site scopes navigation only: note
 * routes keep vault paths whatever the site.
 */
export function parseSite(search = ""): string | null {
  const site = new URLSearchParams(search).get("site");
  return site === null || site === "" ? null : site;
}

const encode = (path: string): string =>
  path.split("/").map((segment) => encodeURIComponent(segment)).join("/");

/**
 * The path below the base that shows `route` in `site` (`null`: the
 * vault's default, left out of the address). The hub and the vault list
 * have no site.
 */
export function routePath(route: Route, site: string | null = null): string {
  const path = basePath(route);
  if (
    site === null ||
    route.view === "hub" ||
    route.view === "work" ||
    route.view === "admin" ||
    route.view === "pair" ||
    route.view === "missing" ||
    route.vault === null
  ) {
    return path;
  }
  return `${path}${path.includes("?") ? "&" : "?"}${new URLSearchParams({ site })}`;
}

function basePath(route: Route): string {
  switch (route.view) {
    case "home":
      return route.vault === null ? "" : `${encodeURIComponent(route.vault)}/`;
    case "note":
      return `${encodeURIComponent(route.vault)}/n/${encode(route.path)}`;
    case "canvas":
      return `${encodeURIComponent(route.vault)}/c/${encode(route.path)}`;
    case "drawing":
      return `${encodeURIComponent(route.vault)}/d/${encode(route.path)}`;
    case "folder":
      return `${encodeURIComponent(route.vault)}/f/${encode(route.path)}`;
    case "search":
      return `${encodeURIComponent(route.vault)}/search?${new URLSearchParams({ q: route.query })}`;
    case "graph":
      return `${encodeURIComponent(route.vault)}/graph`;
    case "tags":
      return `${encodeURIComponent(route.vault)}/tags${route.tag === null ? "" : `/${encode(route.tag)}`}`;
    case "properties":
      return `${encodeURIComponent(route.vault)}/properties${
        route.key === null ? "" : `/${encodeURIComponent(route.key)}`
      }`;
    case "hub":
      return `${encodeURIComponent(route.vault)}/hub/${encodeURIComponent(route.section)}${
        route.id === null ? "" : `/${encode(route.id)}`
      }`;
    case "work":
      return `${encodeURIComponent(route.vault)}/work${
        route.slug === null ? "" : `/${encodeURIComponent(route.slug)}`
      }`;
    case "new":
      return `${encodeURIComponent(route.vault)}/new${
        route.folder === null ? "" : `?${new URLSearchParams({ folder: route.folder })}`
      }`;
    case "manage":
      return `${encodeURIComponent(route.vault)}/m/${encode(route.path)}`;
    case "edit":
      return `${encodeURIComponent(route.vault)}/e/${encode(route.path)}`;
    case "history":
      return `${encodeURIComponent(route.vault)}/h/${encode(route.path)}`;
    case "changes":
      return `${encodeURIComponent(route.vault)}/changes`;
    case "admin":
      return `${encodeURIComponent(route.vault)}/admin/${encodeURIComponent(route.section)}`;
    case "pair":
      return route.vault === null ? "pair" : `${encodeURIComponent(route.vault)}/pair`;
    case "missing":
      return route.path;
  }
}
