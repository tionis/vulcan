// What the app holds: who is signed in, and the open vault's notes, kept
// current by its live stream.

import { api, appBase, type CanvasEntry, type Me, type NoteIdentity } from "./api";
import { allSite, type SiteInfo } from "./sites";
import {
  applyPresence,
  changeEffect,
  notesMayChange,
  patchNotes,
  reconnectDelay,
  type ChangeEffect,
  type HubFeedEvent,
  type PresenceEvent,
  type PresencePerson,
  type SyncStatus,
  type VaultChanged,
} from "./live";

export const session = $state<{ me: Me | null; error: string | null; loading: boolean }>({
  me: null,
  error: null,
  loading: true,
});

export async function loadSession(): Promise<void> {
  try {
    session.me = await api.me();
    session.error = null;
  } catch (error) {
    session.error = error instanceof Error ? error.message : String(error);
  } finally {
    session.loading = false;
  }
}

export type LiveState = "connecting" | "open" | "closed";

export const vault = $state<{
  id: string | null;
  /** The site shown: every listing and the live stream are scoped to it. */
  site: SiteInfo;
  /** The site's pages the reader may read. */
  notes: NoteIdentity[] | null;
  /** The site's canvases the reader may read. */
  canvases: CanvasEntry[];
  error: string | null;
  unread: number | null;
  /** The hub's latest feed events, newest last. */
  hubEvents: HubFeedEvent[];
  live: LiveState;
  /** The vault's sync state; `null` when it is not synchronized (or not yet known). */
  sync: SyncStatus | null;
  /** Who is in each co-edited note, by path (design web-coediting §11). */
  presence: Record<string, PresencePerson[]>;
  /** Counts the changes the live stream reported; views watch it. */
  changes: number;
  /** The last change, or `null` after a reset (refetch everything shown). */
  lastChange: ChangeEffect | null;
}>({
  id: null,
  site: allSite,
  notes: null,
  canvases: [],
  error: null,
  unread: null,
  hubEvents: [],
  live: "closed",
  sync: null,
  presence: {},
  changes: 0,
  lastChange: null,
});

let source: EventSource | null = null;
/** Live stream failures in a row, for the reconnect backoff. */
let liveFailures = 0;

/**
 * Updates the shown site's fields from `next`, the same site read again,
 * in place. Replacing `vault.site` would rerun every effect that reads
 * `vault.site.name` even though the name stayed: a note view would load
 * its note again from blank, and lose the callouts a reader had opened
 * (or a fragment link had opened) since. A field that keeps its value
 * notifies nobody.
 */
function refreshSite(next: SiteInfo): void {
  Object.assign(vault.site, next);
}

/** Opens `id` through `site`: loads the site's notes and follows its live stream. */
export function openVault(id: string, site: SiteInfo): void {
  if (vault.id === id && vault.site.name === site.name) {
    // Same scope: once the site's notes are loaded, their home (found
    // among the pages) wins over what `me` says.
    refreshSite({ ...site, home: vault.notes === null ? site.home : vault.site.home });
    return;
  }
  source?.close();
  source = null;
  liveFailures = 0;
  Object.assign(vault, {
    id,
    site,
    notes: null,
    canvases: [],
    error: null,
    unread: null,
    hubEvents: [],
    live: "closed",
    sync: null,
    presence: {},
    changes: 0,
    lastChange: null,
  });
  void loadNotes(id, site.name);
  connect(id, site.name);
}

/** Whether `id` through `site` is still what the app shows. */
const showing = (id: string, site: string): boolean => vault.id === id && vault.site.name === site;

async function loadNotes(id: string, site: string): Promise<void> {
  try {
    const loaded = await api.notes(id, site);
    if (showing(id, site)) {
      vault.notes = loaded.notes;
      vault.canvases = loaded.canvases ?? [];
      // The server's home is computed over the pages themselves.
      refreshSite(loaded.site);
      vault.error = null;
    }
  } catch (error) {
    if (showing(id, site)) vault.error = error instanceof Error ? error.message : String(error);
  }
}

let reloadTimer = 0;

/** Reads the note list again shortly, once for changes that come together. */
function reloadNotesSoon(id: string, site: string): void {
  clearTimeout(reloadTimer);
  reloadTimer = window.setTimeout(() => {
    if (showing(id, site)) void loadNotes(id, site);
  }, 250);
}

/**
 * Reads the note list again after a change the app made itself, so the
 * explorer shows it without waiting for the live stream.
 */
export function notesChanged(): void {
  if (vault.id !== null) reloadNotesSoon(vault.id, vault.site.name);
}

const parse = <T>(event: Event): T => JSON.parse((event as MessageEvent<string>).data) as T;

function connect(id: string, site: string): void {
  const url = new URL(
    `live?${new URLSearchParams({ vault: id, site })}`,
    appBase(),
  );
  const events = new EventSource(url, { withCredentials: true });
  source = events;
  vault.live = "connecting";
  const current = () => source === events && showing(id, site);
  events.onopen = () => {
    if (!current()) return;
    vault.live = "open";
    // A new stream reports every co-edited note again.
    vault.presence = {};
    if (liveFailures > 0) {
      // A new stream resumes nothing: what changed while there was none is
      // read again, as after `reset`.
      liveFailures = 0;
      vault.lastChange = null;
      vault.changes += 1;
      void loadNotes(id, site);
    }
  };
  events.onerror = () => {
    if (!current()) return;
    if (events.readyState !== EventSource.CLOSED) {
      vault.live = "connecting";
      return;
    }
    // The browser gives up on an error response (a full stream limit
    // answers 503); try again later.
    vault.live = "closed";
    setTimeout(() => {
      if (current()) connect(id, site);
    }, reconnectDelay(liveFailures++));
  };
  events.addEventListener("vault.changed", (event) => {
    if (!current()) return;
    const effect = changeEffect(parse<VaultChanged>(event));
    if (vault.notes && effect.listChanged) vault.notes = patchNotes(vault.notes, effect);
    // Notes joined or left the site, or a note's title may have changed:
    // the list is read again, once for a burst of changes.
    if (notesMayChange(effect)) reloadNotesSoon(id, site);
    vault.lastChange = effect;
    vault.changes += 1;
  });
  events.addEventListener("hub.unread", (event) => {
    if (current()) vault.unread = parse<{ unread: number }>(event).unread;
  });
  events.addEventListener("hub.event", (event) => {
    if (current()) vault.hubEvents = [...vault.hubEvents.slice(-199), parse<HubFeedEvent>(event)];
  });
  events.addEventListener("presence", (event) => {
    if (current()) vault.presence = applyPresence(vault.presence, parse<PresenceEvent>(event));
  });
  events.addEventListener("sync.status", (event) => {
    if (current()) vault.sync = parse<SyncStatus>(event);
  });
  events.addEventListener("reset", () => {
    if (!current()) return;
    vault.lastChange = null;
    vault.changes += 1;
    void loadNotes(id, site);
  });
  // The session ended or its profile changed: read again as whoever we are now.
  events.addEventListener("closed", () => {
    events.close();
    if (!current()) return;
    vault.live = "closed";
    setTimeout(() => {
      if (!current()) return;
      void loadSession();
      void loadNotes(id, site);
      connect(id, site);
    }, 2000);
  });
}
