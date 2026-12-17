// What the app holds: who is signed in, and the open vault's notes, kept
// current by its live stream.

import { api, appBase, type Me, type NoteIdentity } from "./api";
import {
  changeEffect,
  patchNotes,
  type ChangeEffect,
  type HubFeedEvent,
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
  notes: NoteIdentity[] | null;
  error: string | null;
  unread: number | null;
  /** The hub's latest feed events, newest last. */
  hubEvents: HubFeedEvent[];
  live: LiveState;
  /** The vault's sync state; `null` when it is not synchronized (or not yet known). */
  sync: SyncStatus | null;
  /** Counts the changes the live stream reported; views watch it. */
  changes: number;
  /** The last change, or `null` after a reset (refetch everything shown). */
  lastChange: ChangeEffect | null;
}>({
  id: null,
  notes: null,
  error: null,
  unread: null,
  hubEvents: [],
  live: "closed",
  sync: null,
  changes: 0,
  lastChange: null,
});

let source: EventSource | null = null;

/** Opens `id`: loads its notes and follows its live stream. */
export function openVault(id: string): void {
  if (vault.id === id) return;
  source?.close();
  source = null;
  Object.assign(vault, {
    id,
    notes: null,
    error: null,
    unread: null,
    hubEvents: [],
    live: "closed",
    sync: null,
    changes: 0,
    lastChange: null,
  });
  void loadNotes(id);
  connect(id);
}

async function loadNotes(id: string): Promise<void> {
  try {
    const notes = await api.notes(id);
    if (vault.id === id) {
      vault.notes = notes;
      vault.error = null;
    }
  } catch (error) {
    if (vault.id === id) vault.error = error instanceof Error ? error.message : String(error);
  }
}

const parse = <T>(event: Event): T => JSON.parse((event as MessageEvent<string>).data) as T;

function connect(id: string): void {
  const url = new URL(`live?vault=${encodeURIComponent(id)}`, appBase());
  const events = new EventSource(url, { withCredentials: true });
  source = events;
  vault.live = "connecting";
  const current = () => source === events && vault.id === id;
  events.onopen = () => {
    if (current()) vault.live = "open";
  };
  events.onerror = () => {
    if (current()) vault.live = events.readyState === EventSource.CLOSED ? "closed" : "connecting";
  };
  events.addEventListener("vault.changed", (event) => {
    if (!current()) return;
    const effect = changeEffect(parse<VaultChanged>(event));
    if (vault.notes && effect.listChanged) vault.notes = patchNotes(vault.notes, effect);
    vault.lastChange = effect;
    vault.changes += 1;
  });
  events.addEventListener("hub.unread", (event) => {
    if (current()) vault.unread = parse<{ unread: number }>(event).unread;
  });
  events.addEventListener("hub.event", (event) => {
    if (current()) vault.hubEvents = [...vault.hubEvents.slice(-199), parse<HubFeedEvent>(event)];
  });
  events.addEventListener("sync.status", (event) => {
    if (current()) vault.sync = parse<SyncStatus>(event);
  });
  events.addEventListener("reset", () => {
    if (!current()) return;
    vault.lastChange = null;
    vault.changes += 1;
    void loadNotes(id);
  });
  // The session ended or its profile changed: read again as whoever we are now.
  events.addEventListener("closed", () => {
    events.close();
    if (!current()) return;
    vault.live = "closed";
    setTimeout(() => {
      if (!current()) return;
      void loadSession();
      void loadNotes(id);
      connect(id);
    }, 2000);
  });
}
