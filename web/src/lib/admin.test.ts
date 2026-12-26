import { describe, expect, it } from "vitest";
import { formatBytes, formatDuration, validTokenName, vaultStatus, type AdminVault } from "./admin";

const vault = (fields: Partial<AdminVault> = {}): AdminVault => ({
  id: "wiki",
  wiki_id: "wiki",
  registered: true,
  health: { state: "healthy", unresolved_conflicts: 0 },
  cache: { state: "fresh" },
  watcher: null,
  ...fields,
});

describe("vault status", () => {
  it("reads a healthy vault as online", () => {
    expect(vaultStatus(vault())).toEqual({ label: "online", tone: "ok" });
  });

  it("shows syncing and indexing as under way", () => {
    expect(vaultStatus(vault({ health: { state: "syncing", unresolved_conflicts: 0 } }))).toEqual({
      label: "syncing",
      tone: "busy",
    });
    expect(vaultStatus(vault({ cache: { state: "dirty" } }))).toEqual({ label: "indexing", tone: "busy" });
  });

  it("puts errors first, even while a vault indexes", () => {
    const failing = vault({ health: { state: "recovery_required", unresolved_conflicts: 0 }, cache: { state: "dirty" } });
    expect(vaultStatus(failing)).toEqual({ label: "error: recovery required", tone: "error" });
    expect(vaultStatus(vault({ cache: { state: "error", error: "disk full" } })).tone).toBe("error");
  });

  it("names a watcher component that stopped", () => {
    const stopped = vault({
      watcher: {
        components: {
          observer: { running: true, restarts: 0 },
          index: { running: false, restarts: 3, last_error: "boom" },
        },
      },
    });
    expect(vaultStatus(stopped)).toEqual({ label: "error: index stopped", tone: "error" });
  });

  it("asks for a look at a paused, offline or unindexed vault", () => {
    for (const state of ["paused", "offline", "unindexed"]) {
      expect(vaultStatus(vault({ health: { state, unresolved_conflicts: 0 } })).tone).toBe("warn");
    }
  });

  it("says when a vault is not registered on this device", () => {
    expect(vaultStatus(vault({ registered: false, health: null }))).toEqual({
      label: "not registered",
      tone: "muted",
    });
  });
});

describe("formatting", () => {
  it("sizes memory", () => {
    expect(formatBytes(2048)).toBe("2 KiB");
    expect(formatBytes(52_428_800)).toBe("50.0 MiB");
    expect(formatBytes(3 * 1024 ** 3)).toBe("3.0 GiB");
    expect(formatBytes(null)).toBe("unknown");
  });

  it("gives a duration in its two largest units", () => {
    expect(formatDuration(0)).toBe("0 s");
    expect(formatDuration(5_000)).toBe("5 s");
    expect(formatDuration(302_000)).toBe("5 min 2 s");
    expect(formatDuration(3 * 86_400_000 + 4 * 3_600_000 + 59_000)).toBe("3 d 4 h");
    expect(formatDuration(86_400_000 + 60_000)).toBe("1 d");
    expect(formatDuration(undefined)).toBe("unknown");
  });

  it("checks a token name as the server does", () => {
    expect(validTokenName("ci-runner@home")).toBe(true);
    expect(validTokenName("bad name")).toBe(false);
    expect(validTokenName("")).toBe(false);
    expect(validTokenName("x".repeat(65))).toBe(false);
  });
});
