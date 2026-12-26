// The operator views (roadmap 13.2, docs/specs/web-app.md §7): what the
// daemon reports about the vaults an operator runs and about itself, and
// how the views word it. The server decides who is an operator; these
// only shape what it sends.

/** A component of a vault's watcher (`observer`, `index`, `sync`, …). */
export interface WatcherComponent {
  running: boolean;
  restarts: number;
  last_error?: string;
  last_error_unix_ms?: number;
}

/** One vault of `GET hub/api/admin/vaults`. */
export interface AdminVault {
  id: string;
  wiki_id: string | null;
  registered: boolean;
  /** The health `vulcan vault list` shows; `null` when not registered. */
  health: {
    state: string;
    detail?: string;
    sync_state?: string;
    unresolved_conflicts: number;
    last_sync_attempt_unix_ms?: number;
    last_failure?: { recorded_at: string; summary: string };
  } | null;
  cache: { state: string; error?: string | null; completed_unix_ms?: number | null } | null;
  watcher: { components: Record<string, WatcherComponent> } | null;
}

export interface AdminVaults {
  daemon_running: boolean;
  checked_unix_ms: number;
  vaults: AdminVault[];
}

export interface AdminError {
  at_unix_ms: number | null;
  vault: string;
  source: "problem" | "sync" | "watcher" | "index";
  message: string;
  component?: string;
  fix?: string;
}

/** `GET hub/api/admin/health`. */
export interface AdminHealth {
  version: string;
  checked_unix_ms: number;
  /** `null` when this listener reads no daemon state. */
  daemon: {
    running: boolean;
    pid: number | null;
    started_unix_ms: number | null;
    uptime_ms: number | null;
    memory_rss_bytes: number | null;
    probe_error?: string | null;
    services: {
      id: string;
      service_kind: string;
      state: string;
      ready: boolean;
      restart_count: number;
      last_failure?: { category: string; detail: string };
    }[];
  } | null;
  listener: {
    pid: number;
    in_daemon: boolean;
    started_unix_ms: number;
    uptime_ms: number;
    memory_rss_bytes: number | null;
    mcp_sessions: number;
  };
  watchers: {
    vault: string;
    running: number;
    total: number;
    components: Record<string, WatcherComponent>;
  }[];
  errors: AdminError[];
}

/** How a status reads: `ok`, something under way, needing a look, or broken. */
export type Tone = "ok" | "busy" | "warn" | "error" | "muted";

/**
 * The one word a vault's row shows (online, syncing, indexing, error, …)
 * and its tone, most urgent first: a broken vault is an error even while
 * it syncs.
 */
export function vaultStatus(vault: AdminVault): { label: string; tone: Tone } {
  const health = vault.health;
  if (!vault.registered || health === null) return { label: "not registered", tone: "muted" };
  switch (health.state) {
    case "missing":
    case "failing":
    case "recovery_required":
    case "conflicted":
      return { label: `error: ${words(health.state)}`, tone: "error" };
    case "unindexed":
    case "paused":
    case "offline":
      return { label: words(health.state), tone: "warn" };
    case "syncing":
      return { label: "syncing", tone: "busy" };
  }
  const stopped = Object.entries(vault.watcher?.components ?? {}).filter(([, part]) => !part.running);
  if (stopped.length > 0) {
    return { label: `error: ${stopped.map(([name]) => name).join(", ")} stopped`, tone: "error" };
  }
  if (vault.cache?.state === "error") return { label: "error: index", tone: "error" };
  if (vault.cache?.state === "dirty") return { label: "indexing", tone: "busy" };
  return { label: "online", tone: "ok" };
}

const words = (state: string): string => state.replace(/_/g, " ");

/** `bytes` as KiB, MiB or GiB, one decimal from MiB up. */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined) return "unknown";
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KiB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  return `${(bytes / 1024 ** 3).toFixed(1)} GiB`;
}

/** A duration in its two largest units: `3 d 4 h`, `5 min 2 s`. */
export function formatDuration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "unknown";
  const units: [string, number][] = [
    ["d", 86_400_000],
    ["h", 3_600_000],
    ["min", 60_000],
    ["s", 1000],
  ];
  let rest = Math.max(0, Math.floor(ms));
  const counts = units.map(([name, size]): [string, number] => {
    const count = Math.floor(rest / size);
    rest -= count * size;
    return [name, count];
  });
  const first = counts.findIndex(([, count]) => count > 0);
  if (first < 0) return "0 s";
  return counts
    .slice(first, first + 2)
    .filter(([, count]) => count > 0)
    .map(([name, count]) => `${count} ${name}`)
    .join(" ");
}

/** The lifetimes a token may be made with, as `create-token --expires` takes them. */
export const TOKEN_LIFETIMES = ["1d", "7d", "30d", "90d", "365d"] as const;

/** A token's name as the server takes it: 1 to 64 letters, digits or `._-@+`. */
export function validTokenName(name: string): boolean {
  return /^[A-Za-z0-9._\-@+]{1,64}$/.test(name.trim());
}
