// The drawing view's geometry (roadmap 18.8.3): an Excalidraw drawing's
// elements as plain SVG. Shapes are drawn with clean strokes instead of
// rough.js's hand-drawn jitter, hachure and cross-hatch fills as line
// patterns, freehand strokes as smoothed lines, and text in local font
// stacks in place of Excalidraw's own fonts (docs/specs/web-app.md §2).

import type { DrawingElement } from "./api";
import { bounds, type Point, type Rect } from "./canvas";

/** Elements drawn from their points: `x`, `y` place the first. */
export const LINEAR = new Set(["arrow", "line", "freedraw"]);

const isLinear = (element: DrawingElement): boolean => LINEAR.has(element.type);

/** An element's points in drawing units, for linear elements. */
export function absolutePoints(element: DrawingElement): Point[] {
  return (element.points ?? [])
    .filter((point) => Array.isArray(point) && point.length >= 2 && point.every(Number.isFinite))
    .map(([x, y]) => ({ x: element.x + x, y: element.y + y }));
}

/** The point `point` turned by `angle` radians about `center`. */
export function rotate(point: Point, center: Point, angle: number): Point {
  if (!angle) return point;
  const [cos, sin] = [Math.cos(angle), Math.sin(angle)];
  const [dx, dy] = [point.x - center.x, point.y - center.y];
  return { x: center.x + dx * cos - dy * sin, y: center.y + dx * sin + dy * cos };
}

/** The middle of an element's box, which it is turned about. */
export const center = (element: DrawingElement): Point => ({
  x: element.x + element.width / 2,
  y: element.y + element.height / 2,
});

/** The rectangle an element covers on the drawing, turned as it is. */
export function elementBounds(element: DrawingElement): Rect {
  const points = absolutePoints(element);
  const corners =
    isLinear(element) && points.length > 0
      ? points
      : [
          { x: element.x, y: element.y },
          { x: element.x + element.width, y: element.y },
          { x: element.x + element.width, y: element.y + element.height },
          { x: element.x, y: element.y + element.height },
        ];
  const middle = center(element);
  const turned = corners.map((corner) => rotate(corner, middle, element.angle ?? 0));
  const xs = turned.map((point) => point.x);
  const ys = turned.map((point) => point.y);
  const [minX, minY] = [Math.min(...xs), Math.min(...ys)];
  return { x: minX, y: minY, width: Math.max(...xs) - minX, height: Math.max(...ys) - minY };
}

/** The smallest rectangle holding every element, with room for strokes and frame names. */
export function drawingBounds(elements: readonly DrawingElement[]): Rect | null {
  const box = bounds(elements.map(elementBounds));
  if (box === null) return null;
  const pad = 24;
  return { x: box.x - pad, y: box.y - pad, width: box.width + 2 * pad, height: box.height + 2 * pad };
}

const COLOR = /^(#[0-9a-f]{3,8}|(rgb|rgba|hsl|hsla)\([0-9.,%\s]+\)|[a-z]+)$/i;

/**
 * A colour as written when it is one (hex, `rgb()`, `hsl()` or a named
 * colour), `null` for `transparent` and anything else: nothing a drawing
 * says reaches the page except plain colours.
 */
export function drawingColor(value: string | null | undefined): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (trimmed.toLowerCase() === "transparent" || !COLOR.test(trimmed)) return null;
  return trimmed;
}

/** The stroke's dash pattern for `strokeStyle`. */
export function dashArray(style: string | null | undefined, width: number): string | null {
  if (style === "dashed") return `${8} ${8 + width}`;
  if (style === "dotted") return `${1.5} ${6 + width}`;
  return null;
}

/** Local fonts that stand in for Excalidraw's families (by `fontFamily` number). */
export function fontStack(family: number | null | undefined): string {
  switch (family) {
    case 1: // Virgil
    case 5: // Excalifont
      return '"Comic Sans MS", "Comic Neue", "Segoe Print", "Bradley Hand", cursive';
    case 3: // Cascadia
    case 8: // Comic Shanns
      return 'ui-monospace, "Cascadia Code", Menlo, Consolas, monospace';
    default: // Helvetica, Nunito, Lilita One
      return "system-ui, -apple-system, Helvetica, Arial, sans-serif";
  }
}

export interface TextLine {
  text: string;
  x: number;
  /** The line's middle, for `dominant-baseline: central`. */
  y: number;
}

/** A text element's lines as wrapped in the drawing, with where each sits. */
export function textLines(element: DrawingElement): {
  lines: TextLine[];
  anchor: "start" | "middle" | "end";
  size: number;
} {
  const size = element.font_size ?? 20;
  const height = size * (element.line_height ?? 1.25);
  const align = element.text_align ?? "left";
  const anchor = align === "center" ? "middle" : align === "right" ? "end" : "start";
  const x =
    anchor === "middle" ? element.x + element.width / 2 : anchor === "end" ? element.x + element.width : element.x;
  const lines = (element.text ?? "").split("\n").map((text, index) => ({
    text,
    x,
    y: element.y + index * height + height / 2,
  }));
  return { lines, anchor, size };
}

const round = (value: number): number => Math.round(value * 100) / 100;
const p = (point: Point): string => `${round(point.x)} ${round(point.y)}`;

/** A rectangle's corner radius: Excalidraw's proportional and adaptive rules. */
export function cornerRadius(element: DrawingElement): number {
  const roundness = element.roundness;
  if (!roundness) return 0;
  const side = Math.min(Math.abs(element.width), Math.abs(element.height));
  if (roundness.type === 3) {
    const fixed = roundness.value ?? 32;
    return side <= fixed / 0.25 ? side * 0.25 : fixed;
  }
  return side * 0.25;
}

/** A smooth path through `points` (Catmull-Rom as cubic curves), or straight segments. */
export function linePath(points: readonly Point[], smooth: boolean): string {
  if (points.length === 0) return "";
  if (points.length === 1) return `M ${p(points[0]!)} l 0.01 0`;
  if (!smooth || points.length === 2) return `M ${points.map(p).join(" L ")}`;
  let path = `M ${p(points[0]!)}`;
  for (let index = 0; index < points.length - 1; index++) {
    const [p0, p1, p2, p3] = [
      points[Math.max(0, index - 1)]!,
      points[index]!,
      points[index + 1]!,
      points[Math.min(points.length - 1, index + 2)]!,
    ];
    const c1 = { x: p1.x + (p2.x - p0.x) / 6, y: p1.y + (p2.y - p0.y) / 6 };
    const c2 = { x: p2.x - (p3.x - p1.x) / 6, y: p2.y - (p3.y - p1.y) / 6 };
    path += ` C ${p(c1)}, ${p(c2)}, ${p(p2)}`;
  }
  return path;
}

/** A diamond's outline: the midpoints of its box's sides. */
export function diamondPath(element: DrawingElement): string {
  const { x, y, width, height } = element;
  return `M ${p({ x: x + width / 2, y })} L ${p({ x: x + width, y: y + height / 2 })} L ${p({
    x: x + width / 2,
    y: y + height,
  })} L ${p({ x, y: y + height / 2 })} Z`;
}

/** Whether a line closes on itself, so its background fills it. */
export function closed(points: readonly Point[]): boolean {
  if (points.length < 3) return false;
  const [first, last] = [points[0]!, points[points.length - 1]!];
  return Math.hypot(first.x - last.x, first.y - last.y) < 1;
}

export interface Arrowhead {
  /** The SVG path of the head. */
  path: string;
  /** Whether it is filled with the stroke colour. */
  filled: boolean;
}

/**
 * The arrowhead `kind` at the end of `points` (`end`) or at its start: an
 * open `arrow`, a `triangle`, a `bar`, a `dot` or `circle`, a `diamond`,
 * or their `_outline` forms; `null` for none.
 */
export function arrowhead(
  points: readonly Point[],
  kind: string | null | undefined,
  end: boolean,
  strokeWidth: number,
): Arrowhead | null {
  if (!kind || points.length < 2) return null;
  const ordered = end ? points : [...points].reverse();
  const tip = ordered[ordered.length - 1]!;
  // The last point before the tip that is not on it gives the direction.
  let from = ordered[ordered.length - 2]!;
  for (let index = ordered.length - 2; index >= 0; index--) {
    from = ordered[index]!;
    if (Math.hypot(tip.x - from.x, tip.y - from.y) > 0.5) break;
  }
  const length = Math.hypot(tip.x - from.x, tip.y - from.y);
  if (length < 0.5) return null;
  const [ux, uy] = [(tip.x - from.x) / length, (tip.y - from.y) / length];
  const size = Math.min(length * 0.75, 12 + strokeWidth * 3);
  const back = (distance: number, side: number, spread: number): Point => ({
    x: tip.x - ux * distance - uy * side * spread,
    y: tip.y - uy * distance + ux * side * spread,
  });
  const outline = kind.endsWith("_outline");
  switch (kind.replace(/_outline$/, "")) {
    case "bar": {
      const [a, b] = [back(0, 1, size / 2), back(0, -1, size / 2)];
      return { path: `M ${p(a)} L ${p(b)}`, filled: false };
    }
    case "dot":
    case "circle": {
      const r = size / 3;
      const c = back(r, 0, 0);
      return {
        path: `M ${p({ x: c.x - r, y: c.y })} a ${round(r)} ${round(r)} 0 1 0 ${round(2 * r)} 0 a ${round(r)} ${round(r)} 0 1 0 ${round(-2 * r)} 0 Z`,
        filled: !outline,
      };
    }
    case "triangle": {
      const [a, b] = [back(size, 1, size / 2), back(size, -1, size / 2)];
      return { path: `M ${p(tip)} L ${p(a)} L ${p(b)} Z`, filled: !outline };
    }
    case "diamond": {
      const [a, m, b] = [back(size / 2, 1, size / 4), back(size, 0, 0), back(size / 2, -1, size / 4)];
      return { path: `M ${p(tip)} L ${p(a)} L ${p(m)} L ${p(b)} Z`, filled: !outline };
    }
    default: {
      const spread = Math.tan((25 * Math.PI) / 180) * size;
      const [a, b] = [back(size, 1, spread), back(size, -1, spread)];
      return { path: `M ${p(a)} L ${p(tip)} L ${p(b)}`, filled: false };
    }
  }
}

/**
 * The fills drawn as line patterns: lines at rough.js's hachure angle,
 * crossed for `cross-hatch` (zigzag is drawn as hachure).
 */
export const PATTERN_FILLS: Record<string, { angle: number; cross: boolean }> = {
  hachure: { angle: -41, cross: false },
  zigzag: { angle: -41, cross: false },
  "cross-hatch": { angle: -41, cross: true },
};
