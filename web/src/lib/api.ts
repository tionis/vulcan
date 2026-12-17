// The wiki API (`<endpoint>/app/api/…`, docs/specs/web-app.md §8).

import type { GraphData } from "./graph";

export interface VaultAccess {
  id: string;
  human?: string | null;
  profile?: string | null;
  operator?: boolean;
  /** Set when this person's profile cannot be used here. */
  error?: { code: string; message: string } | null;
}

export interface Me {
  signed_in: boolean;
  subject: string | null;
  vaults: VaultAccess[];
  sign_in: boolean;
  version: string;
}

export interface NoteIdentity {
  path: string;
  filename: string;
  aliases: string[];
}

export interface OutlineSection {
  id: string;
  heading?: string;
  heading_path?: string[];
  level: number;
  start_line: number;
  end_line: number;
}

export interface OutgoingLink {
  raw_text: string;
  link_kind: string;
  display_text: string | null;
  resolved_target_path: string | null;
  resolution_status: string;
}

export interface Backlink {
  source_path: string;
  raw_text: string;
  link_kind: string;
  display_text: string | null;
}

export interface NoteInfo {
  word_count: number;
  heading_count: number;
  outgoing_link_count: number;
  backlink_count: number;
  tag_count: number;
  file_size: number;
  [key: string]: unknown;
}

export interface NoteView {
  path: string;
  html: string;
  frontmatter: Record<string, unknown> | null;
  content_hash: string;
  diagnostics: { kind: string; message: string }[];
  outline: OutlineSection[];
  links: OutgoingLink[];
  backlinks: Backlink[];
  info: NoteInfo;
}

export interface NotePreview {
  path: string;
  heading: string | null;
  html: string;
  truncated: boolean;
}

export interface SearchHit {
  document_path: string;
  section_id?: string;
  heading_path?: string[];
  matched_line?: number;
  snippet?: string;
}

export interface SearchPage {
  hits: SearchHit[];
  page: { has_more: boolean; next_cursor?: string | null };
}

export interface TagCount {
  name: string;
  count: number;
}

export interface PropertyKey {
  key: string;
  /** How many readable notes use it. */
  count: number;
  types: string[];
}

export interface PropertyValue {
  value: string;
  count: number;
  notes: string[];
}

export interface HistoryEntry {
  commit: string;
  short: string;
  author: string;
  /** ISO 8601. */
  committed_at: string;
  summary: string;
}

export interface NoteHistory {
  path: string;
  entries: HistoryEntry[];
  /** Why there is no history: `not_a_repository` or `git_not_permitted`. */
  unavailable: string | null;
}

/** An answer the API refused, with its HTTP status and error code. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

/** The app's base address (`<endpoint>/app/`), from the page's `<base>`. */
export const appBase = (): URL => new URL(document.baseURI);

/**
 * Where to sign in so that the app opens again afterwards, at `path` (the
 * address shown now). The server keeps the path with the sign-in; the
 * fragment never reaches it, so {@link rememberFragment} keeps it here.
 */
export function signInHref(
  path: string = location.pathname + location.search,
  base: URL = appBase(),
): string {
  const url = new URL("../hub/login", base);
  url.searchParams.set("to", "app");
  url.searchParams.set("return", path);
  return url.href;
}

const FRAGMENT_KEY = "vulcan.sign-in-fragment";

/** Keeps the address's fragment for {@link restoreFragment} after sign-in. */
export function rememberFragment(storage: Storage = sessionStorage): void {
  if (location.hash === "") storage.removeItem(FRAGMENT_KEY);
  else storage.setItem(FRAGMENT_KEY, JSON.stringify({ path: location.pathname, hash: location.hash }));
}

/** Puts back the fragment kept before sign-in, once, on the same page. */
export function restoreFragment(storage: Storage = sessionStorage): void {
  const kept = storage.getItem(FRAGMENT_KEY);
  if (kept === null) return;
  storage.removeItem(FRAGMENT_KEY);
  try {
    const { path, hash } = JSON.parse(kept) as { path?: unknown; hash?: unknown };
    if (path === location.pathname && typeof hash === "string" && hash.startsWith("#") && location.hash === "") {
      history.replaceState(history.state, "", location.pathname + location.search + hash);
    }
  } catch {
    // A damaged entry is dropped.
  }
}

/** The address of an API route below `app/api/`. */
export function apiUrl(base: URL, route: string, params: Record<string, string> = {}): URL {
  const url = new URL(`api/${route}`, base);
  for (const [key, value] of Object.entries(params)) url.searchParams.set(key, value);
  return url;
}

const segment = (value: string): string => encodeURIComponent(value);

async function get<T>(route: string, params?: Record<string, string>): Promise<T> {
  const response = await fetch(apiUrl(appBase(), route, params), {
    credentials: "same-origin",
    headers: { accept: "application/json" },
  });
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const error = (body as { error?: { code?: string; message?: string } } | null)?.error;
    throw new ApiError(
      response.status,
      error?.code ?? "failed",
      error?.message ?? `${response.status} ${response.statusText}`,
    );
  }
  return body as T;
}

export const api = {
  me: () => get<Me>("me"),
  notes: (vault: string) =>
    get<{ notes: NoteIdentity[] }>(`${segment(vault)}/notes`).then((body) => body.notes),
  note: (vault: string, path: string) => get<NoteView>(`${segment(vault)}/note`, { path }),
  preview: (vault: string, path: string, heading: string | null) =>
    get<NotePreview>(`${segment(vault)}/preview`, { path, ...(heading ? { heading } : {}) }),
  history: (vault: string, path: string) =>
    get<NoteHistory>(`${segment(vault)}/history`, { path }),
  graph: (vault: string, around?: string, depth?: number) =>
    get<GraphData>(`${segment(vault)}/graph`, {
      ...(around ? { around } : {}),
      ...(depth ? { depth: String(depth) } : {}),
    }),
  search: (vault: string, query: string, cursor?: string) =>
    get<SearchPage>(`${segment(vault)}/search`, {
      q: query,
      limit: "30",
      ...(cursor ? { cursor } : {}),
    }),
  tags: (vault: string) =>
    get<{ tags: TagCount[] }>(`${segment(vault)}/tags`).then((body) => body.tags),
  properties: (vault: string) =>
    get<{ properties: PropertyKey[] }>(`${segment(vault)}/properties`).then(
      (body) => body.properties,
    ),
  propertyValues: (vault: string, key: string) =>
    get<{ key: string; values: PropertyValue[] }>(`${segment(vault)}/properties`, { key }).then(
      (body) => body.values,
    ),
  tagNotes: (vault: string, tag: string) =>
    get<{ notes: NoteIdentity[] }>(
      `${segment(vault)}/tags/${tag.split("/").map(segment).join("/")}`,
    ).then((body) => body.notes),
};
