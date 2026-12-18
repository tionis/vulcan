<script lang="ts">
  // The folders above a page, each linking its folder page; inside the
  // site the root is the site itself (docs/specs/wiki-shell.md §10 item 7).
  import { href } from "../lib/router.svelte";
  import { crumbs } from "../lib/sites";
  import { vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";

  let {
    vaultId,
    path,
    root,
    folder = false,
  }: {
    vaultId: string;
    /** The page's vault path: a note, or a folder when `folder`. */
    path: string;
    /** The site's root, `""` outside it. */
    root: string;
    folder?: boolean;
  } = $props();

  // A folder's crumbs are its parents': the folder itself is the title.
  const folders = $derived(crumbs(folder ? `${path}/` : path, root).filter((each) => each.path !== path));
  const labels = $derived(
    new Map(
      (vault.notes ?? []).flatMap((note) =>
        note.folder_note && note.title ? [[note.folder_note, note.title] as const] : [],
      ),
    ),
  );
  const siteTitle = $derived(vault.site.name === "all" ? vaultId : vault.site.title);
  const atRoot = $derived(folder && (path === root || path === ""));
</script>

{#if !atRoot}
  <nav class="crumbs" aria-label={t("crumbs.label")}>
    <ol>
      <li><a href={href({ view: "home", vault: vaultId })}>{siteTitle}</a></li>
      {#each folders as each (each.path)}
        <li><a href={href({ view: "folder", vault: vaultId, path: each.path })}>{labels.get(each.path) ?? each.label}</a></li>
      {/each}
    </ol>
  </nav>
{/if}

<style>
  .crumbs ol {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 0;
    list-style: none;
    margin: 0 0 6px;
    padding: 0;
    font-size: 0.875rem;
    color: var(--muted);
  }
  .crumbs li + li::before {
    content: "/";
    margin: 0 6px;
    color: var(--line-strong);
  }
  .crumbs a {
    color: var(--muted);
    text-decoration: none;
  }
  .crumbs a:hover {
    color: var(--link);
    text-decoration: underline;
  }
</style>
