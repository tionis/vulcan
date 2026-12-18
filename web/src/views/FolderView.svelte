<script lang="ts">
  // A folder page (docs/specs/wiki-shell.md §4, §10 item 5): the folder
  // note's body when the folder has one, then what the folder holds.
  import { untrack } from "svelte";
  import { api, ApiError, type FolderPage } from "../lib/api";
  import { href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { ALL_SITE } from "../lib/sites";
  import { naturalSort } from "../lib/natural";
  import { settle } from "../lib/navigation";
  import { t } from "../lib/strings";
  import Article from "../components/Article.svelte";
  import Breadcrumbs from "../components/Breadcrumbs.svelte";
  import LinkPreview from "../components/LinkPreview.svelte";
  import NotFound from "../components/NotFound.svelte";
  import TitleBlock from "../components/TitleBlock.svelte";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let folder = $state<FolderPage | null>(null);
  let error = $state<{ status: number; message: string } | null>(null);
  let heading = $state<HTMLElement | null>(null);
  let failedHeading = $state<HTMLElement | null>(null);
  let page = $state<HTMLElement | null>(null);

  const siteTitle = $derived(vault.site.name === ALL_SITE ? vaultId : vault.site.title);

  async function load(target: string, keep: boolean): Promise<void> {
    const site = vault.site.name;
    const current = () => target === path && site === vault.site.name;
    if (!keep) {
      folder = null;
      error = null;
    }
    try {
      const loaded = await api.folder(vaultId, site, target);
      if (!current()) return;
      folder = loaded;
      error = null;
    } catch (caught) {
      if (!current()) return;
      error = {
        status: caught instanceof ApiError ? caught.status : 0,
        message: caught instanceof Error ? caught.message : String(caught),
      };
    }
  }

  $effect(() => {
    void vault.site.name;
    void load(path, false);
  });

  // What a folder holds follows the vault.
  let seen = untrack(() => vault.changes);
  $effect(() => {
    const changes = vault.changes;
    if (changes === seen) return;
    seen = changes;
    untrack(() => void load(path, true));
  });

  // A failed load settles too: focus, scroll and title move to the notice.
  $effect(() => {
    if (error && error.status !== 404 && failedHeading) {
      const target = failedHeading;
      untrack(() => settle(target, t("folder.failed"), siteTitle));
    }
  });

  // A folder without a note settles once its listing shows.
  $effect(() => {
    if (folder && !folder.note) untrack(() => settle(heading, folder!.title, siteTitle));
  });

  const folders = $derived(naturalSort(folder?.folders ?? [], (each) => each.title));
  const notes = $derived(naturalSort(folder?.notes ?? [], (each) => each.title));
  const count = (n: number): string => (n === 1 ? t("folder.countOne") : t("folder.count", { count: n }));
  const display = $derived(
    folder && folder.path === vault.site.root && !folder.note ? siteTitle : (folder?.title ?? ""),
  );
</script>

{#if error}
  {#if error.status === 404}
    <NotFound {vaultId} title={t("folder.notFound")} text={t("folder.notFoundText", { path })} />
  {:else}
    <div class="notice">
      <h1 tabindex="-1" bind:this={failedHeading}>{t("folder.failed")}</h1>
      <p class="error">{error.message}</p>
    </div>
  {/if}
{:else if !folder}
  <p class="muted">{t("app.loading")}</p>
{:else}
  <div class="folder-page" bind:this={page}>
    <Breadcrumbs {vaultId} path={folder.path} root={vault.site.root} folder />
    <TitleBlock {vaultId} title={display} frontmatter={folder.note?.frontmatter ?? null} bind:heading />
    {#if folder.note}
      <Article
        html={folder.note.html}
        title={folder.note.title}
        h1IsTitle={folder.note.h1_is_title}
        onready={() => settle(heading, display, siteTitle)}
      />
    {/if}
    {#if folders.length === 0 && notes.length === 0 && !folder.note}
      <p class="muted">{t("folder.empty")}</p>
    {/if}
    {#if folders.length > 0}
      <section class="listing" aria-labelledby="folder-folders">
        <h2 id="folder-folders">{t("folder.folders")}</h2>
        <ul class="cards">
          {#each folders as each (each.path)}
            <li>
              <a href={href({ view: "folder", vault: vaultId, path: each.path })}>
                <span class="name">{each.title}</span>
                <span class="muted">{count(each.count)}</span>
              </a>
            </li>
          {/each}
        </ul>
      </section>
    {/if}
    {#if notes.length > 0}
      <section class="listing" aria-labelledby="folder-notes">
        <h2 id="folder-notes">{t("folder.notes")}</h2>
        <ul class="pages">
          {#each notes as each (each.path)}
            <li><a href={href({ view: "note", vault: vaultId, path: each.path })}>{each.title}</a></li>
          {/each}
        </ul>
      </section>
    {/if}
  </div>
  <LinkPreview root={page} {vaultId} />
{/if}

<style>
  .folder-page {
    max-width: 960px;
  }
  .listing h2 {
    font-size: 0.8rem;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 28px 0 10px;
  }
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
    gap: 10px;
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .cards a {
    display: flex;
    flex-direction: column;
    gap: 2px;
    height: 100%;
    padding: 10px 14px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--bg-raised);
    color: var(--fg);
    text-decoration: none;
  }
  .cards a:hover {
    border-color: var(--accent);
  }
  .cards .name {
    font-weight: 600;
  }
  .cards .muted {
    font-size: 0.8rem;
  }
  .pages {
    columns: 18rem auto;
    column-gap: 32px;
    margin: 0;
    padding: 0 0 0 1.1em;
  }
  .pages li {
    padding: 3px 0;
    break-inside: avoid;
  }
</style>
