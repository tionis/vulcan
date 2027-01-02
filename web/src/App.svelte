<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { rememberFragment, signInHref } from "./lib/api";
  import { fragmentHref, go, href, router } from "./lib/router.svelte";
  import { loadSession, openVault, session, vault } from "./lib/store.svelte";
  import { applyTheme, followSystem, nextTheme, storedTheme, type Theme } from "./lib/theme";
  import { buildTree } from "./lib/tree";
  import { folderId } from "./lib/treenav";
  import { ALL_SITE, currentSite, siteParam } from "./lib/sites";
  import { syncLabel } from "./lib/live";
  import { settle } from "./lib/navigation";
  import { t, type StringKey } from "./lib/strings";
  import Explorer from "./components/Explorer.svelte";
  import NotFound from "./components/NotFound.svelte";
  import NoteView from "./views/NoteView.svelte";
  import CanvasView from "./views/CanvasView.svelte";
  import DrawingView from "./views/DrawingView.svelte";
  import FolderView from "./views/FolderView.svelte";
  import SearchView from "./views/SearchView.svelte";
  import TagsView from "./views/TagsView.svelte";
  import GraphView from "./views/GraphView.svelte";
  import PropertiesView from "./views/PropertiesView.svelte";
  import HubView from "./views/HubView.svelte";
  import SearchPalette from "./components/SearchPalette.svelte";
  import { recentKey, rememberPage } from "./lib/palette";
  import WorkView from "./views/WorkView.svelte";
  import NewNoteView from "./views/NewNoteView.svelte";
  import ManageView from "./views/ManageView.svelte";
  import HistoryView from "./views/HistoryView.svelte";
  import ChangesView from "./views/ChangesView.svelte";
  import AdminView from "./views/AdminView.svelte";
  import PairView from "./views/PairView.svelte";
  import { folderOf } from "./lib/manage";

  let theme = $state<Theme>(storedTheme());
  let menu = $state(false);
  let menuButton = $state<HTMLButtonElement | null>(null);
  let drawer = $state<HTMLElement | null>(null);
  let main = $state<HTMLElement | null>(null);
  let searchButton = $state<HTMLButtonElement | null>(null);
  let palette = $state(false);

  onMount(() => {
    applyTheme(theme);
    void loadSession();
    return followSystem(() => theme);
  });

  const route = $derived(router.route);
  // Where sign-in returns: the page shown now, so it follows navigation.
  const signInTo = $derived.by(() => {
    void route;
    return signInHref();
  });
  // The skip link names the page shown, which changes without a reload.
  const skipHref = $derived.by(() => {
    void route;
    return fragmentHref("main");
  });

  /** Skips to the page's content without leaving it: the router would follow the link. */
  function skip(event: MouseEvent): void {
    event.preventDefault();
    main?.focus();
    main?.scrollIntoView({ block: "start" });
  }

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
  const tree = $derived(vault.notes ? buildTree(vault.notes, vault.site.root, vault.canvases) : null);
  // The note the site opens on, as the server found it among its pages.
  const homePath = $derived(vault.site.home);
  /** The explorer row of the page shown: a note, or a folder's row id. */
  const shown = $derived(
    route.view === "note" || route.view === "canvas" || route.view === "drawing" || route.view === "edit"
      ? route.path
      : route.view === "folder"
        ? folderId(route.path === "" ? vault.site.root : route.path)
        : route.view === "home"
          ? homePath
          : null,
  );
  /** The frame (docs/specs/wiki-shell.md §10 item 6). */
  const frame = $derived(
    route.view === "note" || route.view === "home"
      ? "note"
      : route.view === "graph" || route.view === "hub" || route.view === "work"
        ? "full"
        : route.view === "canvas" || route.view === "drawing"
          ? "canvas"
          : "listing",
  );
  const siteTitle = $derived(vault.site.name === ALL_SITE ? (vaultId ?? "") : vault.site.title);

  // Follow the vault and site the address names, and name a vault when it names none.
  // A pre-effect: the store changes the site and clears the tree before the page's views
  // and the explorer run their effects for the new address, not in the middle of them.
  $effect.pre(() => {
    if (vaultId === null) return;
    const [id, shownSite] = [vaultId, site];
    untrack(() => openVault(id, shownSite));
    if (routeVault === null && route.view === "home") go({ view: "home", vault: vaultId }, true);
  });

  // Views that show at once settle here; notes and folders when loaded.
  const viewTitles: Partial<Record<string, StringKey>> = {
    search: "search.label",
    tags: "nav.tags",
    properties: "nav.properties",
    graph: "nav.graph",
    hub: "nav.hub",
    work: "nav.work",
    new: "new.title",
    changes: "changes.title",
    admin: "admin.title",
    pair: "pair.title",
  };
  $effect(() => {
    void router.visits;
    const key = viewTitles[route.view];
    if (!key || !main) return;
    const region = main;
    void tick().then(() =>
      untrack(() => settle(region.querySelector<HTMLElement>("h1") ?? region, t(key), siteTitle)),
    );
  });

  // The drawer closes when the page changes.
  $effect(() => {
    void router.visits;
    untrack(() => {
      if (menu) closeMenu(false);
    });
  });

  /**
   * Opens the drawer and moves focus into it: to the explorer's row in the
   * tab order (the page shown, else the first), else its first control.
   * The drawer is visible at once (only its slide is animated), so focus
   * lands; the page behind is inert while it is open.
   */
  async function openMenu(): Promise<void> {
    menu = true;
    await tick();
    const target =
      drawer?.querySelector<HTMLElement>('[role="treeitem"][tabindex="0"]') ??
      drawer?.querySelector<HTMLElement>("a[href], button, select");
    target?.focus();
  }

  // The drawer is the phone's: widening the window past it closes it.
  onMount(() => {
    const wide = window.matchMedia("(min-width: 800px)");
    const close = (): void => {
      if (wide.matches && menu) closeMenu(false);
    };
    wide.addEventListener("change", close);
    return () => wide.removeEventListener("change", close);
  });

  function closeMenu(restore = true): void {
    menu = false;
    if (restore) menuButton?.focus();
  }

  // What had focus before the palette opened, to return to.
  let beforePalette: HTMLElement | null = null;

  function openPalette(): void {
    beforePalette = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    menu = false;
    palette = true;
  }

  /** Closes the palette; `navigated` when it opened a page, which takes focus. */
  function closePalette(navigated = false): void {
    palette = false;
    const back = beforePalette;
    beforePalette = null;
    if (navigated) return;
    // The shell is inert until the palette is gone.
    void tick().then(() => {
      if (back?.isConnected && back !== document.body) back.focus();
      else searchButton?.focus();
    });
  }

  function keys(event: KeyboardEvent): void {
    if (event.key === "Escape" && menu) {
      closeMenu();
      return;
    }
    const target = event.target as HTMLElement | null;
    const typing =
      target?.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target?.tagName ?? "");
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key.toLowerCase() === "k" && (event.metaKey || event.ctrlKey) && !event.altKey && !inHub) {
      event.preventDefault();
      if (palette) closePalette();
      else openPalette();
    } else if (event.key === "/" && !typing && !event.metaKey && !event.ctrlKey && !palette && !inHub) {
      event.preventDefault();
      openPalette();
    } else if (event.key === "Escape" && typing && !palette) {
      target?.blur();
    }
  }

  // Recent pages are kept per vault, site and signed-in reader.
  const recentScope = $derived(recentKey(vaultId ?? "", vault.site.name, session.me?.subject ?? null));

  // The pages read, newest first, for the palette.
  $effect(() => {
    const path = route.view === "note" ? route.path : route.view === "home" ? homePath : null;
    if (!path || vaultId === null) return;
    const known = vault.notes?.find((each) => each.path === path);
    if (known) rememberPage(recentScope, { path, title: known.title ?? known.filename.replace(/\.md$/, "") });
  });

  function switchVault(event: Event): void {
    go({ view: "home", vault: (event.currentTarget as HTMLSelectElement).value }, false, null);
  }

  function switchSite(event: Event): void {
    if (vaultId === null) return;
    const name = (event.currentTarget as HTMLSelectElement).value;
    go({ view: "home", vault: vaultId }, false, siteParam(name, access?.default_site));
  }

  const themeLabel = $derived(
    theme === "system" ? t("theme.system") : theme === "light" ? t("theme.light") : t("theme.dark"),
  );
  const sync = $derived(vault.sync ? { state: vault.sync.state, ...syncLabel(vault.sync) } : null);
  const liveLabel = $derived(
    vault.live === "open"
      ? t("live.open")
      : vault.live === "connecting"
        ? t("live.connecting")
        : t("live.closed"),
  );
  const inHub = $derived(route.view === "hub");
  const inWork = $derived(route.view === "work");
  /** Where a new note goes by default: the folder of the page shown. */
  const newFolder = $derived(
    route.view === "note" ? folderOf(route.path) || null : route.view === "folder" ? route.path || null : null,
  );
</script>

<svelte:window onkeydown={keys} />

{#snippet scope(id: string)}
  {#if usable.length > 1}
    <select id="vault-{id}" aria-label={t("vault.label")} value={vaultId} onchange={switchVault}>
      {#each usable as each (each.id)}
        <option value={each.id}>{each.id}</option>
      {/each}
    </select>
  {:else}
    <span class="vault">{vaultId}</span>
  {/if}
  {#if sites.length > 1}
    <select id="site-{id}" aria-label={t("site.label")} value={site.name} onchange={switchSite}>
      {#each sites as each (each.name)}
        <option value={each.name}>{each.title}</option>
      {/each}
    </select>
  {/if}
{/snippet}

<!-- The badge counts the reader's unread inbox items (posts, subscribed vault changes and
     settled asks), as the hub's live stream reports them; the Inbox tab shows the same count,
     and Needs me counts its asks itself. -->
{#snippet unreadBadge()}
  {#if vault.unread}
    {@const label = t("nav.unread", { count: vault.unread })}
    <span class="badge" title={label} aria-hidden="true">{vault.unread}</span><span class="sr-only">{label}</span>
  {/if}
{/snippet}

{#if session.loading}
  <main class="center muted">{t("app.loading")}</main>
{:else if session.error}
  <main class="center">
    <h1>{t("app.unreachable")}</h1>
    <p class="muted">{session.error}</p>
    <button type="button" onclick={() => loadSession()}>{t("app.retry")}</button>
  </main>
{:else if !session.me?.signed_in || vaultId === null}
  <main class="center">
    <h1>{t("app.name")}</h1>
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
  </main>
{:else}
  <a class="skip-link" href={skipHref} onclick={skip} inert={palette}>{t("skip.content")}</a>
  <div class="shell frame-{frame}" class:drawer-open={menu} inert={palette}>
    <header class="topbar no-print">
      {#if frame !== "full"}
        <button
          type="button"
          class="icon menu-toggle"
          aria-label={menu ? t("nav.closeMenu") : t("nav.openMenu")}
          aria-expanded={menu}
          aria-controls="explorer"
          bind:this={menuButton}
          onclick={() => (menu ? closeMenu() : void openMenu())}><span aria-hidden="true">☰</span></button
        >
      {/if}
      <a class="brand" href={href({ view: "home", vault: vaultId })}>{t("app.name")}</a>
      <div class="scope">{@render scope("top")}</div>
      {#if !inHub}
        <button
          type="button"
          class="search"
          aria-haspopup="dialog"
          aria-keyshortcuts="Control+K Meta+K /"
          bind:this={searchButton}
          onclick={openPalette}
        >
          <span aria-hidden="true">⌕</span>
          <span class="label">{t("search.open")}</span>
          <kbd aria-hidden="true">{t("search.shortcut")}</kbd>
        </button>
      {/if}
      <nav class="links" aria-label={t("nav.main")}>
        <a href={href({ view: "new", vault: vaultId, folder: newFolder })} aria-current={route.view === "new" ? "page" : undefined}>{t("nav.new")}</a>
        <a href={href({ view: "graph", vault: vaultId })} aria-current={route.view === "graph" ? "page" : undefined}>{t("nav.graph")}</a>
        <a href={href({ view: "tags", vault: vaultId, tag: null })} aria-current={route.view === "tags" ? "page" : undefined}>{t("nav.tags")}</a>
        <a href={href({ view: "properties", vault: vaultId, key: null })} aria-current={route.view === "properties" ? "page" : undefined}>{t("nav.properties")}</a>
        <a href={href({ view: "work", vault: vaultId, slug: null })} aria-current={inWork ? "page" : undefined}>{t("nav.work")}</a>
        <a href={href({ view: "hub", vault: vaultId, section: "needs-me", id: null })} class="hub" aria-current={inHub ? "page" : undefined}>
          {t("nav.hub")}{@render unreadBadge()}
        </a>
        {#if access?.operator}
          <a href={href({ view: "admin", vault: vaultId, section: "vaults" })} aria-current={route.view === "admin" ? "page" : undefined}>{t("nav.admin")}</a>
        {/if}
      </nav>
      {#if sync}
        <span class="sync {sync.state}" title={sync.title}>{sync.text}</span>
      {/if}
      <span class="live {vault.live}" title={t("live.title")}>{liveLabel}</span>
      <button
        type="button"
        class="theme"
        aria-label={t("theme.label", { theme: themeLabel })}
        onclick={() => {
          theme = nextTheme(theme);
          applyTheme(theme);
        }}>{themeLabel}</button
      >
      <span class="who muted" title={session.me.subject ?? ""}>{access?.human ?? session.me.subject}</span>
    </header>
    <nav class="phone-switch no-print" aria-label={t("nav.switch")} inert={menu}>
      <a href={href({ view: "home", vault: vaultId })} aria-current={inHub || inWork ? undefined : "page"}>{t("nav.wiki")}</a>
      <a href={href({ view: "hub", vault: vaultId, section: "needs-me", id: null })} aria-current={inHub ? "page" : undefined}>
        {t("nav.hub")}{@render unreadBadge()}
      </a>
      <a href={href({ view: "work", vault: vaultId, slug: null })} aria-current={inWork ? "page" : undefined}>{t("nav.work")}</a>
    </nav>
    {#if frame !== "full"}
      <nav class="explorer no-print" id="explorer" aria-label={t("nav.folders")} bind:this={drawer}>
        <div class="drawer-only">{@render scope("drawer")}</div>
        {#if vault.error}
          <p class="error">{vault.error}</p>
        {:else if tree}
          <!-- The tree and the site it belongs to come from the vault store, which changes
               both at once. The site in the address changes first: a mounted explorer
               reading it would run for the new site against a tree already cleared. -->
          {#key `${vaultId}/${vault.site.name}`}
            <Explorer {tree} vault={vaultId} site={vault.site.name} current={shown} />
          {/key}
        {:else}
          <p class="muted">{t("app.loading")}</p>
        {/if}
        <ul class="drawer-only drawer-links">
          <li><a href={href({ view: "new", vault: vaultId, folder: newFolder })}>{t("nav.new")}</a></li>
          <li><a href={href({ view: "graph", vault: vaultId })}>{t("nav.graph")}</a></li>
          <li><a href={href({ view: "tags", vault: vaultId, tag: null })}>{t("nav.tags")}</a></li>
          <li><a href={href({ view: "properties", vault: vaultId, key: null })}>{t("nav.properties")}</a></li>
          {#if access?.operator}
            <li><a href={href({ view: "admin", vault: vaultId, section: "vaults" })}>{t("nav.admin")}</a></li>
          {/if}
        </ul>
      </nav>
      {#if menu}
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="backdrop no-print" onclick={() => closeMenu()}></div>
      {/if}
    {/if}
    <main id="main" tabindex="-1" bind:this={main} inert={menu}>
      {#if route.view === "note"}
        {#key `${vaultId}/${route.path}`}
          <NoteView {vaultId} path={route.path} />
        {/key}
      {:else if route.view === "canvas"}
        {#key `${vaultId}/${route.path}`}
          <CanvasView {vaultId} path={route.path} />
        {/key}
      {:else if route.view === "drawing"}
        {#key `${vaultId}/${route.path}`}
          <DrawingView {vaultId} path={route.path} />
        {/key}
      {:else if route.view === "folder"}
        {#key `${vaultId}/${route.path}`}
          <FolderView {vaultId} path={route.path} />
        {/key}
      {:else if route.view === "search"}
        <SearchView {vaultId} query={route.query} />
      {:else if route.view === "tags"}
        <TagsView {vaultId} tag={route.tag} />
      {:else if route.view === "hub"}
        <HubView {vaultId} section={route.section} id={route.id} />
      {:else if route.view === "work"}
        {#key `${vaultId}/${route.slug ?? ""}`}
          <WorkView {vaultId} slug={route.slug} reader={session.me?.subject ?? null} />
        {/key}
      {:else if route.view === "new"}
        {#key `${vaultId}/${route.folder ?? ""}`}
          <NewNoteView {vaultId} folder={route.folder} />
        {/key}
      {:else if route.view === "manage"}
        {#key `${vaultId}/${route.path}`}
          <ManageView {vaultId} path={route.path} />
        {/key}
      {:else if route.view === "edit"}
        {#key `${vaultId}/${route.path}`}
          <!-- The editor (CodeMirror and Yjs) loads only when a note is edited. -->
          {#await import("./views/EditNote.svelte") then editor}
            <editor.default {vaultId} path={route.path} />
          {/await}
        {/key}
      {:else if route.view === "history"}
        {#key `${vaultId}/${route.path}`}
          <HistoryView {vaultId} path={route.path} />
        {/key}
      {:else if route.view === "changes"}
        <ChangesView {vaultId} />
      {:else if route.view === "admin"}
        <AdminView {vaultId} section={route.section} />
      {:else if route.view === "pair"}
        <PairView />
      {:else if route.view === "properties"}
        <PropertiesView {vaultId} key={route.key} />
      {:else if route.view === "graph"}
        <GraphView {vaultId} />
      {:else if route.view === "home"}
        {#if homePath}
          {#key `${vaultId}/${homePath}`}
            <NoteView {vaultId} path={homePath} />
          {/key}
        {:else if vault.notes !== null}
          <!-- No home note: the site's root folder page stands in. -->
          {#key `${vaultId}/${vault.site.name}`}
            <FolderView {vaultId} path="" />
          {/key}
        {:else}
          <p class="muted">{t("app.loading")}</p>
        {/if}
      {:else}
        <NotFound {vaultId} />
      {/if}
    </main>
  </div>
  <div id="route-announcer" class="sr-only" aria-live="polite" aria-atomic="true"></div>
  {#if palette}
    <SearchPalette {vaultId} recentScope={recentScope} onclose={closePalette} />
  {/if}
{/if}

<style>
  .center {
    max-width: 520px;
    margin: 18vh auto 0;
    padding: 0 24px;
  }
  .skip-link {
    position: absolute;
    left: 8px;
    top: -60px;
    z-index: 100;
    padding: 8px 14px;
    border-radius: var(--radius);
    background: var(--accent);
    color: var(--accent-fg);
    font-weight: 600;
  }
  .skip-link:focus {
    top: 8px;
  }
  /* Three regions: explorer, article (with its side column in the note
     frame), from 800 px; below, the explorer is a drawer. */
  .shell {
    display: grid;
    grid-template-columns: 272px minmax(0, 1fr);
    grid-template-rows: auto 1fr;
    grid-template-areas: "top top" "explorer main";
    min-height: 100vh;
  }
  .shell.frame-full {
    grid-template-columns: minmax(0, 1fr);
    grid-template-areas: "top" "main";
  }
  .topbar {
    grid-area: top;
    position: sticky;
    top: 0;
    z-index: 20;
    display: flex;
    align-items: center;
    gap: 12px;
    height: var(--header-height);
    padding: 0 16px;
    border-bottom: 1px solid var(--line);
    background: color-mix(in srgb, var(--bg) 92%, transparent);
    backdrop-filter: blur(6px);
  }
  .brand {
    font-weight: 700;
    color: var(--fg);
    text-decoration: none;
  }
  .scope {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .vault {
    color: var(--muted);
  }
  select {
    font: inherit;
    font-size: 0.875rem;
    padding: 3px 6px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
    max-width: 180px;
  }
  .search {
    flex: 1;
    max-width: 420px;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 10px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--muted);
    font: inherit;
    text-align: left;
    cursor: text;
  }
  .search .label {
    flex: 1;
  }
  .search kbd {
    font-size: 0.75rem;
    border: 1px solid var(--line);
    border-radius: 4px;
    padding: 0 4px;
  }
  .links {
    display: flex;
    gap: 14px;
  }
  .links a {
    color: var(--fg);
    text-decoration: none;
    white-space: nowrap;
  }
  .links a:hover,
  .links a[aria-current="page"] {
    color: var(--link);
  }
  .links a[aria-current="page"] {
    text-decoration: underline;
    text-underline-offset: 6px;
  }
  .badge {
    margin-left: 4px;
    padding: 0 6px;
    border-radius: 9px;
    background: var(--accent);
    color: var(--accent-fg);
    font-size: 0.75rem;
  }
  .live,
  .sync {
    font-size: 0.75rem;
    color: var(--muted);
    white-space: nowrap;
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
  .explorer {
    grid-area: explorer;
    position: sticky;
    top: var(--header-height);
    height: calc(100vh - var(--header-height));
    overflow: auto;
    overscroll-behavior: contain;
    padding: 16px 8px 24px;
    border-right: 1px solid var(--line);
    font-size: 0.9rem;
  }
  main {
    grid-area: main;
    min-width: 0;
    padding: 28px 40px 80px;
  }
  main:focus {
    outline: none;
  }
  .frame-listing main {
    max-width: 1100px;
  }
  .menu-toggle,
  .phone-switch,
  .drawer-only,
  .backdrop {
    display: none;
  }
  .drawer-links {
    list-style: none;
    margin: 16px 0 0;
    padding: 12px 8px 0;
    border-top: 1px solid var(--line);
  }
  .drawer-links li {
    padding: 4px 0;
  }
  /* Narrower, only a sync failure keeps its place in the bar. */
  @media (max-width: 1199px) {
    .who,
    .sync:not(.error) {
      display: none;
    }
  }
  @media (max-width: 999px) {
    .live {
      display: none;
    }
  }
  @media (max-width: 799px) {
    .shell,
    .shell.frame-full {
      grid-template-columns: minmax(0, 1fr);
      grid-template-areas: "top" "switch" "main";
      grid-template-rows: auto auto 1fr;
    }
    .topbar {
      gap: 8px;
      padding: 0 10px;
    }
    .menu-toggle {
      display: inline-block;
    }
    .scope,
    .links,
    .search kbd {
      display: none;
    }
    .sync {
      max-width: 30vw;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .drawer-only {
      display: block;
    }
    .drawer-only:first-child {
      display: flex;
      flex-wrap: wrap;
      gap: 8px;
      padding: 0 8px 12px;
    }
    .phone-switch {
      grid-area: switch;
      display: flex;
      gap: 4px;
      padding: 6px 10px;
      border-bottom: 1px solid var(--line);
      background: var(--bg);
    }
    .phone-switch a {
      flex: 1;
      padding: 6px;
      border-radius: 6px;
      text-align: center;
      color: var(--fg);
      text-decoration: none;
    }
    .phone-switch a[aria-current="page"] {
      background: var(--selected);
      color: var(--link);
      font-weight: 600;
    }
    .explorer {
      position: fixed;
      z-index: 30;
      inset: var(--header-height) auto 0 0;
      width: min(85vw, 320px);
      height: auto;
      background: var(--bg);
      box-shadow: var(--shadow);
      transform: translateX(-100%);
      visibility: hidden;
      /* Closing, it hides once slid away; opening, it shows at once. */
      transition:
        transform 0.18s ease,
        visibility 0s linear 0.18s;
    }
    .drawer-open .explorer {
      transform: none;
      visibility: visible;
      transition: transform 0.18s ease;
    }
    .backdrop {
      display: block;
      position: fixed;
      z-index: 25;
      inset: var(--header-height) 0 0 0;
      background: rgb(0 0 0 / 0.35);
    }
    main {
      padding: 18px 16px 64px;
    }
  }
  @media print {
    .shell {
      display: block;
    }
    main {
      padding: 0;
    }
  }
</style>
