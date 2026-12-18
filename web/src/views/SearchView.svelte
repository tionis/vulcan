<script lang="ts">
  import { api, type SearchNote } from "../lib/api";
  import { go, href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { noteTitle } from "../lib/tree";

  let { vaultId, query }: { vaultId: string; query: string } = $props();

  let text = $state("");
  let hits = $state<SearchNote[]>([]);
  let offset = $state<number | null>(null);
  let searching = $state(false);
  let error = $state<string | null>(null);
  let timer: ReturnType<typeof setTimeout> | undefined;
  // What the shown hits answer: a query in a site.
  let asked = "";

  async function run(target: string, more: boolean): Promise<void> {
    const key = `${vault.site.name}\n${target}`;
    if (!more) {
      asked = key;
      offset = null;
      if (target.trim() === "") {
        hits = [];
        return;
      }
    }
    searching = true;
    try {
      const page = await api.search(
        vaultId,
        vault.site.name,
        target,
        more ? (offset ?? 0) : 0,
      );
      if (key !== asked) return;
      hits = more ? [...hits, ...page.notes] : page.notes;
      offset = page.has_more ? page.offset + page.notes.length : null;
      error = null;
    } catch (caught) {
      if (key === asked) error = caught instanceof Error ? caught.message : String(caught);
    } finally {
      if (key === asked) searching = false;
    }
  }

  $effect(() => {
    void vault.site.name; // a new site searches again
    text = query;
    void run(query, false);
  });

  function typed(): void {
    clearTimeout(timer);
    timer = setTimeout(() => go({ view: "search", vault: vaultId, query: text }, true), 200);
  }
</script>

<div class="search">
  <input
    type="search"
    placeholder="Search the vault"
    aria-label="Search the vault"
    bind:value={text}
    oninput={typed}
  />
  {#if error}
    <p class="error">{error}</p>
  {:else if query.trim() !== "" && hits.length === 0 && !searching}
    <p class="muted">Nothing matches <strong>{query}</strong>.</p>
  {/if}
  <ol class="hits">
    {#each hits as hit (hit.path)}
      <li>
        <a href={href({ view: "note", vault: vaultId, path: hit.path })}>{hit.title || noteTitle(hit.path)}</a>
        <div class="path muted">{hit.path}</div>
        {#each hit.sections as section, index (index)}
          {#if section.heading_path.length > 0}
            <div class="muted">{section.heading_path.join(" › ")}</div>
          {/if}
          {#if section.snippet}<p class="snippet">{section.snippet}</p>{/if}
        {/each}
      </li>
    {/each}
  </ol>
  {#if offset !== null}
    <button type="button" class="more" disabled={searching} onclick={() => run(asked, true)}>More results</button>
  {/if}
</div>

<style>
  .search {
    max-width: 760px;
  }
  input {
    width: 100%;
    box-sizing: border-box;
    padding: 10px 12px;
    font: inherit;
    font-size: 1.05rem;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--card);
    color: var(--fg);
  }
  .hits {
    list-style: none;
    padding: 0;
  }
  .hits li {
    padding: 10px 0;
    border-bottom: 1px solid var(--line);
  }
  .path {
    font-size: 0.8rem;
  }
  .snippet {
    margin: 4px 0 0;
    white-space: pre-wrap;
    font-size: 0.9rem;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
  .more {
    margin-top: 12px;
  }
</style>
