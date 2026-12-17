<script lang="ts">
  import { api } from "../lib/api";
  import { filterGraph, type GraphData } from "../lib/graph";
  import { go } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import GraphCanvas from "../components/GraphCanvas.svelte";

  let { vaultId }: { vaultId: string } = $props();

  let graph = $state<GraphData | null>(null);
  let error = $state<string | null>(null);
  let filter = $state("");
  let orphans = $state(true);

  $effect(() => {
    void vault.changes; // the graph follows edits
    const id = vaultId;
    const site = vault.site.name;
    api.graph(id, site).then(
      (loaded) => {
        if (id !== vaultId || site !== vault.site.name) return;
        graph = loaded;
        error = null;
      },
      (caught: unknown) => {
        error = caught instanceof Error ? caught.message : String(caught);
      },
    );
  });

  const shown = $derived(graph ? filterGraph(graph, filter, orphans) : null);
</script>

<h1>Graph</h1>
{#if error}
  <p class="error">{error}</p>
{:else if !shown}
  <p class="muted">Loading…</p>
{:else}
  <div class="controls">
    <input type="search" placeholder="Filter notes" aria-label="Filter notes" bind:value={filter} />
    <label><input type="checkbox" bind:checked={orphans} /> Notes without links</label>
    <span class="muted">{shown.nodes.length} notes · {shown.edges.length} links</span>
  </div>
  {#if graph && graph.nodes.length === 0}
    <p class="muted">No note you can read.</p>
  {:else}
    <GraphCanvas
      data={shown}
      height={Math.max(360, window.innerHeight - 220)}
      onopen={(path) => go({ view: "note", vault: vaultId, path })}
    />
  {/if}
{/if}

<style>
  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 16px;
    margin-bottom: 12px;
    font-size: 0.9rem;
  }
  .controls input[type="search"] {
    padding: 5px 9px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg);
    color: var(--fg);
    font: inherit;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
</style>
