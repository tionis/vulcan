<script lang="ts">
  // The title block of the article header contract
  // (docs/specs/wiki-shell.md §4): the title once, tags as pills, when it
  // last changed, and the properties folded away.
  import { href } from "../lib/router.svelte";
  import { visibleProperties } from "../lib/sites";
  import { vault } from "../lib/store.svelte";
  import { formatDate, t } from "../lib/strings";
  import { frontmatterTags, HEADER_KEYS } from "../lib/titles";

  let {
    vaultId,
    title,
    frontmatter = null,
    updated = null,
    heading = $bindable(null),
  }: {
    vaultId: string;
    title: string;
    frontmatter?: Record<string, unknown> | null;
    /** When the note last changed (ISO 8601), when known. */
    updated?: string | null;
    /** The title's element, focused after navigation. */
    heading?: HTMLElement | null;
  } = $props();

  const tags = $derived(frontmatterTags(frontmatter));
  const properties = $derived(
    frontmatter
      ? visibleProperties(
          Object.entries(frontmatter).filter(([key]) => !HEADER_KEYS.has(key)),
          vault.site.properties,
        )
      : [],
  );

  function show(value: unknown): string {
    if (Array.isArray(value)) return value.map(show).join(", ");
    if (value !== null && typeof value === "object") return JSON.stringify(value);
    return String(value);
  }
</script>

<header class="title-block">
  <h1 class="title" tabindex="-1" bind:this={heading}>{title}</h1>
  {#if tags.length > 0 || updated}
    <div class="meta">
      {#if tags.length > 0}
        <ul class="tags" aria-label={t("note.tags")}>
          {#each tags as tag (tag)}
            <li><a class="pill" href={href({ view: "tags", vault: vaultId, tag })}>#{tag}</a></li>
          {/each}
        </ul>
      {/if}
      {#if updated}
        <span class="updated muted">{t("note.updated", { date: formatDate(updated) })}</span>
      {/if}
    </div>
  {/if}
  {#if properties.length > 0}
    <details class="properties">
      <summary>{t("note.properties")} <span class="muted">{properties.length}</span></summary>
      <dl>
        {#each properties as [key, value] (key)}
          <dt><a href={href({ view: "properties", vault: vaultId, key })}>{key}</a></dt>
          <dd>{show(value)}</dd>
        {/each}
      </dl>
    </details>
  {/if}
</header>

<style>
  .title-block {
    margin-bottom: 20px;
    max-width: var(--measure);
  }
  .title {
    margin: 0 0 8px;
    font-size: clamp(1.75rem, 1.4rem + 1.2vw, 2.25rem);
    line-height: 1.15;
    overflow-wrap: break-word;
  }
  .title:focus {
    outline: none;
  }
  .title:focus-visible {
    outline: 2px solid var(--focus);
  }
  .meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 14px;
    font-size: 0.875rem;
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .properties {
    margin-top: 12px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--bg-raised);
    font-size: 0.9rem;
  }
  .properties summary {
    padding: 6px 12px;
    cursor: pointer;
    color: var(--muted);
  }
  .properties dl {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 4px 16px;
    margin: 0;
    padding: 4px 12px 10px;
  }
  .properties dt a {
    color: var(--muted);
    text-decoration: none;
  }
  .properties dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
