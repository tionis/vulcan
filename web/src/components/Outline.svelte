<script lang="ts">
  // The outline from the renderer's headings, following the reading
  // position (scroll spy).
  import type { RenderedHeading } from "../lib/api";
  import { fragmentHref } from "../lib/router.svelte";
  import { spyHeadings } from "../lib/scrollspy";
  import { t } from "../lib/strings";

  let {
    headings,
    root,
  }: {
    headings: RenderedHeading[];
    /** The article the headings are in. */
    root: HTMLElement | null;
  } = $props();

  let active = $state<string | null>(null);
  const top = $derived(Math.min(...headings.map((heading) => heading.level)));

  $effect(() => {
    if (!root || headings.length === 0) return;
    return spyHeadings(
      root,
      headings.map((heading) => heading.id),
      (id) => (active = id),
    );
  });
</script>

{#if headings.length > 1}
  <nav class="outline" aria-label={t("side.outline")}>
    <h2>{t("side.outline")}</h2>
    <ol>
      {#each headings as heading (heading.id)}
        <li style:--depth={heading.level - top}>
          <a
            href={fragmentHref(heading.id)}
            class:active={heading.id === active}
            aria-current={heading.id === active ? "location" : undefined}>{heading.text}</a
          >
        </li>
      {/each}
    </ol>
  </nav>
{/if}

<style>
  ol {
    list-style: none;
    margin: 0;
    padding: 0;
    border-left: 1px solid var(--line);
  }
  li {
    padding-left: calc(10px + var(--depth) * 12px);
  }
  a {
    display: block;
    padding: 2px 0;
    color: var(--muted);
    text-decoration: none;
    line-height: 1.35;
    margin-left: -1px;
  }
  a:hover {
    color: var(--fg);
  }
  a.active {
    color: var(--link);
    font-weight: 560;
  }
</style>
