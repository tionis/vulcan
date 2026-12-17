<script lang="ts">
  import { api, type NoteIdentity, type TagCount } from "../lib/api";
  import { href } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { noteTitle } from "../lib/tree";

  let { vaultId, tag }: { vaultId: string; tag: string | null } = $props();

  let tags = $state<TagCount[] | null>(null);
  let notes = $state<NoteIdentity[] | null>(null);
  let error = $state<string | null>(null);

  const bare = (name: string): string => name.replace(/^#/, "");

  $effect(() => {
    void vault.changes; // tags follow edits
    const selected = tag;
    const site = vault.site.name;
    error = null;
    const loading =
      selected === null
        ? api.tags(vaultId, site).then((loaded) => {
            if (site === vault.site.name) tags = loaded;
          })
        : api.tagNotes(vaultId, site, selected).then((loaded) => {
            if (site === vault.site.name && tag === selected) notes = loaded;
          });
    loading.catch((caught: unknown) => {
      error = caught instanceof Error ? caught.message : String(caught);
    });
  });

  const largest = $derived(Math.max(1, ...(tags ?? []).map((each) => each.count)));
</script>

{#if error}
  <p class="error">{error}</p>
{:else if tag === null}
  <h1>Tags</h1>
  {#if tags === null}
    <p class="muted">Loading…</p>
  {:else if tags.length === 0}
    <p class="muted">No note you can read has tags.</p>
  {:else}
    <ul class="cloud">
      {#each tags as each (each.name)}
        <li>
          <a
            href={href({ view: "tags", vault: vaultId, tag: bare(each.name) })}
            style:font-size="{0.9 + (each.count / largest) * 0.6}rem">#{bare(each.name)}</a
          >
          <span class="muted">{each.count}</span>
        </li>
      {/each}
    </ul>
  {/if}
{:else}
  <p><a href={href({ view: "tags", vault: vaultId, tag: null })}>All tags</a></p>
  <h1>#{tag}</h1>
  {#if notes === null}
    <p class="muted">Loading…</p>
  {:else}
    <ul class="notes">
      {#each notes as note (note.path)}
        <li>
          <a href={href({ view: "note", vault: vaultId, path: note.path })}>{noteTitle(note.path)}</a>
          <span class="muted">{note.path}</span>
        </li>
      {/each}
    </ul>
  {/if}
{/if}

<style>
  .cloud {
    list-style: none;
    padding: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 6px 18px;
    max-width: 900px;
  }
  .notes {
    list-style: none;
    padding: 0;
  }
  .notes li {
    padding: 4px 0;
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
