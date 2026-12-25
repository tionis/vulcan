<script lang="ts">
  // A JSON Canvas drawn read-only (roadmap 18.5): nodes placed on a
  // surface the reader pans by dragging and zooms with Ctrl and the wheel
  // (a trackpad pinch), the buttons or the keyboard. Groups lie beneath,
  // edges over them as SVG curves, and the other nodes on top in the
  // canvas's order. Text nodes show the server's rendered Markdown, file
  // nodes the note they name (or that it is unavailable), link nodes their
  // site. Nothing is loaded from other origins.
  import type { Snippet } from "svelte";
  import { ApiError, api, type CanvasData, type CanvasNode } from "../lib/api";
  import PanZoom from "../components/PanZoom.svelte";
  import { bounds, canvasColor, edgeShape, linkSite, safeUrl, type Rect } from "../lib/canvas";
  import { enhance } from "../lib/enhance";
  import { keepSite } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let data = $state<CanvasData | null>(null);
  let error = $state<string | null>(null);

  $effect(() => {
    void vault.changes; // the canvas follows edits
    const [id, site, shown] = [vaultId, vault.site.name, path];
    api.canvas(id, site, shown).then(
      (loaded) => {
        if (id !== vaultId || shown !== path) return;
        data = loaded;
        error = null;
      },
      (caught: unknown) => {
        if (id !== vaultId || shown !== path) return;
        error =
          caught instanceof ApiError && caught.status === 404
            ? t("canvas.notFound", { path: shown })
            : caught instanceof Error
              ? caught.message
              : String(caught);
      },
    );
  });

  const rects = $derived(new Map((data?.nodes ?? []).map((node) => [node.id, node as Rect])));
  const box = $derived(bounds([...rects.values()]));
  const groups = $derived((data?.nodes ?? []).filter((node) => node.type === "group"));
  const cards = $derived((data?.nodes ?? []).filter((node) => node.type !== "group"));
  const edges = $derived(
    (data?.edges ?? []).flatMap((edge) => {
      const [from, to] = [rects.get(edge.from_node), rects.get(edge.to_node)];
      if (!from || !to) return [];
      const shape = edgeShape(from, to, {
        fromSide: edge.from_side,
        toSide: edge.to_side,
        fromArrow: edge.from_end === "arrow",
        toArrow: edge.to_end === "arrow",
      });
      return [{ edge, shape, color: canvasColor(edge.color) }];
    }),
  );

  /** Puts the server's sanitized HTML in place, with the app's link and callout behaviour. */
  function rendered(html: string) {
    return (element: HTMLElement) => {
      element.innerHTML = html;
      keepSite(element);
      return enhance(element);
    };
  }

  const place = (node: Rect) => ({
    left: `${node.x}px`,
    top: `${node.y}px`,
    width: `${node.width}px`,
    height: `${node.height}px`,
  });
</script>

{#snippet frame(node: CanvasNode, content: Snippet)}
  {@const at = place(node)}
  {@const color = canvasColor(node.color)}
  <div
    class="node {node.type}"
    class:colored={color !== null}
    data-node={node.id}
    style:left={at.left}
    style:top={at.top}
    style:width={at.width}
    style:height={at.height}
    style:--node-color={color}
  >
    {@render content()}
  </div>
{/snippet}

<h1>{data?.title ?? path.replace(/^.*\//, "").replace(/\.canvas$/i, "")}</h1>
{#if error}
  <p class="error">{error}</p>
{:else if !data}
  <p class="muted">{t("app.loading")}</p>
{:else}
  {#if data.nodes.length === 0}
    <p class="muted">{t("canvas.empty")}</p>
  {/if}
  <PanZoom
    {box}
    label={t("canvas.label", { title: data.title })}
    counts={t("canvas.counts", { nodes: data.nodes.length, edges: data.edges.length })}
    keys={t("canvas.keys")}
  >
    {#each groups as node (node.id)}
      {#if node.type === "group"}
        {#snippet group()}
          {#if node.label}
            <span class="group-label">{node.label}</span>
          {/if}
          {#if node.background_href}
            <div
              class="background {node.background_style ?? 'cover'}"
              style:background-image={`url("${node.background_href}")`}
            ></div>
          {/if}
        {/snippet}
        {@render frame(node, group)}
      {/if}
    {/each}
    {#if box}
      <svg
        class="edges"
        aria-hidden="true"
        style:left={`${box.x}px`}
        style:top={`${box.y}px`}
        width={box.width}
        height={box.height}
        viewBox={`${box.x} ${box.y} ${box.width} ${box.height}`}
      >
        {#each edges as { edge, shape, color } (edge.id)}
          <g class="edge" data-edge={edge.id} style:--edge-color={color}>
            <path d={shape.path} />
            {#if shape.fromArrow}<polygon points={shape.fromArrow} />{/if}
            {#if shape.toArrow}<polygon points={shape.toArrow} />{/if}
          </g>
        {/each}
      </svg>
    {/if}
    {#each edges as { edge, shape, color } (edge.id)}
      {#if edge.label}
        <span
          class="edge-label"
          style:left={`${shape.middle.x}px`}
          style:top={`${shape.middle.y}px`}
          style:--edge-color={color}>{edge.label}</span
        >
      {/if}
    {/each}
    {#each cards as node (node.id)}
      {#snippet card()}
        {#if node.type === "text"}
          <div class="body prose markdown-rendered" {@attach rendered(node.html)}></div>
        {:else if node.type === "file"}
          {@const ref = node.ref}
          {#if ref.status === "note"}
            <a class="file-title" href={ref.href}>{ref.title}{ref.heading ? ` › ${ref.heading}` : ""}</a>
            <div class="body prose markdown-rendered" {@attach rendered(ref.html)}></div>
          {:else if ref.status === "file" && ref.image}
            <a class="file-title" href={ref.href}>{ref.title}</a>
            <img class="image" src={ref.href} alt={ref.title} draggable="false" />
          {:else if ref.status === "file" || ref.status === "canvas" || ref.status === "drawing"}
            <a class="file-title" href={ref.href}>{ref.title}</a>
            <p class="muted path">{ref.path}</p>
          {:else}
            <p class="file-title unavailable">{t("canvas.unavailable")}</p>
            <p class="muted">{t("canvas.unavailableText", { file: node.file })}</p>
          {/if}
        {:else if node.type === "link"}
          {@const site = linkSite(node.url)}
          <div class="link">
            <span class="favicon" aria-hidden="true">{site.initial}</span>
            {#if safeUrl(node.url)}
              <a href={node.url} target="_blank" rel="noopener noreferrer external" title={t("canvas.external", { host: site.host })}>{site.host}</a>
            {:else}
              <span>{site.host}</span>
            {/if}
          </div>
          <p class="muted url">{node.url}</p>
        {/if}
      {/snippet}
      {@render frame(node, card)}
    {/each}
  </PanZoom>
{/if}

<style>
  .node {
    --node-color: var(--line-strong);
    position: absolute;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
    border: 2px solid var(--node-color);
    border-radius: var(--radius);
    background: var(--card);
    box-shadow: var(--shadow);
    overflow: hidden;
    cursor: default;
    user-select: text;
  }
  .node.colored {
    background: color-mix(in srgb, var(--node-color) 10%, var(--card));
  }
  .node.group {
    background: color-mix(in srgb, var(--node-color) 6%, transparent);
    box-shadow: none;
    overflow: visible;
    cursor: inherit;
    user-select: none;
  }
  .group-label {
    position: absolute;
    bottom: 100%;
    left: -2px;
    margin-bottom: 6px;
    padding: 2px 10px;
    border-radius: 6px;
    background: color-mix(in srgb, var(--node-color) 22%, var(--card));
    color: var(--fg);
    font-weight: 600;
    white-space: nowrap;
  }
  .background {
    position: absolute;
    inset: 0;
    border-radius: inherit;
    background-position: center;
    background-repeat: no-repeat;
    opacity: 0.85;
    z-index: -1;
  }
  .background.cover {
    background-size: cover;
  }
  .background.ratio {
    background-size: contain;
  }
  .background.repeat {
    background-repeat: repeat;
    background-size: auto;
  }
  .body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 10px 14px;
    font-size: 0.95rem;
  }
  .body > :global(:first-child) {
    margin-top: 0;
  }
  .file-title {
    flex: none;
    padding: 8px 14px 6px;
    border-bottom: 1px solid var(--line);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .file .body {
    padding-top: 6px;
  }
  .unavailable {
    color: var(--muted);
    margin: 0;
  }
  .node > p.muted {
    margin: 0;
    padding: 6px 14px;
    overflow-wrap: anywhere;
  }
  .node > p.url {
    padding-top: 0;
    font-size: 0.8rem;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .image {
    flex: 1;
    min-height: 0;
    width: 100%;
    object-fit: contain;
  }
  .link {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 14px 4px;
    font-weight: 600;
    min-width: 0;
  }
  .link a,
  .link span:last-child {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .favicon {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    border-radius: 5px;
    background: var(--accent);
    color: var(--accent-fg);
    font-size: 0.75rem;
    font-weight: 700;
  }
  .edges {
    position: absolute;
    overflow: visible;
    pointer-events: none;
  }
  .edge {
    --edge-color: var(--muted);
  }
  .edge path {
    fill: none;
    stroke: var(--edge-color);
    stroke-width: 2.5;
  }
  .edge polygon {
    fill: var(--edge-color);
  }
  .edge-label {
    --edge-color: var(--muted);
    position: absolute;
    transform: translate(-50%, -50%);
    padding: 2px 8px;
    border: 1px solid var(--edge-color);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
    font-size: 0.85rem;
    white-space: nowrap;
    pointer-events: none;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
</style>
