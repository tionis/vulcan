<script lang="ts">
  // A link graph on a canvas: a force layout that settles in a few hundred
  // frames, pan by dragging, zoom with the wheel, hover to see a note's
  // name and links, click to open it.
  import { untrack } from "svelte";
  import {
    bounds,
    createLayout,
    MIN_ALPHA,
    neighbours,
    nodeAt,
    nodeRadius,
    tick,
    type GraphData,
    type Layout,
    type LayoutNode,
  } from "../lib/graph";

  let {
    data,
    current = null,
    height = 480,
    labels = true,
    onopen,
  }: {
    data: GraphData;
    /** The note to mark, such as the one a local graph is drawn around. */
    current?: string | null;
    height?: number;
    /** Whether to name every node once zoomed in far enough. */
    labels?: boolean;
    onopen: (path: string) => void;
  } = $props();

  let canvas = $state<HTMLCanvasElement | null>(null);
  let width = $state(0);
  let layout: Layout | null = null;
  // Graph units to CSS pixels: screen = graph * scale + offset.
  let view = { scale: 1, x: 0, y: 0 };
  /** Until someone pans or zooms, the view follows the layout. */
  let fitting = true;
  let hovered = $state<LayoutNode | null>(null);
  let frame = 0;

  $effect(() => {
    const next = data;
    untrack(() => {
      layout = createLayout(next, layout ?? undefined);
      fitting = true;
      hovered = null;
      run();
    });
  });

  $effect(() => {
    void width;
    void current;
    void hovered;
    untrack(draw);
  });

  $effect(() => () => cancelAnimationFrame(frame));

  // Not passive: the wheel zooms the graph instead of scrolling the page.
  $effect(() => {
    const element = canvas;
    if (!element) return;
    element.addEventListener("wheel", wheel, { passive: false });
    return () => element.removeEventListener("wheel", wheel);
  });

  function run(): void {
    cancelAnimationFrame(frame);
    const step = () => {
      if (!layout) return;
      for (let i = 0; i < 3 && layout.alpha >= MIN_ALPHA; i += 1) tick(layout);
      if (fitting) fit();
      draw();
      if (layout.alpha >= MIN_ALPHA) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
  }

  function fit(): void {
    const box = layout && bounds(layout);
    if (!box || width === 0) return;
    const pad = 24;
    const spanX = Math.max(box.maxX - box.minX, 1);
    const spanY = Math.max(box.maxY - box.minY, 1);
    const scale = Math.min((width - 2 * pad) / spanX, (height - 2 * pad) / spanY, 2.5);
    view = {
      scale,
      x: width / 2 - ((box.minX + box.maxX) / 2) * scale,
      y: height / 2 - ((box.minY + box.maxY) / 2) * scale,
    };
  }

  const css = (name: string): string =>
    getComputedStyle(canvas ?? document.documentElement).getPropertyValue(name).trim() || "#888";

  function draw(): void {
    const context = canvas?.getContext("2d");
    if (!canvas || !context || !layout) return;
    const ratio = window.devicePixelRatio || 1;
    if (canvas.width !== Math.round(width * ratio)) canvas.width = Math.round(width * ratio);
    if (canvas.height !== Math.round(height * ratio)) canvas.height = Math.round(height * ratio);
    context.setTransform(ratio, 0, 0, ratio, 0, 0);
    context.clearRect(0, 0, width, height);
    const line = css("--line");
    const fg = css("--fg");
    const muted = css("--muted");
    const accent = css("--accent");
    const focus = hovered?.node.id ?? null;
    const near = focus ? neighbours(data, focus) : new Set<string>();
    const lit = (id: string) => focus === null || id === focus || near.has(id);
    const screen = (each: LayoutNode): [number, number] => [
      each.x * view.scale + view.x,
      each.y * view.scale + view.y,
    ];

    context.lineWidth = 1;
    for (const [a, b] of layout.links) {
      const active = focus !== null && (a.node.id === focus || b.node.id === focus);
      context.strokeStyle = active ? accent : line;
      context.globalAlpha = focus === null || active ? 1 : 0.35;
      const [ax, ay] = screen(a);
      const [bx, by] = screen(b);
      context.beginPath();
      context.moveTo(ax, ay);
      context.lineTo(bx, by);
      context.stroke();
    }
    const named = labels && (layout.nodes.length <= 40 || view.scale >= 1.6);
    context.font = "12px system-ui, sans-serif";
    context.textAlign = "center";
    for (const each of layout.nodes) {
      const [x, y] = screen(each);
      if (x < -20 || y < -20 || x > width + 20 || y > height + 20) continue;
      const id = each.node.id;
      const radius = nodeRadius(each.degree) * Math.min(1.4, Math.max(0.7, view.scale));
      context.globalAlpha = lit(id) ? 1 : 0.3;
      context.fillStyle = id === current || id === focus ? accent : muted;
      context.beginPath();
      context.arc(x, y, radius, 0, Math.PI * 2);
      context.fill();
      if (id === focus || id === current || (named && lit(id)) || (focus !== null && near.has(id))) {
        context.fillStyle = fg;
        context.fillText(each.node.title, x, y + radius + 12);
      }
    }
    context.globalAlpha = 1;
  }

  /** The graph point under a pointer event. */
  function point(event: MouseEvent): [number, number] {
    const rect = canvas!.getBoundingClientRect();
    return [
      (event.clientX - rect.left - view.x) / view.scale,
      (event.clientY - rect.top - view.y) / view.scale,
    ];
  }

  const under = (event: MouseEvent): LayoutNode | null =>
    layout ? nodeAt(layout, ...point(event), 10 / view.scale) : null;

  let drag: { x: number; y: number; moved: boolean } | null = null;

  function down(event: PointerEvent): void {
    drag = { x: event.clientX, y: event.clientY, moved: false };
    canvas?.setPointerCapture(event.pointerId);
  }

  function move(event: PointerEvent): void {
    if (drag) {
      const dx = event.clientX - drag.x;
      const dy = event.clientY - drag.y;
      if (drag.moved || Math.abs(dx) + Math.abs(dy) > 3) {
        drag = { x: event.clientX, y: event.clientY, moved: true };
        view = { ...view, x: view.x + dx, y: view.y + dy };
        fitting = false;
        draw();
      }
      return;
    }
    const found = under(event);
    if (found !== hovered) hovered = found;
  }

  function up(event: PointerEvent): void {
    const moved = drag?.moved ?? false;
    drag = null;
    if (moved) return;
    const found = under(event);
    if (found) onopen(found.node.path);
  }

  function wheel(event: WheelEvent): void {
    event.preventDefault();
    const rect = canvas!.getBoundingClientRect();
    const mx = event.clientX - rect.left;
    const my = event.clientY - rect.top;
    const factor = Math.exp(-event.deltaY * 0.0015);
    const scale = Math.min(8, Math.max(0.05, view.scale * factor));
    const applied = scale / view.scale;
    view = { scale, x: mx - (mx - view.x) * applied, y: my - (my - view.y) * applied };
    fitting = false;
    draw();
  }

  function keys(event: KeyboardEvent): void {
    if (event.key === "0") {
      fitting = true;
      fit();
      draw();
    }
  }
</script>

<div class="graph" bind:clientWidth={width} style:height="{height}px">
  <canvas
    bind:this={canvas}
    style:width="{width}px"
    style:height="{height}px"
    style:cursor={hovered ? "pointer" : "grab"}
    tabindex="0"
    aria-label="Link graph: {data.nodes.length} notes. Drag to pan, scroll to zoom, 0 to fit."
    onpointerdown={down}
    onpointermove={move}
    onpointerup={up}
    onpointerleave={() => (hovered = null)}
    onkeydown={keys}
  ></canvas>
  {#if hovered}
    <p class="hint">{hovered.node.path}</p>
  {/if}
</div>

<style>
  .graph {
    position: relative;
    width: 100%;
    overflow: hidden;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--card);
  }
  canvas {
    display: block;
    touch-action: none;
  }
  .hint {
    position: absolute;
    left: 8px;
    bottom: 4px;
    margin: 0;
    font-size: 0.75rem;
    color: var(--muted);
    pointer-events: none;
  }
</style>
