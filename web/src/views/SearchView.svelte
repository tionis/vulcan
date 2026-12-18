<script lang="ts">
  // The linkable results page, `<vault>/search?q=…` (docs/specs/wiki-shell.md
  // §6): the palette's full-text results, grouped by note, paged by note.
  import { api, QueryError, type SearchNote } from "../lib/api";
  import { segments, slugifyFragment } from "../lib/palette";
  import { go, href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";
  import { noteTitle } from "../lib/tree";

  let { vaultId, query }: { vaultId: string; query: string } = $props();

  let text = $state("");
  let hits = $state<SearchNote[]>([]);
  let offset = $state<number | null>(null);
  let total = $state<{ count: number; capped: boolean } | null>(null);
  let warnings = $state<string[]>([]);
  let searching = $state(false);
  let error = $state<QueryError | Error | null>(null);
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
        total = null;
        error = null;
        warnings = [];
        return;
      }
    }
    searching = true;
    try {
      const page = await api.search(vaultId, vault.site.name, target, more ? (offset ?? 0) : 0, 20);
      if (key !== asked) return;
      hits = more ? [...hits, ...page.notes] : page.notes;
      offset = page.has_more ? page.offset + page.notes.length : null;
      total = { count: page.total, capped: page.capped };
      warnings = page.warnings ?? [];
      error = null;
    } catch (caught) {
      if (key !== asked) return;
      hits = [];
      total = null;
      error = caught instanceof Error ? caught : new Error(String(caught));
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
    timer = setTimeout(() => go({ view: "search", vault: vaultId, query: text }, true), 250);
  }

  /** The heading a section's link opens at, when it has one. */
  const fragment = (headings: string[]): string =>
    headings.length > 0 ? `#${slugifyFragment(headings[headings.length - 1] ?? "")}` : "";
</script>

{#snippet marked(value: string, ranges: [number, number][])}
  {#each segments(value, ranges) as part, index (index)}{#if part.mark}<mark>{part.text}</mark>{:else}{part.text}{/if}{/each}
{/snippet}

<div class="search">
  <h1>{t("search.label")}</h1>
  <input
    type="search"
    placeholder={t("search.input")}
    aria-label={t("search.page")}
    aria-describedby="search-status"
    bind:value={text}
    oninput={typed}
  />
  <div id="search-status" aria-live="polite">
    {#if error}
      <div class="error" role="alert">
        <p>{error instanceof QueryError ? t("search.error", { message: error.message }) : error.message}</p>
        {#if error instanceof QueryError && error.suggestions.length > 0}
          <p class="muted">{t("search.try")}</p>
          <ul>
            {#each error.suggestions as suggestion (suggestion)}<li>{suggestion}</li>{/each}
          </ul>
        {/if}
      </div>
    {:else if query.trim() !== "" && hits.length === 0 && !searching}
      <p class="muted">{t("search.nothing", { query })}</p>
    {:else if total}
      <p class="muted">{total.capped ? t("search.countMore", { count: total.count }) : t("search.count", { count: total.count })}</p>
    {/if}
    {#each warnings as warning (warning)}<p class="muted">{warning}</p>{/each}
  </div>
  <ol class="hits">
    {#each hits as hit (hit.path)}
      {@const link = href({ view: "note", vault: vaultId, path: hit.path })}
      <li>
        <a class="title" href={link}>{hit.title || noteTitle(hit.path)}</a>
        <div class="path muted">{hit.path}</div>
        {#each hit.sections as section, index (index)}
          <div class="section">
            {#if section.heading_path.length > 0}
              <a class="crumb" href={link + fragment(section.heading_path)}>{section.heading_path.join(" › ")}</a>
            {/if}
            {#if section.snippet}<p class="snippet">{@render marked(section.snippet, section.highlights)}</p>{/if}
          </div>
        {/each}
        {#if hit.more_sections > 0}
          <div class="muted more">
            {hit.more_sections === 1 ? t("search.moreOne") : t("search.more", { count: hit.more_sections })}
          </div>
        {/if}
      </li>
    {/each}
  </ol>
  {#if offset !== null}
    <button type="button" class="more-results" disabled={searching} onclick={() => run(query, true)}>{t("search.moreResults")}</button>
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
  .title {
    font-weight: 600;
  }
  .section {
    margin-top: 6px;
  }
  .crumb {
    font-size: 0.85rem;
  }
  .snippet {
    margin: 2px 0 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    font-size: 0.9rem;
  }
  mark {
    background: var(--mark);
    color: var(--fg);
    border-radius: 2px;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
  .more {
    font-size: 0.8rem;
    margin-top: 4px;
  }
  .more-results {
    margin-top: 12px;
  }
</style>
