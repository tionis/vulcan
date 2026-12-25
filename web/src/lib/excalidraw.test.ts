import { describe, expect, it } from "vitest";
import type { DrawingElement } from "./api";
import {
  absolutePoints,
  arrowhead,
  closed,
  cornerRadius,
  dashArray,
  drawingBounds,
  drawingColor,
  elementBounds,
  fontStack,
  linePath,
  textLines,
} from "./excalidraw";

const element = (fields: Partial<DrawingElement>): DrawingElement => ({
  id: "e",
  type: "rectangle",
  x: 0,
  y: 0,
  width: 100,
  height: 50,
  ...fields,
});

describe("drawing geometry", () => {
  it("places linear elements by their points, offset by x and y", () => {
    const arrow = element({ type: "arrow", x: 10, y: 20, points: [[0, 0], [30, -10], [60, 5]] });
    expect(absolutePoints(arrow)).toEqual([
      { x: 10, y: 20 },
      { x: 40, y: 10 },
      { x: 70, y: 25 },
    ]);
    expect(elementBounds(arrow)).toEqual({ x: 10, y: 10, width: 60, height: 15 });
  });

  it("bounds turned elements by their turned corners", () => {
    const turned = elementBounds(element({ width: 100, height: 100, angle: Math.PI / 4 }));
    const diagonal = Math.SQRT2 * 100;
    expect(turned.width).toBeCloseTo(diagonal);
    expect(turned.x).toBeCloseTo(50 - diagonal / 2);
  });

  it("pads the drawing's bounds and has none when empty", () => {
    expect(drawingBounds([])).toBeNull();
    expect(drawingBounds([element({}), element({ x: 200, y: 100, width: 10, height: 10 })])).toEqual({
      x: -24,
      y: -24,
      width: 258,
      height: 158,
    });
  });

  it("lets only plain colours through", () => {
    expect(drawingColor("#1e1e1e")).toBe("#1e1e1e");
    expect(drawingColor("rgba(0, 0, 0, 0.5)")).toBe("rgba(0, 0, 0, 0.5)");
    expect(drawingColor("red")).toBe("red");
    expect(drawingColor("transparent")).toBeNull();
    expect(drawingColor("url(https://evil.example/x)")).toBeNull();
    expect(drawingColor("red; background: blue")).toBeNull();
    expect(drawingColor(undefined)).toBeNull();
  });

  it("dashes and fonts follow the drawing's styles", () => {
    expect(dashArray("solid", 2)).toBeNull();
    expect(dashArray("dashed", 2)).toBe("8 10");
    expect(dashArray("dotted", 1)).toBe("1.5 7");
    expect(fontStack(1)).toContain("cursive");
    expect(fontStack(5)).toContain("cursive");
    expect(fontStack(3)).toContain("monospace");
    expect(fontStack(2)).toContain("sans-serif");
    expect(fontStack(undefined)).toContain("sans-serif");
  });

  it("lays text out in its lines, aligned as written", () => {
    const text = textLines(
      element({ type: "text", x: 10, y: 0, width: 80, text: "Quokka\nhabitats", font_size: 20, line_height: 1.25, text_align: "center" }),
    );
    expect(text.anchor).toBe("middle");
    expect(text.size).toBe(20);
    expect(text.lines).toEqual([
      { text: "Quokka", x: 50, y: 12.5 },
      { text: "habitats", x: 50, y: 37.5 },
    ]);
    expect(textLines(element({ type: "text", text: "a", text_align: "right" })).lines[0]!.x).toBe(100);
  });

  it("rounds corners by Excalidraw's proportional and adaptive rules", () => {
    expect(cornerRadius(element({ roundness: null }))).toBe(0);
    expect(cornerRadius(element({ roundness: { type: 2 } }))).toBe(12.5);
    expect(cornerRadius(element({ roundness: { type: 3 } }))).toBe(12.5);
    expect(cornerRadius(element({ width: 400, height: 300, roundness: { type: 3 } }))).toBe(32);
  });

  it("draws lines straight or smooth, and knows closed ones", () => {
    const points = [
      { x: 0, y: 0 },
      { x: 10, y: 0 },
      { x: 10, y: 10 },
    ];
    expect(linePath(points, false)).toBe("M 0 0 L 10 0 L 10 10");
    expect(linePath(points, true)).toMatch(/^M 0 0 C .* C .*10 10$/);
    expect(linePath([], true)).toBe("");
    expect(closed(points)).toBe(false);
    expect(closed([...points, { x: 0, y: 0.5 }])).toBe(true);
  });

  it("points arrowheads along the last segment", () => {
    const points = [
      { x: 0, y: 0 },
      { x: 100, y: 0 },
    ];
    const open = arrowhead(points, "arrow", true, 2)!;
    expect(open.filled).toBe(false);
    expect(open.path).toMatch(/L 100 0 L/);
    const start = arrowhead(points, "triangle", false, 2)!;
    expect(start.filled).toBe(true);
    expect(start.path.startsWith("M 0 0")).toBe(true);
    expect(arrowhead(points, "triangle_outline", true, 2)!.filled).toBe(false);
    expect(arrowhead(points, "dot", true, 2)!.filled).toBe(true);
    expect(arrowhead(points, "bar", true, 2)!.path).toMatch(/^M 100 -?\d/);
    expect(arrowhead(points, null, true, 2)).toBeNull();
    expect(arrowhead([{ x: 1, y: 1 }], "arrow", true, 2)).toBeNull();
  });
});
