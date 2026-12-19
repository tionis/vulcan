// Work (docs/specs/hub-attention.md §6.2, §7.3): the task notes the reader
// may read, filtered and marked with what needs them.

import type { Ask, TaskRef, TaskWork } from "./hub";

/** One task note, as `GET <vault>/work` lists it. */
export interface WorkItem {
  slug: string;
  path: string;
  title: string;
  status: string;
  closed: boolean;
  priority: string;
  due?: string;
  project?: string;
  owner?: string;
  tags?: string[];
  ambiguous?: boolean;
}

export interface WorkList {
  items: WorkItem[];
  open: number;
  closed: number;
  projects: string[];
  statuses: string[];
  owners: string[];
  tags: string[];
}

/** The filters of the Work page. */
export interface WorkFilters {
  project: string;
  status: string;
  owner: string;
  tag: string;
  /** `open`, `closed` or `all`. */
  state: string;
  /** Only tasks with asks waiting for the reader. */
  needs: boolean;
}

export const NO_FILTERS: WorkFilters = {
  project: "",
  status: "",
  owner: "",
  tag: "",
  state: "open",
  needs: false,
};

/**
 * Where one reader's filters for one vault are kept: keyed by the signed-in subject, as the
 * palette's recent pages are, so people sharing a browser each keep their own. Readers who are
 * not signed in share the reader `""`: they read through the same connection.
 */
export const filtersKey = (vault: string, reader: string | null | undefined): string =>
  `${FILTERS_PREFIX}${JSON.stringify([vault, reader ?? ""])}`;

const FILTERS_PREFIX = "vulcan.work.";

/**
 * Drops every reader's saved filters but `reader`'s: what a person left on a shared browser goes
 * once someone else (or no one) is signed in. The app has no sign-out of its own to hook.
 */
export function forgetOtherReaders(
  reader: string | null | undefined,
  storage: Storage | null = safeStorage(),
): void {
  if (!storage) return;
  try {
    const stale: string[] = [];
    for (let index = 0; index < storage.length; index++) {
      const key = storage.key(index);
      if (!key?.startsWith(FILTERS_PREFIX)) continue;
      let owner: unknown = null;
      try {
        owner = (JSON.parse(key.slice(FILTERS_PREFIX.length)) as unknown[])[1];
      } catch {
        // An older or foreign key: dropped too.
      }
      if (owner !== (reader ?? "")) stale.push(key);
    }
    for (const key of stale) storage.removeItem(key);
  } catch {
    // Storage refused: nothing to forget.
  }
}

/** The filters saved for `key`; the defaults when none or unreadable. */
export function loadFilters(key: string, storage: Storage | null = safeStorage()): WorkFilters {
  try {
    const saved = JSON.parse(storage?.getItem(key) ?? "null") as Partial<WorkFilters> | null;
    if (saved === null || typeof saved !== "object") return { ...NO_FILTERS };
    const text = (value: unknown, fallback: string): string =>
      typeof value === "string" ? value : fallback;
    return {
      project: text(saved.project, ""),
      status: text(saved.status, ""),
      owner: text(saved.owner, ""),
      tag: text(saved.tag, ""),
      state: ["open", "closed", "all"].includes(text(saved.state, "")) ? text(saved.state, "open") : "open",
      needs: saved.needs === true,
    };
  } catch {
    return { ...NO_FILTERS };
  }
}

export function saveFilters(
  key: string,
  filters: WorkFilters,
  storage: Storage | null = safeStorage(),
): void {
  try {
    storage?.setItem(key, JSON.stringify(filters));
  } catch {
    // Storage full or refused: the filters last for this page only.
  }
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** The query `GET <vault>/work` takes for `filters` (`needs` is the hub's). */
export function workQuery(filters: WorkFilters): Record<string, string> {
  const query: Record<string, string> = { state: filters.state };
  if (filters.project) query.project = filters.project;
  if (filters.status) query.status = filters.status;
  if (filters.owner) query.owner = filters.owner;
  if (filters.tag) query.tag = filters.tag;
  return query;
}

/** The hub's marks by slug. */
export const marksBySlug = (marks: TaskWork[]): Map<string, TaskWork> =>
  new Map(marks.map((mark) => [mark.slug, mark]));

/** `items` with only those that need the reader, when `needs` is set. */
export function applyNeeds(items: WorkItem[], marks: Map<string, TaskWork>, needs: boolean): WorkItem[] {
  return needs ? items.filter((item) => (marks.get(item.slug)?.needs_me ?? 0) > 0) : items;
}

/** How a task reference reads: the title only to those who may read the note. */
export function taskLabel(task: TaskRef): string {
  switch (task.state) {
    case "linked":
      return task.title ?? task.slug ?? "a task note";
    case "unsynced":
      return `${task.slug ?? "task"} (task note not yet synced)`;
    case "missing":
      return `${task.slug ?? "task"} (task note missing)`;
    case "ambiguous":
      return `${task.slug ?? "task"} (ambiguous: several task notes)`;
    default:
      return "a task note";
  }
}

/**
 * `text` as literal Markdown: every character that could make a tag (`#`), a link or inline field
 * (`[`, `]`, `(`, `)`, `::`), HTML (`<`, `&`), code, a comment (`%%`), math or emphasis is
 * backslash-escaped. "Add to Log" writes with the person's rights words an agent chose (an ask's
 * title and choices), which must not tag the note into another audience or add links and fields.
 */
export function escapeLogText(text: string): string {
  return text.replace(/[\\`*_~=^#[\]()<>&%$!|:]/g, (character) => `\\${character}`);
}

/** The log line "Add to Log" writes for an answered decision, else `null`. */
export function decisionLogLine(ask: Ask): string | null {
  if (ask.type !== "decision" || ask.state !== "answered" || !ask.answer) return null;
  const answer = ask.answer.choice ?? ask.answer.text;
  if (!answer) return null;
  return `Decision: ${escapeLogText(ask.title)}: ${escapeLogText(answer)}`;
}
