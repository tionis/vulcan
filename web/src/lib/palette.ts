// The search palette's logic (docs/specs/wiki-shell.md §6): instant title
// matching over the title index, highlighted snippets, and recent pages.
// No DOM here; SearchPalette.svelte renders it.

export interface TitleEntry {
  path: string;
  title: string;
  aliases: string[];
  headings: string[];
}

export interface TitleMatch {
  path: string;
  title: string;
  /** What matched: the title, an alias or a heading. */
  matched: "title" | "alias" | "heading";
  /** The alias or heading that matched. */
  label?: string;
  /** Where in the label (or title) the text matched, as UTF-16 offsets. */
  highlight: [number, number];
}

/** How well `text` (lowercased) matches `name`: lower is better, null for no match. */
function score(name: string, text: string): { rank: number; at: number } | null {
  const lower = name.toLowerCase();
  const at = lower.indexOf(text);
  if (at < 0) return null;
  // Lowercasing changed the length (`İ`): offsets would not fit the name.
  if (lower.length !== name.length) return { rank: 3, at: -1 };
  if (at === 0) return { rank: lower.length === text.length ? 0 : 1, at };
  // The start of a word ranks above the middle of one.
  return { rank: /[\s\-_/.(]/.test(lower[at - 1] ?? " ") ? 2 : 3, at };
}

/** The highlight at `at` of `length`; none for an unknown offset. */
const span = (at: number, length: number): [number, number] => (at < 0 ? [0, 0] : [at, at + length]);

/**
 * Pages whose title, alias or heading contains `text`, best first: title
 * matches, then aliases, then headings; within each, a whole or leading
 * match first, then shorter names, then by title.
 */
export function matchTitles(entries: TitleEntry[], text: string, limit = 8): TitleMatch[] {
  const needle = text.trim().toLowerCase();
  if (needle === "") return [];
  const found: { match: TitleMatch; order: number[] }[] = [];
  for (const entry of entries) {
    const title = score(entry.title, needle);
    if (title) {
      found.push({
        match: { path: entry.path, title: entry.title, matched: "title", highlight: span(title.at, needle.length) },
        order: [0, title.rank, entry.title.length],
      });
      continue;
    }
    const alias = entry.aliases.map((name) => ({ name, hit: score(name, needle) })).find((each) => each.hit);
    if (alias?.hit) {
      found.push({
        match: { path: entry.path, title: entry.title, matched: "alias", label: alias.name, highlight: span(alias.hit.at, needle.length) },
        order: [1, alias.hit.rank, alias.name.length],
      });
      continue;
    }
    const heading = entry.headings.map((name) => ({ name, hit: score(name, needle) })).find((each) => each.hit);
    if (heading?.hit) {
      found.push({
        match: { path: entry.path, title: entry.title, matched: "heading", label: heading.name, highlight: span(heading.hit.at, needle.length) },
        order: [2, heading.hit.rank, heading.name.length],
      });
    }
  }
  found.sort((left, right) => {
    for (let index = 0; index < 3; index++) {
      const difference = (left.order[index] ?? 0) - (right.order[index] ?? 0);
      if (difference !== 0) return difference;
    }
    return left.match.title.localeCompare(right.match.title);
  });
  return found.slice(0, limit).map((each) => each.match);
}

export interface Segment {
  text: string;
  mark: boolean;
}

/** `text` cut into plain and marked runs at `ranges` (UTF-16 `[start, end)`). */
export function segments(text: string, ranges: readonly (readonly [number, number])[]): Segment[] {
  const out: Segment[] = [];
  let at = 0;
  const sorted = [...ranges]
    .map(([start, end]) => [Math.max(0, start), Math.min(text.length, end)] as const)
    .filter(([start, end]) => end > start)
    .sort((left, right) => left[0] - right[0]);
  for (const [start, end] of sorted) {
    if (start < at) continue;
    if (start > at) out.push({ text: text.slice(at, start), mark: false });
    out.push({ text: text.slice(start, end), mark: true });
    at = end;
  }
  if (at < text.length) out.push({ text: text.slice(at), mark: false });
  return out;
}

export interface RecentPage {
  path: string;
  title: string;
}

const RECENT_LIMIT = 8;

/**
 * Where recent pages are kept: per vault, site and signed-in reader, so
 * they never cross sites or survive into another reader's session.
 */
export const recentKey = (vault: string, site: string, subject: string | null): string =>
  `vulcan.recent.${JSON.stringify([vault, site, subject ?? ""])}`;

/** The pages last opened under `scope` (see {@link recentKey}), newest first. */
export function recentPages(scope: string, storage: Storage = localStorage): RecentPage[] {
  try {
    const parsed: unknown = JSON.parse(storage.getItem(scope) ?? "[]");
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(
      (each): each is RecentPage =>
        typeof each === "object" && each !== null && typeof each.path === "string" && typeof each.title === "string",
    );
  } catch {
    return [];
  }
}

/** Puts `page` first among the recent pages under `scope`. */
export function rememberPage(scope: string, page: RecentPage, storage: Storage = localStorage): void {
  const pages = [page, ...recentPages(scope, storage).filter((each) => each.path !== page.path)].slice(0, RECENT_LIMIT);
  try {
    storage.setItem(scope, JSON.stringify(pages));
  } catch {
    // Storage full or blocked: recent pages are a convenience.
  }
}

/**
 * The fragment rendered HTML gives the heading `text`, its id
 * (vulcan_core::emit::heading_id): `h-` and a slug that lowercases, turns
 * whitespace runs into `-`, drops punctuation and keeps letters and digits
 * of any script.
 */
export function slugifyFragment(text: string): string {
  let slug = "";
  let dash = false;
  for (const char of text.trim()) {
    if (/^\s$/u.test(char)) {
      dash = slug !== "";
    } else if (/^[\p{Alphabetic}\p{N}_-]$/u.test(char)) {
      if (dash) slug += "-";
      dash = false;
      slug += char.toLowerCase();
    }
  }
  return `h-${slug === "" ? "section" : slug}`;
}
