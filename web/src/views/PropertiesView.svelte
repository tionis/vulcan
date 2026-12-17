<script lang="ts">
  import { api, type PropertyKey, type PropertyValue } from "../lib/api";
  import { href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { noteTitle } from "../lib/tree";

  let { vaultId, key }: { vaultId: string; key: string | null } = $props();

  let keys = $state<PropertyKey[] | null>(null);
  let values = $state<PropertyValue[] | null>(null);
  let error = $state<string | null>(null);
  let filter = $state("");

  $effect(() => {
    void vault.changes; // properties follow edits
    const selected = key;
    const site = vault.site.name;
    error = null;
    const loading =
      selected === null
        ? api.properties(vaultId, site).then((loaded) => {
            if (key === null && site === vault.site.name) keys = loaded;
          })
        : api.propertyValues(vaultId, site, selected).then((loaded) => {
            if (key === selected && site === vault.site.name) values = loaded;
          });
    loading.catch((caught: unknown) => {
      error = caught instanceof Error ? caught.message : String(caught);
    });
  });

  // Coming back from one key to the list shows the old one until it loads.
  $effect(() => {
    void key;
    values = null;
    filter = "";
  });

  const needle = $derived(filter.trim().toLowerCase());
  const shownKeys = $derived(
    (keys ?? []).filter((each) => each.key.toLowerCase().includes(needle)),
  );
  const shownValues = $derived(
    (values ?? []).filter((each) => each.value.toLowerCase().includes(needle)),
  );
</script>

{#if error}
  <p class="error">{error}</p>
{:else if key === null}
  <h1>Properties</h1>
  {#if keys === null}
    <p class="muted">Loading…</p>
  {:else if keys.length === 0}
    <p class="muted">No note you can read has properties.</p>
  {:else}
    <input class="filter" type="search" placeholder="Filter properties" aria-label="Filter properties" bind:value={filter} />
    <table>
      <thead><tr><th>Property</th><th>Notes</th><th>Types</th></tr></thead>
      <tbody>
        {#each shownKeys as each (each.key)}
          <tr>
            <td><a href={href({ view: "properties", vault: vaultId, key: each.key })}>{each.key}</a></td>
            <td class="number">{each.count}</td>
            <td class="muted">{each.types.join(", ")}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
{:else}
  <p><a href={href({ view: "properties", vault: vaultId, key: null })}>All properties</a></p>
  <h1>{key}</h1>
  {#if values === null}
    <p class="muted">Loading…</p>
  {:else if values.length === 0}
    <p class="muted">No note you can read gives <code>{key}</code> a value.</p>
  {:else}
    <input class="filter" type="search" placeholder="Filter values" aria-label="Filter values" bind:value={filter} />
    <ul class="values">
      {#each shownValues as each (each.value)}
        <li>
          <details open={values.length <= 5}>
            <summary><span class="value">{each.value}</span> <span class="muted">{each.count}</span></summary>
            <ul class="notes">
              {#each each.notes as path (path)}
                <li>
                  <a href={href({ view: "note", vault: vaultId, path })}>{noteTitle(path)}</a>
                  <span class="muted">{path}</span>
                </li>
              {/each}
            </ul>
          </details>
        </li>
      {/each}
    </ul>
  {/if}
{/if}

<style>
  .filter {
    margin-bottom: 12px;
    padding: 5px 9px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg);
    color: var(--fg);
    font: inherit;
  }
  table {
    border-collapse: collapse;
    font-size: 0.92rem;
  }
  th {
    text-align: left;
    font-weight: 600;
    color: var(--muted);
    padding: 4px 16px 4px 0;
  }
  td {
    padding: 4px 16px 4px 0;
    border-top: 1px solid var(--line);
  }
  .number {
    text-align: right;
  }
  .values,
  .notes {
    list-style: none;
    padding: 0;
  }
  .values > li {
    padding: 3px 0;
  }
  summary {
    cursor: pointer;
  }
  .value {
    overflow-wrap: anywhere;
  }
  .notes {
    margin: 4px 0 6px 18px;
  }
  .notes .muted {
    font-size: 0.8rem;
    margin-left: 8px;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
</style>
