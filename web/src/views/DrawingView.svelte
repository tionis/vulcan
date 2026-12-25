<script lang="ts">
  // An Excalidraw drawing drawn read-only (roadmap 18.8.3) as plain SVG on
  // the canvas view's pan and zoom surface: shapes, lines and arrows,
  // freehand strokes, text, frames and images in the drawing's order, with
  // clean strokes in place of the hand-drawn look (lib/excalidraw.ts).
  // Element links are app links laid over their elements; images come from
  // readable vault files or the drawing's own image data. Nothing is
  // loaded from other origins.
  import PanZoom from "../components/PanZoom.svelte";
  import { ApiError, api, type DrawingData, type DrawingElement, type DrawingLink } from "../lib/api";
  import { safeUrl } from "../lib/canvas";
  import {
    LINEAR,
    PATTERN_FILLS,
    absolutePoints,
    arrowhead,
    center,
    closed,
    cornerRadius,
    dashArray,
    diamondPath,
    drawingBounds,
    drawingColor,
    elementBounds,
    fontStack,
    linePath,
    textLines,
  } from "../lib/excalidraw";
  import { vault } from "../lib/store.svelte";
  import { t } from "../lib/strings";

  let { vaultId, path }: { vaultId: string; path: string } = $props();

  let data = $state<DrawingData | null>(null);
  let error = $state<string | null>(null);

  $effect(() => {
    void vault.changes; // the drawing follows edits
    const [id, site, shown] = [vaultId, vault.site.name, path];
    api.drawing(id, site, shown).then(
      (loaded) => {
        if (id !== vaultId || shown !== path) return;
        data = loaded;
        error = null;
      },
      (caught: unknown) => {
        if (id !== vaultId || shown !== path) return;
        error =
          caught instanceof ApiError && caught.status === 404
            ? t("drawing.notFound", { path: shown })
            : caught instanceof Error
              ? caught.message
              : String(caught);
      },
    );
  });

  const elements = $derived(data?.elements ?? []);
  const box = $derived(drawingBounds(elements));
  const background = $derived(drawingColor(data?.background) ?? "#ffffff");
  /** The page's own address: fill patterns are referenced by it, since the `<base>` points elsewhere. */
  const page = $derived(`${location.pathname}${location.search}`);

  const DEFAULT_STROKE = "#1e1e1e";

  /** How an element is painted. */
  function paint(element: DrawingElement, index: number) {
    const stroke = drawingColor(element.stroke_color ?? DEFAULT_STROKE);
    const width = Math.max(0, element.stroke_width ?? 2);
    const color = drawingColor(element.background_color);
    const hatch = PATTERN_FILLS[element.fill_style ?? ""];
    const pattern = color !== null && hatch ? `drawing-fill-${index}` : null;
    return {
      stroke: stroke ?? "none",
      width,
      dash: dashArray(element.stroke_style, width),
      fill: color === null ? "none" : pattern ? `url(${page}#${pattern})` : color,
      pattern: pattern === null ? null : { id: pattern, color: color!, ...hatch!, gap: Math.max(4, width * 4) },
      opacity: Math.min(100, Math.max(0, element.opacity ?? 100)) / 100,
      transform: element.angle
        ? `rotate(${(element.angle * 180) / Math.PI} ${center(element).x} ${center(element).y})`
        : null,
    };
  }

  const painted = $derived(elements.map((element, index) => ({ element, index, paint: paint(element, index) })));
  const patterns = $derived(painted.flatMap(({ paint }) => (paint.pattern ? [paint.pattern] : [])));

  /** A linear element's line and arrowheads. */
  function line(element: DrawingElement) {
    const points = absolutePoints(element);
    const width = element.stroke_width ?? 2;
    const freehand = element.type === "freedraw";
    return {
      d: linePath(points, freehand || Boolean(element.roundness)),
      closed: !freehand && closed(points),
      start: element.type === "arrow" || element.type === "line" ? arrowhead(points, element.start_arrowhead, false, width) : null,
      end: element.type === "arrow" || element.type === "line" ? arrowhead(points, element.end_arrowhead, true, width) : null,
    };
  }

  /** What a link is called, or `null` when the reader cannot follow it. */
  function linkLabel(link: DrawingLink): string | null {
    switch (link.status) {
      case "note":
        return t("drawing.open", { title: link.heading ? `${link.title} › ${link.heading}` : link.title });
      case "file":
      case "canvas":
      case "drawing":
        return t("drawing.open", { title: link.title });
      case "external":
        return safeUrl(link.url) ? t("drawing.external", { url: link.url }) : null;
      default:
        return null;
    }
  }

  /** The elements that link, with where their link sits. */
  const links = $derived(
    elements.flatMap((element) => {
      if (!element.link) return [];
      const linear = LINEAR.has(element.type);
      const at = linear ? elementBounds(element) : element;
      return [
        {
          element,
          link: element.link,
          label: linkLabel(element.link),
          at: { x: at.x, y: at.y, width: Math.max(at.width, 8), height: Math.max(at.height, 8) },
          angle: linear ? 0 : (element.angle ?? 0),
        },
      ];
    }),
  );

  const isShape = (type: string): boolean => ["rectangle", "embeddable", "iframe"].includes(type);
</script>

<h1>{data?.title ?? path.replace(/^.*\//, "").replace(/(\.excalidraw)?(\.md)?$/i, "")}</h1>
{#if error}
  <p class="error">{error}</p>
{:else if !data}
  <p class="muted">{t("app.loading")}</p>
{:else}
  {#if elements.length === 0}
    <p class="muted">{t("drawing.empty")}</p>
  {/if}
  <PanZoom
    {box}
    {background}
    label={t("drawing.label", { title: data.title })}
    counts={t("drawing.counts", { count: elements.length })}
    keys={t("drawing.keys")}
  >
    {#if box}
      <svg
        class="drawing"
        aria-hidden="true"
        style:left={`${box.x}px`}
        style:top={`${box.y}px`}
        width={box.width}
        height={box.height}
        viewBox={`${box.x} ${box.y} ${box.width} ${box.height}`}
      >
        <defs>
          {#each patterns as pattern (pattern.id)}
            <pattern
              id={pattern.id}
              patternUnits="userSpaceOnUse"
              width={pattern.gap}
              height={pattern.gap}
              patternTransform={`rotate(${pattern.angle})`}
            >
              <line x1="0" y1="0" x2="0" y2={pattern.gap} stroke={pattern.color} stroke-width="1.5" />
              {#if pattern.cross}
                <line x1="0" y1="0" x2={pattern.gap} y2="0" stroke={pattern.color} stroke-width="1.5" />
              {/if}
            </pattern>
          {/each}
        </defs>
        {#each painted as { element, index, paint } (index)}
          <g
            data-element={element.id}
            data-type={element.type}
            opacity={paint.opacity === 1 ? null : paint.opacity}
            transform={paint.transform}
            stroke={paint.stroke}
            stroke-width={paint.width}
            stroke-dasharray={paint.dash}
            stroke-linecap="round"
            stroke-linejoin="round"
          >
            {#if isShape(element.type)}
              {@const radius = cornerRadius(element)}
              <rect
                x={element.x}
                y={element.y}
                width={Math.abs(element.width)}
                height={Math.abs(element.height)}
                rx={radius || null}
                fill={paint.fill}
              />
            {:else if element.type === "ellipse"}
              <ellipse
                cx={center(element).x}
                cy={center(element).y}
                rx={Math.abs(element.width) / 2}
                ry={Math.abs(element.height) / 2}
                fill={paint.fill}
              />
            {:else if element.type === "diamond"}
              <path d={diamondPath(element)} fill={paint.fill} />
            {:else if LINEAR.has(element.type)}
              {@const shape = line(element)}
              <path
                d={shape.d}
                fill={shape.closed ? paint.fill : "none"}
                stroke-width={element.type === "freedraw" ? paint.width * 2 : null}
              />
              {#each [shape.start, shape.end] as head, at (at)}
                {#if head}
                  <path class="head" d={head.path} fill={head.filled ? paint.stroke : "none"} stroke-dasharray="none" />
                {/if}
              {/each}
            {:else if element.type === "text"}
              {@const text = textLines(element)}
              <text
                class="text"
                stroke="none"
                fill={paint.stroke}
                font-size={text.size}
                font-family={fontStack(element.font_family)}
                text-anchor={text.anchor}
                dominant-baseline="central"
              >
                {#each text.lines as each, at (at)}
                  <tspan x={each.x} y={each.y}>{each.text}</tspan>
                {/each}
              </text>
            {:else if element.type === "image"}
              {#if element.image && element.image.status !== "unavailable"}
                {@const [sx, sy] = element.scale ?? [1, 1]}
                <image
                  href={element.image.href}
                  x={element.x}
                  y={element.y}
                  width={Math.abs(element.width)}
                  height={Math.abs(element.height)}
                  preserveAspectRatio="none"
                  transform={sx < 0 || sy < 0
                    ? `translate(${center(element).x} ${center(element).y}) scale(${sx < 0 ? -1 : 1} ${sy < 0 ? -1 : 1}) translate(${-center(element).x} ${-center(element).y})`
                    : null}
                />
              {:else}
                <rect
                  class="missing"
                  x={element.x}
                  y={element.y}
                  width={Math.abs(element.width)}
                  height={Math.abs(element.height)}
                  fill="none"
                  stroke-dasharray="6 6"
                />
                <text
                  class="missing-text"
                  stroke="none"
                  x={center(element).x}
                  y={center(element).y}
                  text-anchor="middle"
                  dominant-baseline="central">{t("drawing.unavailable")}</text
                >
              {/if}
            {:else if element.type === "frame" || element.type === "magicframe"}
              <rect
                class="frame"
                x={element.x}
                y={element.y}
                width={Math.abs(element.width)}
                height={Math.abs(element.height)}
                rx="8"
                fill="none"
                stroke-dasharray="none"
              />
              {#if element.name}
                <text class="frame-name" stroke="none" x={element.x} y={element.y - 8}>{element.name}</text>
              {/if}
            {/if}
          </g>
        {/each}
      </svg>
    {/if}
    {#each links as { element, link, label, at, angle } (element.id)}
      {#if label && link.status === "external"}
        <a
          class="link"
          data-link={element.id}
          href={link.url}
          target="_blank"
          rel="noopener noreferrer external"
          aria-label={label}
          title={label}
          style:left={`${at.x}px`}
          style:top={`${at.y}px`}
          style:width={`${at.width}px`}
          style:height={`${at.height}px`}
          style:transform={angle ? `rotate(${angle}rad)` : null}
          draggable="false"><span class="badge" aria-hidden="true">↗</span></a
        >
      {:else if label && "href" in link}
        <a
          class="link"
          data-link={element.id}
          href={link.href}
          aria-label={label}
          title={label}
          style:left={`${at.x}px`}
          style:top={`${at.y}px`}
          style:width={`${at.width}px`}
          style:height={`${at.height}px`}
          style:transform={angle ? `rotate(${angle}rad)` : null}
          draggable="false"><span class="badge" aria-hidden="true">↗</span></a
        >
      {:else}
        <span
          class="link unavailable"
          data-link={element.id}
          title={t("drawing.unavailable")}
          style:left={`${at.x}px`}
          style:top={`${at.y}px`}
          style:width={`${at.width}px`}
          style:height={`${at.height}px`}
          style:transform={angle ? `rotate(${angle}rad)` : null}><span class="badge" aria-hidden="true">⊘</span></span
        >
      {/if}
    {/each}
  </PanZoom>
{/if}

<style>
  .drawing {
    position: absolute;
    overflow: visible;
    pointer-events: none;
  }
  .text {
    white-space: pre;
  }
  .missing {
    stroke: #868e96;
  }
  .missing-text {
    fill: #868e96;
    font: 14px system-ui, sans-serif;
  }
  .frame {
    stroke: #bbb;
    stroke-width: 1;
  }
  .frame-name {
    fill: #868e96;
    font: 14px system-ui, sans-serif;
  }
  .link {
    position: absolute;
    box-sizing: border-box;
    transform-origin: center;
    border-radius: 4px;
  }
  .link:hover,
  .link:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: 2px;
  }
  .badge {
    position: absolute;
    top: -10px;
    right: -10px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    border-radius: 50%;
    background: var(--accent);
    color: var(--accent-fg);
    font-size: 12px;
    line-height: 1;
    box-shadow: var(--shadow);
  }
  .unavailable .badge {
    background: var(--bg-raised);
    color: var(--muted);
    border: 1px solid var(--line);
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--danger);
  }
</style>
