<script lang="ts">
  // The surface the canvas and drawing views draw on (roadmap 18.5,
  // 18.8.3): content placed in its own units on a world the reader pans by
  // dragging and zooms with Ctrl and the wheel (a trackpad pinch), the
  // buttons or the keyboard. It is fitted to `box` once; later reloads keep
  // the reader's view.
  import { untrack, type Snippet } from "svelte";
  import { fit, zoomAt, type Rect, type View } from "../lib/canvas";
  import { t } from "../lib/strings";

  let {
    box,
    label,
    counts,
    keys,
    background = null,
    children,
  }: {
    /** What to fit: the content's bounds, `null` when there is none. */
    box: Rect | null;
    /** The surface's accessible name. */
    label: string;
    /** What the controls say about the content. */
    counts: string;
    /** How to pan and zoom, below the surface. */
    keys: string;
    /** The surface's colour, when the content brings its own. */
    background?: string | null;
    children: Snippet;
  } = $props();

  let view = $state<View>({ scale: 1, x: 0, y: 0 });
  let viewport = $state<HTMLDivElement | null>(null);
  let size = $state({ width: 0, height: 0 });
  /** Whether the view was fitted once; later reloads keep the reader's view. */
  let fitted = false;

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

  // Fitted once the content and the viewport are both known.
  $effect(() => {
    if (size.width === 0) return;
    void box;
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
  // except over content that scrolls.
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

  /** Whether the wheel is over a card's body (`.body`) that can scroll that way. */
  function scrollsInside(event: WheelEvent): boolean {
    const body = (event.target as Element | null)?.closest?.(".body");
    if (!(body instanceof HTMLElement)) return false;
    return event.deltaY < 0 ? body.scrollTop > 0 : body.scrollTop + body.clientHeight < body.scrollHeight - 1;
  }

  // A drag pans once it moves a few pixels, so a click on a link still
  // follows it.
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
</script>

<div class="controls">
  <span class="muted">{counts}</span>
  <span class="buttons">
    <button type="button" onclick={() => zoom(0.8)} aria-label={t("canvas.zoomOut")} title={t("canvas.zoomOut")}>−</button>
    <output class="zoom" aria-live="off">{Math.round(view.scale * 100)}%</output>
    <button type="button" onclick={() => zoom(1.25)} aria-label={t("canvas.zoomIn")} title={t("canvas.zoomIn")}>+</button>
    <button type="button" onclick={fitView}>{t("canvas.fit")}</button>
  </span>
</div>
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
  class="viewport"
  class:painted={background !== null}
  role="region"
  aria-label={label}
  aria-describedby="surface-keys"
  tabindex="0"
  style:background-color={background}
  bind:this={viewport}
  onpointerdown={down}
  onpointermove={move}
  onpointerup={up}
  onpointercancel={up}
  onkeydown={keydown}
>
  <div class="world" style:transform={`translate(${view.x}px, ${view.y}px) scale(${view.scale})`}>
    {@render children()}
  </div>
</div>
<p class="muted hint" id="surface-keys">{keys}</p>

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
  .viewport.painted {
    background-image: none;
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
  .hint {
    margin-top: 6px;
    font-size: 0.85rem;
  }
  .muted {
    color: var(--muted);
  }
</style>
