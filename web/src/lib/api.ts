// The wiki API (`<endpoint>/app/api/…`, docs/specs/web-app.md §8).

import type { CompletionAnswer, CompletionRequest } from "./collab/assist";
import type { GraphData } from "./graph";
import type { SiteInfo } from "./sites";
import type { WorkItem, WorkList } from "./work";

export interface VaultAccess {
  id: string;
  human?: string | null;
  profile?: string | null;
  operator?: boolean;
  /** Set when this person's profile cannot be used here. */
  error?: { code: string; message: string } | null;
  /** The vault's sites, `all` first. */
  sites?: SiteInfo[];
  /** The site the app opens. */
  default_site?: string;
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
  /** The title readers see: the `title` property, else the first H1, else the file name. */
  title?: string;
  /** Whether the note's first H1 says its title. */
  h1_is_title?: boolean;
  /** The folder this note is the folder note of, by the vault's convention. */
  folder_note?: string | null;
}

/** A heading as the renderer emitted it, with its element id. */
export interface RenderedHeading {
  level: number;
  text: string;
  id: string;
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
  /** The site it was read through. */
  site?: string;
  /** Readable, but not one of the site's pages. */
  outside?: boolean;
  title: string;
  /** Whether the note's first H1 says its title; a leading one is then not shown. */
  h1_is_title: boolean;
  /** The headings of `html`, in order, with their ids. */
  headings: RenderedHeading[];
  html: string;
  /** The drawing view's address when the note is an Excalidraw drawing (roadmap 18.8.3). */
  drawing_href?: string | null;
  frontmatter: Record<string, unknown> | null;
  content_hash: string;
  diagnostics: { kind: string; message: string }[];
  outline: OutlineSection[];
  links: OutgoingLink[];
  backlinks: Backlink[];
  info: NoteInfo;
}

/** A template the create form offers. */
export interface TemplateEntry {
  name: string;
  source: string;
  path: string;
}

export interface CreateRequest {
  path: string;
  template?: string;
  body?: string;
  dry_run?: boolean;
}

/** A created note, or with `dry_run` the one that would be. */
export interface CreateAnswer {
  path: string;
  dry_run?: boolean;
  would_create?: boolean;
  template?: string | null;
}

/** A move and the link rewrites it makes (or would make). */
export interface MoveAnswer {
  dry_run: boolean;
  source_path: string;
  destination_path: string;
  rewritten_files: { path: string; changes: { before: string; after: string }[] }[];
  navigation_warning?: string;
}

/** A delete and the links it leaves broken (or would). */
export interface DeleteAnswer {
  path: string;
  dry_run: boolean;
  deleted: boolean;
  backlink_count: number;
  backlinks: Backlink[];
}

export interface CaptureAnswer {
  path: string;
  appended?: boolean;
  dry_run?: boolean;
  would_create?: boolean;
}

/** A JSON Canvas file or `.excalidraw` drawing the reader may read (roadmap 18.5, 18.8.3). */
export interface CanvasEntry {
  path: string;
  /** Its file name without `.canvas` or `.excalidraw`. */
  title: string;
  kind?: "canvas" | "drawing";
}

interface CanvasNodeBase {
  id: string;
  x: number;
  y: number;
  width: number;
  height: number;
  /** A preset `1`–`6` or a hex colour. */
  color?: string;
}

/** What a file node refers to, as this reader may see it. */
export type CanvasFileRef =
  | {
      status: "note";
      path: string;
      title: string;
      heading: string | null;
      href: string;
      /** The start of the note, or of `heading`'s section, rendered. */
      html: string;
      truncated: boolean;
      outside?: boolean | null;
    }
  | {
      status: "file" | "canvas" | "drawing";
      path: string;
      title: string;
      href: string;
      media_type: string;
      image: boolean;
    }
  /** Missing or not readable, alike. */
  | { status: "unavailable" };

export type CanvasNode =
  | (CanvasNodeBase & { type: "text"; text: string; html: string })
  | (CanvasNodeBase & { type: "file"; file: string; subpath?: string; ref: CanvasFileRef })
  | (CanvasNodeBase & { type: "link"; url: string })
  | (CanvasNodeBase & {
      type: "group";
      label?: string;
      background?: string;
      background_style?: "cover" | "ratio" | "repeat";
      /** The background image's address, when the reader may read it. */
      background_href?: string;
    });

export type CanvasSide = "top" | "right" | "bottom" | "left";

export interface CanvasEdge {
  id: string;
  from_node: string;
  from_side?: CanvasSide;
  from_end: "none" | "arrow";
  to_node: string;
  to_side?: CanvasSide;
  to_end: "none" | "arrow";
  color?: string;
  label?: string;
}

export interface CanvasData {
  path: string;
  title: string;
  site: string;
  /** In z-order: the first is drawn at the bottom. */
  nodes: CanvasNode[];
  edges: CanvasEdge[];
}

/** Where an element of a drawing links, as this reader may follow it. */
export type DrawingLink =
  | { status: "note"; path: string; title: string; heading: string | null; href: string }
  | { status: "file" | "canvas" | "drawing"; path: string; title: string; href: string }
  | { status: "external"; url: string }
  /** Missing or not readable, alike. */
  | { status: "unavailable" };

/** An image element's picture: a vault file, the drawing's own image data, or neither. */
export type DrawingImage =
  | { status: "file"; path: string; href: string }
  | { status: "embedded"; href: string }
  | { status: "unavailable" };

/** One element of an Excalidraw drawing, with its style as the drawing writes it. */
export interface DrawingElement {
  id: string;
  /** `rectangle`, `ellipse`, `diamond`, `arrow`, `line`, `freedraw`, `text`, `image`, `frame`, … */
  type: string;
  x: number;
  y: number;
  width: number;
  height: number;
  /** Radians, clockwise, about the element's middle. */
  angle?: number;
  stroke_color?: string;
  background_color?: string;
  fill_style?: string;
  stroke_width?: number;
  stroke_style?: string;
  roughness?: number;
  /** 0–100. */
  opacity?: number;
  roundness?: { type: number; value?: number } | null;
  /** Linear elements' points, relative to `x`, `y`. */
  points?: [number, number][];
  start_arrowhead?: string | null;
  end_arrowhead?: string | null;
  /** A text element's text, wrapped as drawn. */
  text?: string;
  font_size?: number;
  font_family?: number;
  text_align?: string;
  vertical_align?: string;
  line_height?: number;
  container_id?: string | null;
  frame_id?: string | null;
  /** A frame's name. */
  name?: string | null;
  scale?: [number, number];
  link?: DrawingLink;
  image?: DrawingImage;
}

export interface DrawingData {
  path: string;
  title: string;
  site: string;
  /** `excalidraw`, `json` or `compressed-json`: how the drawing is stored. */
  format: string;
  /** The drawing's background colour. */
  background: string | null;
  /** In scene order: the first is drawn at the bottom. */
  elements: DrawingElement[];
}

export interface FolderChild {
  path: string;
  title: string;
}

export interface FolderPage {
  /** The folder's vault path; the site's root when none was asked for. */
  path: string;
  site: string;
  title: string;
  /** The folder note's page, when the folder has one among the pages. */
  note: NoteView | null;
  folders: (FolderChild & { name: string; note: string | null; count: number })[];
  notes: FolderChild[];
}

export interface NotePreview {
  path: string;
  outside?: boolean;
  heading: string | null;
  html: string;
  truncated: boolean;
}

/** The editor's live preview of its own text (`editor/preview`). */
export interface EditorPreview {
  html: string;
  headings: RenderedHeading[];
}

/** A property's type for the properties form (`editor/properties`). */
export interface PropertyField {
  key: string;
  type: "text" | "list" | "number" | "checkbox" | "date" | "datetime" | "object";
  source: "schema" | "vault" | "observed";
  values: unknown[];
  declared: boolean;
  required: boolean;
}

/** One matching section of a note in search results. */
export interface SearchSection {
  heading_path: string[];
  section_id?: string;
  line?: number;
  snippet: string;
  /** Matches in `snippet`, as `[start, end)` UTF-16 offsets. */
  highlights: [number, number][];
}

/** A note in search results, with up to three of its matching sections. */
export interface SearchNote {
  path: string;
  title: string;
  /** What ranked it: its title or an alias, a heading, or the body. */
  matched: "title" | "heading" | "body";
  sections: SearchSection[];
  more_sections: number;
}

/** A page of search results, grouped by note. */
export interface SearchResults {
  query: string;
  site?: string;
  notes: SearchNote[];
  total: number;
  /** Whether the server stopped looking, so more notes may match. */
  capped: boolean;
  offset: number;
  has_more: boolean;
  warnings?: string[];
}

/** One operator the search backend supports, for hints and completion. */
export interface SearchOperator {
  name: string;
  insert: string;
  example: string;
  description: string;
  kind: "text" | "filter" | "scope" | "case" | "syntax";
  completes?: "tag" | "folder" | "property" | "property_value" | "file";
}

export interface SearchCapabilities {
  backend: string;
  syntax: string;
  operators: SearchOperator[];
  sections_per_note: number;
}

export interface TitleIndex {
  site: string;
  entries: { path: string; title: string; aliases: string[]; headings: string[] }[];
}

export interface Completions {
  kind: string;
  items: { value: string; count: number }[];
}

/** A query the server could not parse: why, where, and what to try. */
export class QueryError extends Error {
  constructor(
    message: string,
    readonly suggestions: string[],
    readonly start: number | null,
    readonly end: number | null,
  ) {
    super(message);
  }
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
  /** `null` when the commit also changed files the reader may not see. */
  summary: string | null;
  redacted?: boolean;
  /** The note's path in this commit (before a rename it differs). */
  path?: string;
  /** Whether the commit deleted the note at `path`. */
  deleted?: boolean;
  /** The readable files the commit changed. */
  files?: string[];
}

export interface NoteHistory {
  path: string;
  entries: HistoryEntry[];
  /** The `skip` of the next page of older commits, `null` on the last. */
  next?: number | null;
  /** Whether the note has changes not committed yet. */
  pending?: boolean;
  /** Why there is no history: `not_a_repository` or `git_not_permitted`. */
  unavailable: string | null;
}

/** One side of a diff: a commit as the timeline lists it, or the working tree (`commit: null`). */
export type DiffSide = (HistoryEntry | { commit: null; path: string }) & {
  /** `null` where the commit deleted the note. */
  content: string | null;
};

export interface DiffSides {
  note: string;
  from: DiffSide;
  to: DiffSide;
}

export interface PendingNote {
  note: string;
  pending: boolean;
  /** The note at `HEAD`, `null` where it is new. */
  from: DiffSide | null;
  to: DiffSide;
}

export interface PendingFiles {
  files: { path: string; untracked: boolean; exists: boolean }[];
  unavailable: string | null;
}

export interface RestoreAnswer {
  path: string;
  commit: string;
  dry_run?: boolean;
  would_change?: boolean;
  content_hash?: string;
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
    const error = (
      body as {
        error?: { code?: string; message?: string; suggestions?: string[]; start?: number | null; end?: number | null };
      } | null
    )?.error;
    if (error?.code === "invalid_query") {
      throw new QueryError(error.message ?? "invalid query", error.suggestions ?? [], error.start ?? null, error.end ?? null);
    }
    throw new ApiError(
      response.status,
      error?.code ?? "failed",
      error?.message ?? `${response.status} ${response.statusText}`,
    );
  }
  return body as T;
}

/**
 * A change through the note-management routes: a same-origin JSON `POST`
 * (docs/specs/web-app.md §8).
 */
async function post<T>(route: string, body: unknown): Promise<T> {
  const response = await fetch(apiUrl(appBase(), route), {
    method: "POST",
    credentials: "same-origin",
    headers: { accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const parsed: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const error = (parsed as { error?: { code?: string; message?: string } } | null)?.error;
    throw new ApiError(
      response.status,
      error?.code ?? "failed",
      error?.message ?? `${response.status} ${response.statusText}`,
    );
  }
  return parsed as T;
}

/** The `site` parameter: every wiki read takes the site it is scoped to. */
const scoped = (site: string, params: Record<string, string> = {}): Record<string, string> => ({
  ...params,
  site,
});

export const api = {
  me: () => get<Me>("me"),
  notes: (vault: string, site: string) =>
    get<{ notes: NoteIdentity[]; site: SiteInfo; canvases?: CanvasEntry[] }>(
      `${segment(vault)}/notes`,
      scoped(site),
    ),
  canvas: (vault: string, site: string, path: string) =>
    get<CanvasData>(`${segment(vault)}/canvas/${path.split("/").map(segment).join("/")}`, scoped(site)),
  drawing: (vault: string, site: string, path: string) =>
    get<DrawingData>(`${segment(vault)}/excalidraw/${path.split("/").map(segment).join("/")}`, scoped(site)),
  note: (vault: string, site: string, path: string) =>
    get<NoteView>(`${segment(vault)}/note`, scoped(site, { path })),
  folder: (vault: string, site: string, path: string) =>
    get<FolderPage>(`${segment(vault)}/folder`, scoped(site, { path })),
  preview: (vault: string, site: string, path: string, heading: string | null) =>
    get<NotePreview>(
      `${segment(vault)}/preview`,
      scoped(site, { path, ...(heading ? { heading } : {}) }),
    ),
  history: (vault: string, path: string, skip = 0, limit?: number) =>
    get<NoteHistory>(`${segment(vault)}/history`, {
      path,
      ...(skip ? { skip: String(skip) } : {}),
      ...(limit ? { limit: String(limit) } : {}),
    }),
  version: (vault: string, path: string, commit: string) =>
    get<{ note: string; version: DiffSide }>(`${segment(vault)}/history/version`, { path, commit }),
  /** Both sides of a diff from commit `from` to commit `to`, or to the working tree. */
  diff: (vault: string, path: string, from: string, to: string | null) =>
    get<DiffSides>(`${segment(vault)}/history/diff`, { path, from, ...(to ? { to } : {}) }),
  pendingNote: (vault: string, path: string) => get<PendingNote>(`${segment(vault)}/pending`, { path }),
  pending: (vault: string) => get<PendingFiles>(`${segment(vault)}/pending`),
  graph: (vault: string, site: string, around?: string, depth?: number) =>
    get<GraphData>(
      `${segment(vault)}/graph`,
      scoped(site, {
        ...(around ? { around } : {}),
        ...(depth ? { depth: String(depth) } : {}),
      }),
    ),
  search: (vault: string, site: string, query: string, offset = 0, limit = 20) =>
    get<SearchResults>(
      `${segment(vault)}/search`,
      scoped(site, { q: query, limit: String(limit), ...(offset ? { offset: String(offset) } : {}) }),
    ),
  searchCapabilities: (vault: string, site: string) =>
    get<SearchCapabilities>(`${segment(vault)}/search/capabilities`, scoped(site)),
  searchTitles: (vault: string, site: string) =>
    get<TitleIndex>(`${segment(vault)}/search/titles`, scoped(site)),
  complete: (vault: string, site: string, kind: string, prefix: string, key?: string) =>
    get<Completions>(
      `${segment(vault)}/search/complete`,
      scoped(site, { kind, prefix, ...(key ? { key } : {}) }),
    ),
  tags: (vault: string, site: string) =>
    get<{ tags: TagCount[] }>(`${segment(vault)}/tags`, scoped(site)).then((body) => body.tags),
  properties: (vault: string, site: string) =>
    get<{ properties: PropertyKey[] }>(`${segment(vault)}/properties`, scoped(site)).then(
      (body) => body.properties,
    ),
  propertyValues: (vault: string, site: string, key: string) =>
    get<{ key: string; values: PropertyValue[] }>(
      `${segment(vault)}/properties`,
      scoped(site, { key }),
    ).then((body) => body.values),
  /** The task notes the reader may read, filtered (docs/specs/hub-attention.md §6.2). */
  work: (vault: string, query: Record<string, string>) =>
    get<WorkList>(`${segment(vault)}/work`, query),
  /** The readable task notes with one slug: one, several when it is ambiguous, or none. */
  workItem: (vault: string, slug: string) =>
    get<{ items: WorkItem[] }>(`${segment(vault)}/work/${segment(slug)}`).then((body) => body.items),
  /** The templates the create form offers. */
  templates: (vault: string) =>
    get<{ templates: TemplateEntry[] }>(`${segment(vault)}/templates`).then((body) => body.templates),
  createNote: (vault: string, request: CreateRequest) =>
    post<CreateAnswer>(`${segment(vault)}/notes/create`, request),
  moveNote: (vault: string, request: { path: string; destination: string; dry_run?: boolean }) =>
    post<MoveAnswer>(`${segment(vault)}/notes/move`, request),
  deleteNote: (vault: string, request: { path: string; dry_run?: boolean; expected_hash?: string }) =>
    post<DeleteAnswer>(`${segment(vault)}/notes/delete`, request),
  /** Sets a note back to its version at `commit` (roadmap 14.3). */
  restoreNote: (
    vault: string,
    request: { path: string; commit: string; dry_run?: boolean; expected_hash?: string },
  ) => post<RestoreAnswer>(`${segment(vault)}/notes/restore`, request),
  /** Completion at the cursor in the editor's text (roadmap 14.1). */
  editorComplete: (vault: string, request: { path: string } & CompletionRequest) =>
    post<CompletionAnswer>(`${segment(vault)}/editor/complete`, request),
  /** The editor's text rendered as the note's page renders it. */
  editorPreview: (vault: string, request: { path: string; text: string }) =>
    post<EditorPreview>(`${segment(vault)}/editor/preview`, request),
  /** The properties form's types for the editor's text. */
  editorProperties: (vault: string, request: { path: string; text: string }) =>
    post<{ properties: PropertyField[] }>(`${segment(vault)}/editor/properties`, request).then(
      (body) => body.properties,
    ),
  capture: (vault: string, request: { text: string; dry_run?: boolean }) =>
    post<CaptureAnswer>(`${segment(vault)}/inbox`, request),
  tagNotes: (vault: string, site: string, tag: string) =>
    get<{ notes: NoteIdentity[] }>(
      `${segment(vault)}/tags/${tag.split("/").map(segment).join("/")}`,
      scoped(site),
    ).then((body) => body.notes),
};
