<script lang="ts">
  // A JSON Canvas drawn read-only (roadmap 18.5): nodes placed on a
  // surface the reader pans by dragging and zooms with Ctrl and the wheel
  // (a trackpad pinch), the buttons or the keyboard. Groups lie beneath,
  // edges over them as SVG curves, and the other nodes on top in the
  // canvas's order. Text nodes show the server's rendered Markdown, file
  // nodes the note they name (or that it is unavailable), link nodes their
  // site. Nothing is loaded from other origins.
  import { untrack, type Snippet } from "svelte";
  import { ApiError, api, type CanvasData, type CanvasNode } from "../lib/api";
  import {
    bounds,
    canvasColor,
    edgeShape,
    fit,
    linkSite,
    safeUrl,
    zoomAt,
    type Rect,
    type View,
  } from "../lib/canvas";
  import { enhance } from "../lib/enhance";
  import { keepSite } from "../lib/router.svelte";
  import { vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let data = $state<CanvasData | null>(null);
  let error = $state<string | null>(null);
  let view = $state<View>({ scale: 1, x: 0, y: 0 });
  let viewport = $state<HTMLDivElement | null>(null);
  let size = $state({ width: 0, height: 0 });
  /** Whether the view was fitted to the canvas once; later reloads keep the reader's view. */
  let fitted = false;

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

  // The viewport's size, followed as the window changes.
  $effect(() => {
    const element = viewport;
    if (!element) return;
    const measure = () => (size = { width: element.clientWidth, height: element.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  });

  // Fitted once the canvas and the viewport are both known.
  $effect(() => {
    if (data === null || size.width === 0) return;
    untrack(() => {
      if (fitted) return;
      fitted = true;
      view = fit(box, size.width, size.height);
    });
  });

  function fitView(): void {
    view = fit(box, size.width, size.height);
  }

  function zoom(factor: number): void {
    view = zoomAt(view, factor, size.width / 2, size.height / 2);
  }

  // Not passive: Ctrl and the wheel (a pinch) zoom, the wheel alone pans,
  // except over a card whose content scrolls.
  $effect(() => {
    const element = viewport;
    if (!element) return;
    const wheel = (event: WheelEvent): void => {
      if (!event.ctrlKey && !event.metaKey && scrollsInside(event)) return;
      event.preventDefault();
      if (event.ctrlKey || event.metaKey) {
        const rect = element.getBoundingClientRect();
        const factor = Math.exp(-event.deltaY * (event.deltaMode === 1 ? 0.05 : 0.002));
        view = zoomAt(view, factor, event.clientX - rect.left, event.clientY - rect.top);
      } else {
        view = { ...view, x: view.x - event.deltaX, y: view.y - event.deltaY };
      }
    };
    element.addEventListener("wheel", wheel, { passive: false });
    return () => element.removeEventListener("wheel", wheel);
  });

  /** Whether the wheel is over a card's body that can scroll that way. */
  function scrollsInside(event: WheelEvent): boolean {
    const body = (event.target as Element | null)?.closest?.(".body");
    if (!(body instanceof HTMLElement)) return false;
    return event.deltaY < 0 ? body.scrollTop > 0 : body.scrollTop + body.clientHeight < body.scrollHeight - 1;
  }

  // A drag pans once it moves a few pixels, so a click on a link inside a
  // card still follows it.
  let drag: { id: number; x: number; y: number; view: View; moved: boolean } | null = null;

  function down(event: PointerEvent): void {
    if (event.button !== 0) return;
    drag = { id: event.pointerId, x: event.clientX, y: event.clientY, view, moved: false };
  }

  function move(event: PointerEvent): void {
    if (!drag || drag.id !== event.pointerId) return;
    const [dx, dy] = [event.clientX - drag.x, event.clientY - drag.y];
    if (!drag.moved && Math.hypot(dx, dy) < 4) return;
    if (!drag.moved) {
      drag.moved = true;
      viewport?.setPointerCapture(event.pointerId);
    }
    view = { ...drag.view, x: drag.view.x + dx, y: drag.view.y + dy };
  }

  function up(event: PointerEvent): void {
    if (drag?.id !== event.pointerId) return;
    if (drag.moved) viewport?.releasePointerCapture(event.pointerId);
    drag = null;
  }

  function keydown(event: KeyboardEvent): void {
    if (event.target !== viewport || event.altKey || event.ctrlKey || event.metaKey) return;
    const step = 60;
    switch (event.key) {
      case "ArrowLeft":
        view = { ...view, x: view.x + step };
        break;
      case "ArrowRight":
        view = { ...view, x: view.x - step };
        break;
      case "ArrowUp":
        view = { ...view, y: view.y + step };
        break;
      case "ArrowDown":
        view = { ...view, y: view.y - step };
        break;
      case "+":
      case "=":
        zoom(1.25);
        break;
      case "-":
        zoom(0.8);
        break;
      case "0":
        fitView();
        break;
      default:
        return;
    }
    event.preventDefault();
  }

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
  <div class="controls">
    <span class="muted">{t("canvas.counts", { nodes: data.nodes.length, edges: data.edges.length })}</span>
    <span class="buttons">
      <button type="button" onclick={() => zoom(0.8)} aria-label={t("canvas.zoomOut")} title={t("canvas.zoomOut")}>−</button>
      <output class="zoom" aria-live="off">{Math.round(view.scale * 100)}%</output>
      <button type="button" onclick={() => zoom(1.25)} aria-label={t("canvas.zoomIn")} title={t("canvas.zoomIn")}>+</button>
      <button type="button" onclick={fitView}>{t("canvas.fit")}</button>
    </span>
  </div>
  {#if data.nodes.length === 0}
    <p class="muted">{t("canvas.empty")}</p>
  {/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
  <div
    class="viewport"
    role="region"
    aria-label={t("canvas.label", { title: data.title })}
    aria-describedby="canvas-keys"
    tabindex="0"
    bind:this={viewport}
    onpointerdown={down}
    onpointermove={move}
    onpointerup={up}
    onpointercancel={up}
    onkeydown={keydown}
  >
    <div
      class="world"
      style:transform={`translate(${view.x}px, ${view.y}px) scale(${view.scale})`}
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
            {:else if ref.status === "file" || ref.status === "canvas"}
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
    </div>
  </div>
  <p class="muted hint" id="canvas-keys">{t("canvas.keys")}</p>
{/if}

<style>
  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px 16px;
    margin-bottom: 10px;
    font-size: 0.9rem;
  }
  .buttons {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .buttons button {
    min-width: 32px;
    padding: 4px 10px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg-raised);
    color: var(--fg);
    font: inherit;
    cursor: pointer;
  }
  .buttons button:hover {
    background: var(--hover);
  }
  .zoom {
    min-width: 3.5em;
    text-align: center;
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .viewport {
    position: relative;
    height: max(360px, calc(100vh - 240px));
    overflow: hidden;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background-color: var(--bg-sunken);
    background-image: radial-gradient(var(--line-strong) 1px, transparent 1px);
    background-size: 24px 24px;
    cursor: grab;
    touch-action: none;
    user-select: none;
  }
  .viewport:active {
    cursor: grabbing;
  }
  .viewport:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: 2px;
  }
  .world {
    position: absolute;
    left: 0;
    top: 0;
    transform-origin: 0 0;
  }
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
  .hint {
    margin-top: 6px;
    font-size: 0.85rem;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
</style>
