<script lang="ts">
  import Tree from "./Tree.svelte";
  import { href } from "../lib/router.svelte";
  import type { TreeFolder } from "../lib/tree";

  let {
    folder,
    vault,
    current,
    open,
    toggle,
  }: {
    folder: TreeFolder;
    vault: string;
    /** The note shown, highlighted. */
    current: string | null;
    /** Folders shown open. */
    open: ReadonlySet<string>;
    toggle: (path: string) => void;
  } = $props();
</script>

<ul class="tree" role="group">
  {#each folder.folders as child (child.path)}
    {@const expanded = open.has(child.path)}
    <li>
      <button
        type="button"
        class="folder"
        aria-expanded={expanded}
        onclick={() => toggle(child.path)}
      >
        <span class="chevron" class:expanded aria-hidden="true">›</span>{child.name}
      </button>
      {#if expanded}
        <Tree folder={child} {vault} {current} {open} {toggle} />
      {/if}
    </li>
  {/each}
  {#each folder.notes as note (note.path)}
    <li>
      <a
        class="note"
        class:current={note.path === current}
        aria-current={note.path === current ? "page" : undefined}
        href={href({ view: "note", vault, path: note.path })}>{note.name}</a
      >
    </li>
  {/each}
</ul>

<style>
  .tree {
    list-style: none;
    margin: 0;
    padding: 0 0 0 12px;
  }
  :global(nav > .tree) {
    padding-left: 0;
  }
  .folder,
  .note {
    display: block;
    width: 100%;
    padding: 3px 8px;
    border-radius: 6px;
    text-align: left;
    color: var(--fg);
    font: inherit;
    text-decoration: none;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .folder {
    background: none;
    border: 0;
    cursor: pointer;
    font-weight: 550;
  }
  .folder:hover,
  .note:hover {
    background: var(--hover);
  }
  .note.current {
    background: var(--selected);
    color: var(--accent);
  }
  .chevron {
    display: inline-block;
    width: 14px;
    transition: transform 0.12s;
    color: var(--muted);
  }
  .chevron.expanded {
    transform: rotate(90deg);
  }
</style>
