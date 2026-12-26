// The live stream's events (`<endpoint>/app/live`, docs/specs/web-app.md §5)
// and how they change what the app holds.

import type { NoteIdentity } from "./api";

export interface VaultChange {
  path: string;
  change: "added" | "modified" | "deleted";
}

export interface VaultChanged {
  /** The site's pages (every readable note under `all`) and other files. */
  paths: VaultChange[];
  /** Readable notes outside the site: a page may embed one, or it is open. */
  outside?: VaultChange[];
  /** Notes that joined or left the site's pages. */
  site?: { joined: string[]; left: string[] };
  generation: number;
}

export interface HubFeedEvent {
  position: number;
  type: string;
  data: unknown;
}

/** Someone in a co-edited note, as a `presence` event names them. */
export interface PresencePerson {
  name: string;
  color: string;
  mode: "edit" | "read";
}

/** A `presence` event: who is in one co-edited note now (an empty list: nobody, or hidden). */
export interface PresenceEvent {
  path: string;
  people: PresencePerson[];
}

/** The presence map after `event`, keeping only notes someone is in. */
export function applyPresence(
  presence: Readonly<Record<string, PresencePerson[]>>,
  event: PresenceEvent,
): Record<string, PresencePerson[]> {
  const next = { ...presence };
  if (event.people.length > 0) next[event.path] = event.people;
  else delete next[event.path];
  return next;
}

/** A `sync.status` event: the vault's sync state. */
export interface SyncStatus {
  state: "idle" | "syncing" | "error" | "paused";
  /** The sync engine's own state, such as `fetching` or `conflicted`. */
  phase: string;
  /** What went wrong, for readers with Git access. */
  detail?: string;
}

/** The shell's words for a sync state, and what hovering it says. */
export function syncLabel(status: SyncStatus): { text: string; title: string } {
  const text = {
    idle: "Synced",
    syncing: "Syncing…",
    error: "Sync failed",
    paused: "Sync paused",
  }[status.state];
  const phase = status.phase.replaceAll("_", " ");
  return { text, title: status.detail ? `${phase}: ${status.detail}` : phase };
}

/** What a `vault.changed` event means for the app's caches. */
export interface ChangeEffect {
  /** The note list gained or lost notes. */
  listChanged: boolean;
  /** Notes whose content changed and should be fetched again. */
  modified: Set<string>;
  /** Notes that are gone. */
  deleted: Set<string>;
  /** The site's page set changed: the note list must be read again. */
  membershipChanged: boolean;
}

const isNote = (path: string): boolean => /\.md$/i.test(path);

export function changeEffect(event: VaultChanged): ChangeEffect {
  const effect: ChangeEffect = {
    listChanged: false,
    modified: new Set(),
    deleted: new Set(),
    membershipChanged: false,
  };
  for (const { path, change } of event.paths) {
    if (change === "deleted") {
      effect.deleted.add(path);
      if (isNote(path)) effect.listChanged = true;
    } else {
      effect.modified.add(path);
      if (change === "added" && isNote(path)) effect.listChanged = true;
    }
  }
  // Notes outside the site refresh what shows them, never the list.
  for (const { path, change } of event.outside ?? []) {
    (change === "deleted" ? effect.deleted : effect.modified).add(path);
  }
  if (event.site && (event.site.joined.length > 0 || event.site.left.length > 0)) {
    effect.membershipChanged = true;
  }
  return effect;
}

/**
 * Whether a change touches a shown note: the note itself, or a note it links
 * to or that links to it, whose title or existence its page shows. A note
 * added or removed anywhere may resolve or break one of its links.
 */
export function touches(effect: ChangeEffect, shown: string, related: readonly string[]): boolean {
  return (
    effect.listChanged ||
    [shown, ...related].some((path) => effect.modified.has(path) || effect.deleted.has(path))
  );
}

/** The note list after `effect`, without fetching it again when it can be patched. */
/**
 * Whether the change may alter what the note list says of a note it
 * holds or gains (its title, or the folder it stands for): any note
 * written. The list is read again then; `patchNotes` only bridges the gap.
 */
export function notesMayChange(effect: ChangeEffect): boolean {
  return effect.membershipChanged || [...effect.modified].some(isNote);
}

export function patchNotes(notes: readonly NoteIdentity[], effect: ChangeEffect): NoteIdentity[] {
  const kept = notes.filter((note) => !effect.deleted.has(note.path));
  const known = new Set(kept.map((note) => note.path));
  for (const path of effect.modified) {
    if (isNote(path) && !known.has(path)) {
      kept.push({ path, filename: path.slice(path.lastIndexOf("/") + 1), aliases: [] });
    }
  }
  return kept;
}

/**
 * How long to wait before opening the live stream again after the server
 * refused or ended it (a full stream limit answers 503): 5 s, doubling with
 * each failure in a row, at most a minute.
 */
export function reconnectDelay(failures: number): number {
  return Math.min(60_000, 5_000 * 2 ** Math.max(0, Math.min(failures, 4)));
}
