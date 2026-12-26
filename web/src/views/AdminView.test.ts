// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import AdminView from "./AdminView.svelte";

let mounted: Record<string, unknown> | null = null;
afterEach(() => {
  if (mounted) unmount(mounted);
  mounted = null;
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

/** Answers the hub API by route (`admin/vaults`, …) with `answers`. */
function stubHub(answers: Record<string, [number, unknown]>): string[] {
  const routes: string[] = [];
  vi.stubGlobal("fetch", async (input: URL | string) => {
    const route = new URL(String(input)).pathname.replace(/^.*\/hub\/api\//, "");
    routes.push(route);
    const [status, answer] = answers[route] ?? [404, { error: { code: "not_found", message: "no" } }];
    return new Response(JSON.stringify(answer), { status });
  });
  return routes;
}

async function settled(): Promise<void> {
  for (let round = 0; round < 10; round++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await tick();
  }
  flushSync();
}

const vault = (id: string, state: string, cache = "fresh") => ({
  id,
  wiki_id: id,
  registered: true,
  health: { state, unresolved_conflicts: 0 },
  cache: { state: cache },
  watcher: null,
});

describe("AdminView", () => {
  it("lists the operated vaults with a status each", async () => {
    stubHub({
      "admin/vaults": [
        200,
        {
          daemon_running: true,
          checked_unix_ms: Date.now(),
          vaults: [vault("notes", "healthy"), vault("work", "syncing"), vault("wiki", "healthy", "dirty"), vault("old", "failing")],
        },
      ],
    });
    mounted = mount(AdminView, { target: document.body, props: { vaultId: "notes", section: "vaults" } });
    await settled();
    const statuses = [...document.querySelectorAll("tbody .status")].map((cell) => cell.textContent?.trim());
    expect(statuses).toEqual(["online", "syncing", "indexing", "error: failing"]);
    expect(document.body.textContent).not.toContain("No daemon answers");
  });

  it("names a --no-sync vault's sync external", async () => {
    const elsewhere = { ...vault("elsewhere", "healthy"), health: { state: "healthy", sync_state: "external", unresolved_conflicts: 0 } };
    stubHub({ "admin/vaults": [200, { daemon_running: true, checked_unix_ms: Date.now(), vaults: [elsewhere, vault("plain", "healthy")] }] });
    mounted = mount(AdminView, { target: document.body, props: { vaultId: "elsewhere", section: "vaults" } });
    await settled();
    const external = document.querySelector("tbody span[title]");
    expect(external?.textContent).toBe("external");
    expect(external?.getAttribute("title")).toContain("--no-sync");
    expect(document.body.textContent).toContain("no sync");
  });

  it("says when no daemon answers", async () => {
    stubHub({ "admin/vaults": [200, { daemon_running: false, checked_unix_ms: 0, vaults: [vault("notes", "unindexed")] }] });
    mounted = mount(AdminView, { target: document.body, props: { vaultId: "notes", section: "vaults" } });
    await settled();
    expect(document.body.textContent).toContain("No daemon answers on this device");
  });

  it("shows the daemon's health and recent errors", async () => {
    stubHub({
      "admin/health": [
        200,
        {
          version: "0.6.0",
          checked_unix_ms: Date.now(),
          daemon: {
            running: true,
            pid: 41,
            started_unix_ms: 1,
            uptime_ms: 3_660_000,
            memory_rss_bytes: 52_428_800,
            services: [],
          },
          listener: { pid: 41, in_daemon: true, started_unix_ms: 1, uptime_ms: 60_000, memory_rss_bytes: null, mcp_sessions: 2 },
          watchers: [
            { vault: "notes", running: 1, total: 2, components: { observer: { running: true, restarts: 0 }, index: { running: false, restarts: 4 } } },
          ],
          errors: [{ at_unix_ms: Date.now(), vault: "notes", source: "sync", message: "push refused" }],
        },
      ],
    });
    mounted = mount(AdminView, { target: document.body, props: { vaultId: "notes", section: "health" } });
    await settled();
    const text = document.body.textContent ?? "";
    expect(text).toContain("1 h 1 min");
    expect(text).toContain("50.0 MiB");
    expect(text).toContain("inside the daemon");
    expect(text).toContain("push refused");
    expect([...document.querySelectorAll("tbody .status")].map((cell) => cell.textContent?.trim())).toEqual([
      "running",
      "stopped",
    ]);
  });

  it("shows the server's refusal to someone who is no operator", async () => {
    const routes = stubHub({
      "admin/vaults": [403, { error: { code: "permission_denied", message: "the operator views are for operators" } }],
    });
    mounted = mount(AdminView, { target: document.body, props: { vaultId: "notes", section: "vaults" } });
    await settled();
    expect(document.querySelector("[role=alert]")?.textContent).toContain("for operators");
    expect(document.querySelector("table")).toBeNull();
    expect(routes).toEqual(["admin/vaults"]);
  });
});
