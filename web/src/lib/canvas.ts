// The canvas view's geometry (roadmap 18.5): the bounds of a JSON Canvas,
// where edges attach and how they curve, the pan and zoom transform, and
// node colours as theme colours.

export type Side = "top" | "right" | "bottom" | "left";

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface Point {
  x: number;
  y: number;
}

/** Canvas units to CSS pixels: screen = canvas * scale + (x, y). */
export interface View {
  scale: number;
  x: number;
  y: number;
}

export const MIN_SCALE = 0.1;
export const MAX_SCALE = 4;

const clampScale = (scale: number): number => Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale));

/** The smallest rectangle holding every node; `null` for an empty canvas. */
export function bounds(rects: readonly Rect[]): Rect | null {
  if (rects.length === 0) return null;
  let [minX, minY, maxX, maxY] = [Infinity, Infinity, -Infinity, -Infinity];
  for (const rect of rects) {
    minX = Math.min(minX, rect.x);
    minY = Math.min(minY, rect.y);
    maxX = Math.max(maxX, rect.x + rect.width);
    maxY = Math.max(maxY, rect.y + rect.height);
  }
  return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
}

/** The view that shows all of `box` in a `width` × `height` viewport, no larger than life. */
export function fit(box: Rect | null, width: number, height: number, pad = 32): View {
  if (box === null) return { scale: 1, x: width / 2, y: height / 2 };
  const scale = clampScale(
    Math.min(
      1,
      (width - 2 * pad) / Math.max(box.width, 1),
      (height - 2 * pad) / Math.max(box.height, 1),
    ),
  );
  return {
    scale,
    x: width / 2 - (box.x + box.width / 2) * scale,
    y: height / 2 - (box.y + box.height / 2) * scale,
  };
}

/** `view` zoomed by `factor`, keeping the viewport point (`px`, `py`) where it is. */
export function zoomAt(view: View, factor: number, px: number, py: number): View {
  const scale = clampScale(view.scale * factor);
  const applied = scale / view.scale;
  return { scale, x: px - (px - view.x) * applied, y: py - (py - view.y) * applied };
}

/** The middle of a node's side, where an edge attaches. */
export function anchor(rect: Rect, side: Side): Point {
  switch (side) {
    case "top":
      return { x: rect.x + rect.width / 2, y: rect.y };
    case "right":
      return { x: rect.x + rect.width, y: rect.y + rect.height / 2 };
    case "bottom":
      return { x: rect.x + rect.width / 2, y: rect.y + rect.height };
    case "left":
      return { x: rect.x, y: rect.y + rect.height / 2 };
  }
}

/** The outward direction of a side. */
export function normal(side: Side): Point {
  switch (side) {
    case "top":
      return { x: 0, y: -1 };
    case "right":
      return { x: 1, y: 0 };
    case "bottom":
      return { x: 0, y: 1 };
    case "left":
      return { x: -1, y: 0 };
  }
}

/**
 * The sides an edge joins when the canvas names none: those facing each
 * other along the axis the nodes are further apart on.
 */
export function facingSides(from: Rect, to: Rect): [Side, Side] {
  const dx = to.x + to.width / 2 - (from.x + from.width / 2);
  const dy = to.y + to.height / 2 - (from.y + from.height / 2);
  if (Math.abs(dx) >= Math.abs(dy)) return dx >= 0 ? ["right", "left"] : ["left", "right"];
  return dy >= 0 ? ["bottom", "top"] : ["top", "bottom"];
}

export interface EdgeShape {
  /** An SVG path: a cubic curve leaving and entering along the sides' normals. */
  path: string;
  start: Point;
  end: Point;
  /** The curve's midpoint, for its label. */
  middle: Point;
  /** Arrowheads as SVG polygon points, at the ends that have one. */
  fromArrow: string | null;
  toArrow: string | null;
}

const ARROW_LENGTH = 12;
const ARROW_HALF_WIDTH = 6;

/** An arrowhead whose tip touches `tip`, pointing into the node through `side`. */
function arrowhead(tip: Point, side: Side): string {
  const out = normal(side);
  const base = { x: tip.x + out.x * ARROW_LENGTH, y: tip.y + out.y * ARROW_LENGTH };
  const across = { x: -out.y * ARROW_HALF_WIDTH, y: out.x * ARROW_HALF_WIDTH };
  return [tip, { x: base.x + across.x, y: base.y + across.y }, { x: base.x - across.x, y: base.y - across.y }]
    .map((point) => `${round(point.x)},${round(point.y)}`)
    .join(" ");
}

const round = (value: number): number => Math.round(value * 100) / 100;

/** How an edge between `from` and `to` is drawn. */
export function edgeShape(
  from: Rect,
  to: Rect,
  sides: { fromSide?: Side | null; toSide?: Side | null; fromArrow: boolean; toArrow: boolean },
): EdgeShape {
  const [autoFrom, autoTo] = facingSides(from, to);
  const fromSide = sides.fromSide ?? autoFrom;
  const toSide = sides.toSide ?? autoTo;
  const start = anchor(from, fromSide);
  const end = anchor(to, toSide);
  const reach = Math.min(160, Math.max(40, Math.hypot(end.x - start.x, end.y - start.y) / 2));
  const [outFrom, outTo] = [normal(fromSide), normal(toSide)];
  const c1 = { x: start.x + outFrom.x * reach, y: start.y + outFrom.y * reach };
  const c2 = { x: end.x + outTo.x * reach, y: end.y + outTo.y * reach };
  // The cubic's point at t = 1/2.
  const middle = {
    x: (start.x + 3 * c1.x + 3 * c2.x + end.x) / 8,
    y: (start.y + 3 * c1.y + 3 * c2.y + end.y) / 8,
  };
  const p = (point: Point): string => `${round(point.x)} ${round(point.y)}`;
  return {
    path: `M ${p(start)} C ${p(c1)}, ${p(c2)}, ${p(end)}`,
    start,
    end,
    middle,
    fromArrow: sides.fromArrow ? arrowhead(start, fromSide) : null,
    toArrow: sides.toArrow ? arrowhead(end, toSide) : null,
  };
}

/**
 * A node's or edge's colour as CSS: a preset `1`–`6` is the theme's shade
 * of it (`--canvas-color-N` in app.css), a hex colour is itself; `null`
 * for none or anything else.
 */
export function canvasColor(color: string | null | undefined): string | null {
  if (color == null) return null;
  if (/^[1-6]$/.test(color)) return `var(--canvas-color-${color})`;
  if (/^#([0-9a-f]{3}|[0-9a-f]{6})$/i.test(color)) return color;
  return null;
}

/**
 * What a link node shows for its site: the host and its initial. The app
 * loads nothing from other origins (its CSP allows images only from
 * itself), so the initial stands in for the site's favicon.
 */
export function linkSite(url: string): { host: string; initial: string } {
  try {
    const host = new URL(url).hostname.replace(/^www\./, "");
    return { host, initial: (host[0] ?? "?").toUpperCase() };
  } catch {
    return { host: url, initial: "?" };
  }
}

/** Whether a link node's URL may be followed: web and mail addresses only. */
export function safeUrl(url: string): boolean {
  try {
    return ["http:", "https:", "mailto:"].includes(new URL(url).protocol);
  } catch {
    return false;
  }
}
