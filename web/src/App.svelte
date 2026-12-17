<script lang="ts">
  import { onMount } from "svelte";
  import { rememberFragment, signInHref } from "./lib/api";
  import { go, href, router } from "./lib/router.svelte";
  import { loadSession, openVault, session, vault } from "./lib/store.svelte";
  import { applyTheme, nextTheme, storedTheme, type Theme } from "./lib/theme";
  import { ancestors, buildTree } from "./lib/tree";
  import { currentSite, siteParam } from "./lib/sites";
  import { syncLabel } from "./lib/live";
  import Tree from "./components/Tree.svelte";
  import NoteView from "./views/NoteView.svelte";
  import SearchView from "./views/SearchView.svelte";
  import TagsView from "./views/TagsView.svelte";
  import GraphView from "./views/GraphView.svelte";
  import PropertiesView from "./views/PropertiesView.svelte";
  import HubView from "./views/HubView.svelte";

  let theme = $state<Theme>(storedTheme());
  let open = $state(new Set<string>());
  let menu = $state(false);
  let searchBox = $state<HTMLInputElement | null>(null);
  let headerQuery = $state("");

  onMount(() => {
    applyTheme(theme);
    void loadSession();
  });

  const route = $derived(router.route);
  // Where sign-in returns: the page shown now, so it follows navigation.
  const signInTo = $derived.by(() => {
    void route;
    return signInHref();
  });
  const usable = $derived((session.me?.vaults ?? []).filter((each) => !each.error));
  const refused = $derived((session.me?.vaults ?? []).filter((each) => each.error));
  const routeVault = $derived(route.view === "missing" ? null : route.vault);
  const vaultId = $derived(
    routeVault !== null && usable.some((each) => each.id === routeVault)
      ? routeVault
      : (usable[0]?.id ?? null),
  );
  const access = $derived(usable.find((each) => each.id === vaultId) ?? null);
  const sites = $derived(access?.sites ?? []);
  const site = $derived(currentSite(sites, access?.default_site, router.site));
  const tree = $derived(vault.notes ? buildTree(vault.notes, vault.site.root) : null);
  // The note the site opens on, as the server found it among its pages.
  const homePath = $derived(vault.site.home);
  const shownNote = $derived(route.view === "note" ? route.path : null);

  // Follow the vault and site the address names, and name a vault when it names none.
  $effect(() => {
    if (vaultId === null) return;
    openVault(vaultId, site);
    if (routeVault === null && route.view === "home") go({ view: "home", vault: vaultId }, true);
  });

  // Open the folders leading to the note shown.
  $effect(() => {
    if (shownNote === null) return;
    const missing = ancestors(shownNote).filter((folder) => !open.has(folder));
    if (missing.length > 0) open = new Set([...open, ...missing]);
  });

  function toggle(path: string): void {
    const next = new Set(open);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    open = next;
  }

  function search(event: SubmitEvent): void {
    event.preventDefault();
    if (vaultId === null) return;
    go({ view: "search", vault: vaultId, query: headerQuery });
    headerQuery = "";
    searchBox?.blur();
  }

  function keys(event: KeyboardEvent): void {
    const target = event.target as HTMLElement | null;
    const typing =
      target?.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target?.tagName ?? "");
    if (event.key === "/" && !typing && !event.metaKey && !event.ctrlKey) {
      event.preventDefault();
      searchBox?.focus();
    } else if (event.key === "Escape" && typing) {
      target?.blur();
    }
  }

  function switchVault(event: Event): void {
    go({ view: "home", vault: (event.currentTarget as HTMLSelectElement).value }, false, null);
  }

  function switchSite(event: Event): void {
    if (vaultId === null) return;
    const name = (event.currentTarget as HTMLSelectElement).value;
    go({ view: "home", vault: vaultId }, false, siteParam(name, access?.default_site));
  }

  const themeLabel = $derived(theme === "system" ? "Auto" : theme === "light" ? "Light" : "Dark");
  const sync = $derived(vault.sync ? { state: vault.sync.state, ...syncLabel(vault.sync) } : null);
  const liveLabel = $derived(
    vault.live === "open" ? "Live" : vault.live === "connecting" ? "Connecting…" : "Offline",
  );
</script>

<svelte:window onkeydown={keys} />

{#if session.loading}
  <div class="center muted">Loading…</div>
{:else if session.error}
  <div class="center">
    <h1>Vulcan is unreachable</h1>
    <p class="muted">{session.error}</p>
    <button type="button" onclick={() => loadSession()}>Try again</button>
  </div>
{:else if !session.me?.signed_in || vaultId === null}
  <div class="center">
    <h1>Vulcan</h1>
    {#if session.me?.signed_in}
      <p>
        You are signed in as <code>{session.me.subject}</code>, but no vault here lets you in.
      </p>
      {#each refused as each (each.id)}
        <p class="muted"><strong>{each.id}</strong>: {each.error?.message}</p>
      {/each}
    {:else if session.me?.sign_in}
      <p>Sign in to read this wiki and its hub.</p>
      <a class="button" href={signInTo} onclick={() => rememberFragment()}>Sign in with IndieAuth</a>
    {:else}
      <p class="muted">
        This listener has no web sign-in: it needs its OAuth with IndieAuth
        (see the MCP setup guide).
      </p>
    {/if}
  </div>
{:else}
  <div class="shell" class:menu>
    <header>
      <button type="button" class="icon menu-toggle" aria-label="Folders" onclick={() => (menu = !menu)}>☰</button>
      <a class="brand" href={href({ view: "home", vault: vaultId })}>Vulcan</a>
      {#if usable.length > 1}
        <select aria-label="Vault" value={vaultId} onchange={switchVault}>
          {#each usable as each (each.id)}
            <option value={each.id}>{each.id}</option>
          {/each}
        </select>
      {:else}
        <span class="vault">{vaultId}</span>
      {/if}
      {#if sites.length > 1}
        <select aria-label="Site" value={site.name} onchange={switchSite}>
          {#each sites as each (each.name)}
            <option value={each.name}>{each.title}</option>
          {/each}
        </select>
      {/if}
      <form class="search" role="search" onsubmit={search}>
        <input
          type="search"
          placeholder="Search  /"
          aria-label="Search"
          bind:this={searchBox}
          bind:value={headerQuery}
        />
      </form>
      <nav class="links">
        <a href={href({ view: "graph", vault: vaultId })}>Graph</a>
        <a href={href({ view: "tags", vault: vaultId, tag: null })}>Tags</a>
        <a href={href({ view: "properties", vault: vaultId, key: null })}>Properties</a>
        <a href={href({ view: "hub", vault: vaultId, section: "inbox", id: null })} class="hub">
          Hub{#if vault.unread}<span class="badge" aria-label="{vault.unread} unread">{vault.unread}</span>{/if}
        </a>
      </nav>
      {#if sync}
        <span class="sync {sync.state}" title={sync.title}>{sync.text}</span>
      {/if}
      <span class="live {vault.live}" title="Updates as the vault and the hub change">{liveLabel}</span>
      <button
        type="button"
        class="theme"
        title="Colour theme"
        onclick={() => {
          theme = nextTheme(theme);
          applyTheme(theme);
        }}>{themeLabel}</button
      >
      <span class="who muted" title={session.me.subject ?? ""}>{access?.human ?? session.me.subject}</span>
    </header>
    <nav class="sidebar" aria-label="Notes">
      {#if vault.error}
        <p class="error">{vault.error}</p>
      {:else if tree}
        <Tree folder={tree} vault={vaultId} current={shownNote} {open} {toggle} />
        {#if tree.notes.length === 0 && tree.folders.length === 0}
          <p class="muted">No notes you can read.</p>
        {/if}
      {:else}
        <p class="muted">Loading…</p>
      {/if}
    </nav>
    <main onclick={() => (menu = false)} role="presentation">
      {#if route.view === "note"}
        {#key `${vaultId}/${route.path}`}
          <NoteView {vaultId} path={route.path} />
        {/key}
      {:else if route.view === "search"}
        <SearchView {vaultId} query={route.query} />
      {:else if route.view === "tags"}
        <TagsView {vaultId} tag={route.tag} />
      {:else if route.view === "hub"}
        <HubView {vaultId} section={route.section} id={route.id} />
      {:else if route.view === "properties"}
        <PropertiesView {vaultId} key={route.key} />
      {:else if route.view === "graph"}
        <GraphView {vaultId} />
      {:else if route.view === "home"}
        {#if homePath}
          {#key `${vaultId}/${homePath}`}
            <NoteView {vaultId} path={homePath} />
          {/key}
        {:else}
          <h1>{vault.site.name === "all" ? vaultId : vault.site.title}</h1>
          <p class="muted">
            {vault.notes?.length ?? 0} notes. Pick one on the left, search with <kbd>/</kbd>, or
            browse the <a href={href({ view: "tags", vault: vaultId, tag: null })}>tags</a>.
          </p>
        {/if}
      {:else}
        <h1>Nothing here</h1>
        <p><a href={href({ view: "home", vault: vaultId })}>Back to the vault</a></p>
      {/if}
    </main>
  </div>
{/if}

<style>
  .center {
    max-width: 520px;
    margin: 18vh auto 0;
    padding: 0 24px;
  }
  .shell {
    display: grid;
    grid-template-columns: 280px minmax(0, 1fr);
    grid-template-rows: auto minmax(0, 1fr);
    height: 100vh;
  }
  header {
    grid-column: 1 / -1;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 16px;
    border-bottom: 1px solid var(--line);
    background: var(--card);
  }
  .brand {
    font-weight: 700;
    color: var(--fg);
    text-decoration: none;
  }
  .vault {
    color: var(--muted);
  }
  .search {
    flex: 1;
    max-width: 420px;
  }
  .search input {
    width: 100%;
    box-sizing: border-box;
    padding: 6px 10px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg);
    color: var(--fg);
    font: inherit;
  }
  .links {
    display: flex;
    gap: 12px;
  }
  .links a {
    color: var(--fg);
    text-decoration: none;
  }
  .badge {
    margin-left: 4px;
    padding: 0 6px;
    border-radius: 9px;
    background: var(--accent);
    color: var(--card);
    font-size: 0.75rem;
  }
  .live {
    font-size: 0.75rem;
    color: var(--muted);
  }
  .live::before {
    content: "●";
    margin-right: 4px;
  }
  .live.open::before {
    color: var(--ok);
  }
  .live.closed::before {
    color: var(--danger);
  }
  .sync {
    font-size: 0.75rem;
    color: var(--muted);
  }
  .sync.error {
    color: var(--danger);
  }
  .sync.paused {
    color: var(--accent);
  }
  .theme {
    font-size: 0.8rem;
  }
  .who {
    font-size: 0.85rem;
    max-width: 160px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sidebar {
    overflow: auto;
    padding: 12px 8px;
    border-right: 1px solid var(--line);
    font-size: 0.92rem;
  }
  main {
    overflow: auto;
    padding: 24px 32px 64px;
  }
  .menu-toggle {
    display: none;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
  @media (max-width: 760px) {
    .shell {
      grid-template-columns: minmax(0, 1fr);
    }
    .sidebar {
      display: none;
      position: fixed;
      inset: 49px auto 0 0;
      width: 80vw;
      background: var(--bg);
      z-index: 2;
    }
    .shell.menu .sidebar {
      display: block;
    }
    .menu-toggle {
      display: inline-block;
    }
    .who,
    .live,
    .sync {
      display: none;
    }
    main {
      padding: 16px;
    }
  }
</style>
