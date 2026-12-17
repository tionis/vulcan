// Sites: named navigation scopes of a vault (docs/specs/wiki-shell.md §2,
// §10 slice 2). The site is part of the address (`?site=`); the server
// enforces it on every listing.

import { parseRoute } from "./route";

/** A site as `me` and `notes` describe it. */
export interface SiteInfo {
  name: string;
  title: string;
  /** The folder it shows, `""` for the whole vault. */
  root: string;
  /** The note it opens on; `null`: the root's folder stands in. */
  home: string | null;
  properties: { show: string[]; hide: string[] };
}

/** The implicit site of the whole vault. */
export const ALL_SITE = "all";

export const allSite: SiteInfo = {
  name: ALL_SITE,
  title: "All notes",
  root: "",
  home: null,
  properties: { show: [], hide: [] },
};

/**
 * The site a vault shows: the one the address names when the vault has it,
 * else the vault's default, else `all`.
 */
export function currentSite(
  sites: readonly SiteInfo[] | undefined,
  defaultSite: string | undefined,
  requested: string | null,
): SiteInfo {
  const known = sites ?? [];
  return (
    known.find((site) => site.name === requested) ??
    known.find((site) => site.name === defaultSite) ??
    known.find((site) => site.name === ALL_SITE) ??
    allSite
  );
}

/** The `?site=` value for `site`: `null` for the vault's default. */
export function siteParam(site: string, defaultSite: string | undefined): string | null {
  return site === (defaultSite ?? ALL_SITE) ? null : site;
}

/**
 * `url` keeping the current `site` of `vault` when it names none: rendered
 * notes link vault paths, and following one stays in the site. A link
 * into another vault, the hub or the API keeps none, and a link that
 * names a site (such as "open in All notes") keeps its own.
 */
export function withSite(url: URL, base: URL, site: string | null, vault: string | null): URL {
  if (site === null || url.searchParams.has("site")) return url;
  const route = parseRoute(url.pathname.slice(base.pathname.length), url.search);
  if (route.view === "hub" || route.view === "missing" || route.vault !== vault) return url;
  const kept = new URL(url);
  kept.searchParams.set("site", site);
  return kept;
}

/** Whether `path` lies under `root` (`""`: the whole vault). */
export function underRoot(path: string, root: string): boolean {
  return root === "" || path.startsWith(`${root}/`);
}

/** `path` without the site's root, for labels; unchanged outside it. */
export function stripRoot(path: string, root: string): string {
  return root !== "" && path.startsWith(`${root}/`) ? path.slice(root.length + 1) : path;
}

/**
 * The folders a note's breadcrumbs show, outermost first, each with its
 * vault path and its label: inside the site the root is left out.
 */
export function crumbs(path: string, root: string): { path: string; label: string }[] {
  const shown = stripRoot(path, root);
  const prefix = shown === path ? "" : `${root}/`;
  const parts = shown.split("/").slice(0, -1);
  return parts.map((label, index) => ({
    path: prefix + parts.slice(0, index + 1).join("/"),
    label,
  }));
}

/** The properties a note's page shows: `show` (in order) when set, never `hide`. */
export function visibleProperties<T>(
  entries: readonly [string, T][],
  properties: SiteInfo["properties"],
): [string, T][] {
  const hidden = new Set(properties.hide);
  if (properties.show.length === 0) return entries.filter(([key]) => !hidden.has(key));
  const byKey = new Map(entries);
  return properties.show.flatMap((key) =>
    byKey.has(key) && !hidden.has(key) ? [[key, byKey.get(key) as T] as [string, T]] : [],
  );
}
