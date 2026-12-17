// Hover previews of links to notes: which links have one, and the previews
// already fetched.

import { parseRoute } from "./route";

/** The note (and heading fragment) a preview shows. */
export interface PreviewTarget {
  path: string;
  heading: string | null;
}

/**
 * The note an app link points at, when it is one in `vault`
 * (`<base><vault>/n/<path>#<fragment>`); `null` for anything else.
 */
export function previewTarget(href: string, base: URL, vault: string): PreviewTarget | null {
  let url: URL;
  try {
    url = new URL(href, base);
  } catch {
    return null;
  }
  if (url.origin !== base.origin || !url.pathname.startsWith(base.pathname)) return null;
  const route = parseRoute(url.pathname.slice(base.pathname.length), url.search);
  if (route.view !== "note" || route.vault !== vault) return null;
  const fragment = decodeURIComponent(url.hash.replace(/^#/, ""));
  return { path: route.path, heading: fragment === "" ? null : fragment };
}

const key = (target: PreviewTarget): string => `${target.path}#${target.heading ?? ""}`;

/**
 * Previews by target, each fetched once until `clear()` (the vault changed).
 * A failed fetch is forgotten, so hovering again retries it. Holds at most
 * `limit` previews, dropping the least recently used.
 */
export class PreviewCache<T> {
  private readonly entries = new Map<string, Promise<T>>();

  constructor(
    private readonly load: (target: PreviewTarget) => Promise<T>,
    private readonly limit = 100,
  ) {}

  get(target: PreviewTarget): Promise<T> {
    const id = key(target);
    const known = this.entries.get(id);
    if (known) {
      this.entries.delete(id);
      this.entries.set(id, known);
      return known;
    }
    const loading = this.load(target);
    this.entries.set(id, loading);
    loading.catch(() => {
      if (this.entries.get(id) === loading) this.entries.delete(id);
    });
    while (this.entries.size > this.limit) {
      const oldest = this.entries.keys().next().value;
      if (oldest === undefined) break;
      this.entries.delete(oldest);
    }
    return loading;
  }

  clear(): void {
    this.entries.clear();
  }

  get size(): number {
    return this.entries.size;
  }
}
