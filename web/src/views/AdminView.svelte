<script lang="ts">
  // The operator views (roadmap 13.2, docs/specs/web-app.md §7): the
  // status of each vault the reader operates on this listener, and the
  // daemon's health with recent errors, polled while the page shows.
  // Tokens are made and revoked in the hub's Connections. The server
  // decides who is an operator and refuses everyone else.
  import { ApiError } from "../lib/api";
  import {
    formatBytes,
    formatDuration,
    vaultStatus,
    type AdminHealth,
    type AdminVaults,
  } from "../lib/admin";
  import { hub } from "../lib/hub";
  import { href } from "../lib/router.svelte";
  import { formatDate, t } from "../lib/strings";

  let { vaultId, section }: { vaultId: string; section: string } = $props();

  /** How often a shown view asks again. */
  const POLL_MS = 10_000;

  let vaults = $state<AdminVaults | null>(null);
  let health = $state<AdminHealth | null>(null);
  let error = $state<string | null>(null);
  let refused = $state(false);

  const when = (ms: number | null | undefined): string =>
    ms === null || ms === undefined || ms === 0 ? t("admin.never") : formatDate(ms);

  async function load(name: string): Promise<void> {
    try {
      if (name === "vaults") vaults = await hub.adminVaults(vaultId);
      else if (name === "health") health = await hub.adminHealth(vaultId);
      error = null;
      refused = false;
    } catch (caught) {
      refused = caught instanceof ApiError && (caught.status === 403 || caught.status === 401);
      error = caught instanceof Error ? caught.message : String(caught);
    }
  }

  $effect(() => {
    const name = section;
    void vaultId;
    void load(name);
    const timer = setInterval(() => {
      if (!document.hidden && !refused) void load(name);
    }, POLL_MS);
    return () => clearInterval(timer);
  });

  const tabs: [string, string][] = [
    ["vaults", t("admin.vaults")],
    ["health", t("admin.health")],
  ];
</script>

<div class="admin-page">
  <h1 tabindex="-1">{t("admin.title")}</h1>
  <nav class="tabs" aria-label={t("admin.title")}>
    {#each tabs as [name, label] (name)}
      <a href={href({ view: "admin", vault: vaultId, section: name })} aria-current={section === name ? "page" : undefined}>{label}</a>
    {/each}
    <a href={href({ view: "hub", vault: vaultId, section: "connections", id: null })}>{t("admin.tokens")}</a>
  </nav>

  {#if refused}
    <p class="error" role="alert">{t("admin.forOperators")} {error}</p>
  {:else if error}
    <p class="error" role="alert">{t("admin.failed", { message: error })}</p>
  {/if}

  {#if refused}
    <!-- Nothing more to show. -->
  {:else if section === "vaults"}
    {#if vaults === null}
      {#if !error}<p class="muted">{t("app.loading")}</p>{/if}
    {:else}
      {#if !vaults.daemon_running}
        <p class="notice">{t("admin.daemonDown")}</p>
      {/if}
      {#if vaults.vaults.length === 0}
        <p class="muted">{t("admin.noVaults")}</p>
      {:else}
        <table>
          <caption class="muted">{t("admin.checked", { time: when(vaults.checked_unix_ms), seconds: POLL_MS / 1000 })}</caption>
          <thead>
            <tr>
              <th scope="col">{t("admin.vault")}</th>
              <th scope="col">{t("admin.status")}</th>
              <th scope="col">{t("admin.sync")}</th>
              <th scope="col">{t("admin.cache")}</th>
              <th scope="col">{t("admin.lastSync")}</th>
            </tr>
          </thead>
          <tbody>
            {#each vaults.vaults as entry (entry.id)}
              {@const status = vaultStatus(entry)}
              <tr>
                <th scope="row">
                  <a href={href({ view: "home", vault: entry.id })}>{entry.id}</a>
                  {#if entry.wiki_id && entry.wiki_id !== entry.id}<span class="muted">({entry.wiki_id})</span>{/if}
                </th>
                <td>
                  <span class="status {status.tone}" data-status={status.tone}>{status.label}</span>
                  {#if entry.health?.detail}<div class="muted small">{entry.health.detail}</div>{/if}
                  {#if entry.health?.last_failure}
                    <div class="small">{entry.health.last_failure.summary}</div>
                  {/if}
                </td>
                <td>
                  {#if entry.health?.sync_state === "external"}
                    <span title={t("admin.externalSyncHint")}>{t("admin.externalSync")}</span>
                  {:else}
                    {entry.health?.sync_state?.replace(/_/g, " ") ?? t("admin.noSync")}
                  {/if}
                  {#if entry.health?.unresolved_conflicts}
                    <div class="error small">{t("admin.conflicts", { count: entry.health.unresolved_conflicts })}</div>
                  {/if}
                </td>
                <td>
                  {entry.cache?.state ?? t("admin.unknown")}
                  {#if entry.cache?.error}<div class="error small">{entry.cache.error}</div>{/if}
                </td>
                <td>{when(entry.health?.last_sync_attempt_unix_ms)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    {/if}
  {:else if section === "health"}
    {#if health === null}
      {#if !error}<p class="muted">{t("app.loading")}</p>{/if}
    {:else}
      <p class="muted small">{t("admin.checked", { time: when(health.checked_unix_ms), seconds: POLL_MS / 1000 })}</p>
      <div class="cards">
        <section aria-labelledby="admin-daemon">
          <h2 id="admin-daemon">{t("admin.daemon")}</h2>
          {#if health.daemon === null}
            <p class="muted">{t("admin.noDaemonState")}</p>
          {:else}
            <dl>
              <dt>{t("admin.state")}</dt>
              <dd>
                <span class="status {health.daemon.running ? 'ok' : 'warn'}">
                  {health.daemon.running ? t("admin.running") : t("admin.notRunning")}
                </span>
              </dd>
              {#if health.daemon.running}
                <dt>{t("admin.uptime")}</dt><dd>{formatDuration(health.daemon.uptime_ms)}</dd>
                <dt>{t("admin.memory")}</dt><dd>{formatBytes(health.daemon.memory_rss_bytes)}</dd>
                <dt>{t("admin.pid")}</dt><dd>{health.daemon.pid ?? t("admin.unknown")}</dd>
              {:else if health.daemon.probe_error}
                <dt>{t("admin.probe")}</dt><dd>{health.daemon.probe_error}</dd>
              {/if}
            </dl>
          {/if}
        </section>
        <section aria-labelledby="admin-listener">
          <h2 id="admin-listener">{t("admin.listener")}</h2>
          <dl>
            <dt>{t("admin.version")}</dt><dd>{health.version}</dd>
            <dt>{t("admin.uptime")}</dt><dd>{formatDuration(health.listener.uptime_ms)}</dd>
            <dt>{t("admin.memory")}</dt><dd>{formatBytes(health.listener.memory_rss_bytes)}</dd>
            <dt>{t("admin.pid")}</dt>
            <dd>{health.listener.pid} · {health.listener.in_daemon ? t("admin.inDaemon") : t("admin.standalone")}</dd>
            <dt>{t("admin.sessions")}</dt><dd>{health.listener.mcp_sessions}</dd>
          </dl>
        </section>
      </div>

      <h2>{t("admin.watchers")}</h2>
      {#if health.watchers.length === 0}
        <p class="muted">{t("admin.watchersNone")}</p>
      {:else}
        <table>
          <thead>
            <tr>
              <th scope="col">{t("admin.vault")}</th>
              <th scope="col">{t("admin.component")}</th>
              <th scope="col">{t("admin.state")}</th>
              <th scope="col">{t("admin.restarts")}</th>
            </tr>
          </thead>
          <tbody>
            {#each health.watchers as watcher (watcher.vault)}
              {#each Object.entries(watcher.components) as [name, component] (name)}
                <tr>
                  <th scope="row">{watcher.vault}</th>
                  <td>{name}</td>
                  <td>
                    <span class="status {component.running ? 'ok' : 'error'}">
                      {component.running ? t("admin.running") : t("admin.stopped")}
                    </span>
                  </td>
                  <td>{component.restarts}</td>
                </tr>
              {/each}
            {/each}
          </tbody>
        </table>
      {/if}

      {#if health.daemon && health.daemon.services.length > 0}
        <h2>{t("admin.services")}</h2>
        <table>
          <thead>
            <tr>
              <th scope="col">{t("admin.service")}</th>
              <th scope="col">{t("admin.state")}</th>
              <th scope="col">{t("admin.restarts")}</th>
              <th scope="col">{t("admin.lastFailure")}</th>
            </tr>
          </thead>
          <tbody>
            {#each health.daemon.services as service (service.id)}
              <tr>
                <th scope="row">{service.id}</th>
                <td>{service.state.replace(/_/g, " ")}</td>
                <td>{service.restart_count}</td>
                <td>{service.last_failure ? `${service.last_failure.category}: ${service.last_failure.detail}` : ""}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}

      <h2>{t("admin.errors")}</h2>
      {#if health.errors.length === 0}
        <p class="muted">{t("admin.errorsNone")}</p>
      {:else}
        <table>
          <thead>
            <tr>
              <th scope="col">{t("admin.time")}</th>
              <th scope="col">{t("admin.vault")}</th>
              <th scope="col">{t("admin.source")}</th>
              <th scope="col">{t("admin.message")}</th>
            </tr>
          </thead>
          <tbody>
            {#each health.errors as entry, index (index)}
              <tr>
                <td>{when(entry.at_unix_ms)}</td>
                <td>{entry.vault}</td>
                <td>{entry.component ? `${entry.source} (${entry.component})` : entry.source}</td>
                <td>
                  {entry.message}
                  {#if entry.fix}<div class="muted small">{entry.fix}</div>{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    {/if}
  {:else}
    <p><a href={href({ view: "admin", vault: vaultId, section: "vaults" })}>{t("admin.vaults")}</a></p>
  {/if}
</div>

<style>
  .admin-page {
    max-width: 960px;
  }
  .tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 14px;
    border-bottom: 1px solid var(--line);
    padding-bottom: 6px;
    margin-bottom: 12px;
  }
  .tabs a[aria-current="page"] {
    font-weight: 600;
    color: var(--accent);
  }
  table {
    border-collapse: collapse;
    width: 100%;
    margin-bottom: 16px;
  }
  caption {
    text-align: left;
    caption-side: bottom;
    padding-top: 4px;
    font-size: 0.85em;
  }
  th,
  td {
    text-align: left;
    vertical-align: top;
    padding: 4px 8px;
    border-bottom: 1px solid var(--line);
  }
  tbody th {
    font-weight: 500;
  }
  .small {
    font-size: 0.85em;
  }
  .status {
    font-weight: 600;
  }
  .status::before {
    content: "● ";
  }
  .status.ok {
    color: var(--ok);
  }
  .status.error {
    color: var(--danger);
  }
  .status.busy {
    color: var(--accent);
  }
  .status.warn,
  .status.muted {
    color: var(--muted);
  }
  .notice {
    background: var(--warn-bg);
    border: 1px solid var(--warn-line);
    padding: 6px 10px;
    border-radius: 4px;
  }
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
    gap: 12px 24px;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 2px 12px;
    margin: 0 0 12px;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
  }
</style>
