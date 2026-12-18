<script lang="ts">
  // The explorer: the site's folders and pages as an ARIA tree
  // (docs/specs/wiki-shell.md §5.2). One row is in the tab order; arrow
  // keys move between rows and open or close folders, Enter follows the
  // row's link. Folders open on a folder page, named by their folder note.
  import { tick } from "svelte";
  import { href } from "../lib/router.svelte";
  import { folderAndAncestors, ancestors, type TreeFolder } from "../lib/tree";
  import { folderId, treeKey, visibleRows, type TreeRow } from "../lib/treenav";
  import { t } from "../lib/strings";

  let {
    tree,
    vault,
    site,
    current,
  }: {
    tree: TreeFolder;
    vault: string;
    site: string;
    /** What the page shows: a note, or a folder (its path ending in `/`). */
    current: string | null;
  } = $props();

  const storageKey = $derived(`vulcan.explorer.${vault}.${site}`);
  let open = $state(new Set<string>());
  let focused = $state<string | null>(null);
  let list = $state<HTMLUListElement | null>(null);
  let loadedKey = "";

  // Open folders are remembered per vault and site.
  $effect(() => {
    const key = storageKey;
    if (key === loadedKey) return;
    loadedKey = key;
    try {
      const saved: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
      open = new Set(Array.isArray(saved) ? saved.filter((each) => typeof each === "string") : []);
    } catch {
      open = new Set();
    }
  });

  function remember(next: Set<string>): void {
    open = next;
    try {
      localStorage.setItem(storageKey, JSON.stringify([...next]));
    } catch {
      // Storage refused: the state lasts for this page.
    }
  }

  // The folders around the page shown open, so its row is visible.
  $effect(() => {
    if (current === null) return;
    const folders = current.endsWith("/") ? ancestors(current.slice(0, -1) + "/x") : ancestors(current);
    const missing = folders.filter((folder) => folder !== tree.path && !open.has(folder));
    if (missing.length > 0) remember(new Set([...open, ...missing]));
  });

  const rows = $derived(visibleRows(tree, open));
  const tabbable = $derived(
    rows.find((row) => row.id === focused)?.id ??
      rows.find((row) => row.id === current)?.id ??
      rows[0]?.id ??
      null,
  );

  // The page's row scrolls into view when the page changes.
  $effect(() => {
    if (current === null || !list) return;
    const row = list.querySelector<HTMLElement>(`[data-row="${CSS.escape(current)}"]`);
    row?.scrollIntoView({ block: "nearest" });
  });

  function toggle(path: string): void {
    const next = new Set(open);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    remember(next);
  }

  async function focusRow(id: string): Promise<void> {
    focused = id;
    await tick();
    list?.querySelector<HTMLElement>(`[data-row="${CSS.escape(id)}"]`)?.focus();
  }

  function keydown(event: KeyboardEvent, row: TreeRow): void {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const action = treeKey(rows, row.id, event.key);
    switch (action.kind) {
      case "none":
        return;
      case "focus":
        void focusRow(action.id);
        break;
      case "expand":
        remember(new Set([...open, action.path]));
        break;
      case "collapse": {
        const next = new Set(open);
        next.delete(action.path);
        remember(next);
        break;
      }
      case "expandSiblings":
        remember(new Set([...open, ...action.paths]));
        break;
    }
    event.preventDefault();
  }

  function rowHref(row: TreeRow): string {
    return row.folder
      ? href({ view: "folder", vault, path: row.path })
      : href({ view: "note", vault, path: row.path });
  }

  function clicked(row: TreeRow): void {
    focused = row.id;
    // Opening a folder's page shows what is in it.
    if (row.folder && !row.expanded) remember(new Set([...open, ...folderAndAncestors(row.path)]));
  }

  function chevron(event: MouseEvent, row: TreeRow): void {
    event.preventDefault();
    event.stopPropagation();
    focused = row.id;
    toggle(row.path);
  }
</script>

{#if rows.length === 0}
  <p class="muted empty">{t("explorer.empty")}</p>
{:else}
  <ul class="tree" role="tree" aria-label={t("explorer.label")} bind:this={list}>
    {#each rows as row (row.id)}
      <li role="none">
        <a
          role="treeitem"
          class="row"
          class:folder={row.folder}
          class:current={row.id === current}
          href={rowHref(row)}
          data-row={row.id}
          tabindex={row.id === tabbable ? 0 : -1}
          aria-level={row.level}
          aria-setsize={row.siblings}
          aria-posinset={row.position}
          aria-expanded={row.folder ? row.expanded : undefined}
          aria-current={row.id === current ? "page" : undefined}
          aria-selected={row.id === current}
          style:--level={row.level - 1}
          onkeydown={(event) => keydown(event, row)}
          onclick={() => clicked(row)}
          onfocus={() => (focused = row.id)}
        >
          {#if row.folder}
            <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
            <span
              class="chevron"
              class:expanded={row.expanded}
              aria-hidden="true"
              title={t("explorer.toggle", { name: row.label })}
              onclick={(event) => chevron(event, row)}>›</span
            >
          {:else}
            <span class="chevron spacer" aria-hidden="true"></span>
          {/if}
          <span class="label">{row.label}</span>
        </a>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .tree {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 3px 8px 3px calc(4px + var(--level) * 14px);
    border-radius: 6px;
    color: var(--fg);
    text-decoration: none;
    line-height: 1.35;
    outline-offset: -2px;
  }
  .row:hover {
    background: var(--hover);
  }
  .row.folder {
    font-weight: 560;
  }
  .row.current {
    background: var(--selected);
    color: var(--link);
  }
  .label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .chevron {
    flex: none;
    display: inline-flex;
    justify-content: center;
    width: 18px;
    height: 18px;
    border-radius: 4px;
    color: var(--muted);
    transition: transform 0.12s;
    cursor: pointer;
  }
  .chevron:hover {
    background: var(--line);
  }
  .chevron.expanded {
    transform: rotate(90deg);
  }
  .chevron.spacer {
    cursor: default;
  }
  .chevron.spacer:hover {
    background: none;
  }
  .empty {
    padding: 0 8px;
  }
</style>
