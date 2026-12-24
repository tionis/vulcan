import { describe, expect, it } from "vitest";
import {
  anchor,
  bounds,
  canvasColor,
  edgeShape,
  facingSides,
  fit,
  linkSite,
  MAX_SCALE,
  MIN_SCALE,
  safeUrl,
  zoomAt,
} from "./canvas";

const rect = (x: number, y: number, width = 100, height = 50) => ({ x, y, width, height });

describe("canvas geometry", () => {
  it("bounds every node, and nothing for an empty canvas", () => {
    expect(bounds([])).toBeNull();
    expect(bounds([rect(-50, 10), rect(200, -20, 40, 40)])).toEqual({ x: -50, y: -20, width: 290, height: 80 });
  });

  it("fits the canvas in the viewport, centred and no larger than life", () => {
    const view = fit({ x: 0, y: 0, width: 1000, height: 500 }, 564, 400, 32);
    expect(view.scale).toBe(0.5);
    // The canvas's centre lands in the viewport's.
    expect(500 * view.scale + view.x).toBe(282);
    expect(250 * view.scale + view.y).toBe(200);
    expect(fit({ x: 0, y: 0, width: 10, height: 10 }, 800, 600).scale).toBe(1);
    expect(fit(null, 800, 600)).toEqual({ scale: 1, x: 400, y: 300 });
    expect(fit({ x: 0, y: 0, width: 1e7, height: 1 }, 800, 600).scale).toBe(MIN_SCALE);
  });

  it("zooms about a point, which stays put, within the limits", () => {
    const view = zoomAt({ scale: 1, x: 10, y: 20 }, 2, 110, 120);
    expect(view.scale).toBe(2);
    // The canvas point under (110, 120) is (100, 100) before and after.
    expect([(110 - view.x) / view.scale, (120 - view.y) / view.scale]).toEqual([100, 100]);
    expect(zoomAt({ scale: 3, x: 0, y: 0 }, 10, 0, 0).scale).toBe(MAX_SCALE);
    expect(zoomAt({ scale: 0.2, x: 0, y: 0 }, 0.01, 0, 0).scale).toBe(MIN_SCALE);
  });

  it("attaches edges to the middles of sides, facing each other by default", () => {
    const box = rect(0, 0, 100, 50);
    expect(anchor(box, "top")).toEqual({ x: 50, y: 0 });
    expect(anchor(box, "right")).toEqual({ x: 100, y: 25 });
    expect(anchor(box, "bottom")).toEqual({ x: 50, y: 50 });
    expect(anchor(box, "left")).toEqual({ x: 0, y: 25 });
    expect(facingSides(box, rect(300, 0))).toEqual(["right", "left"]);
    expect(facingSides(box, rect(-300, 10))).toEqual(["left", "right"]);
    expect(facingSides(box, rect(0, 300))).toEqual(["bottom", "top"]);
    expect(facingSides(box, rect(20, -300))).toEqual(["top", "bottom"]);
  });

  it("curves edges out along their sides, with arrowheads where asked", () => {
    const shape = edgeShape(rect(0, 0), rect(300, 0), { fromArrow: false, toArrow: true });
    expect(shape.start).toEqual({ x: 100, y: 25 });
    expect(shape.end).toEqual({ x: 300, y: 25 });
    expect(shape.path).toBe("M 100 25 C 200 25, 200 25, 300 25");
    expect(shape.middle).toEqual({ x: 200, y: 25 });
    expect(shape.fromArrow).toBeNull();
    // The tip touches the node; the base lies outside it, across the edge.
    expect(shape.toArrow).toBe("300,25 288,19 288,31");

    const named = edgeShape(rect(0, 0), rect(300, 0), {
      fromSide: "bottom",
      toSide: "top",
      fromArrow: true,
      toArrow: false,
    });
    expect(named.start).toEqual({ x: 50, y: 50 });
    expect(named.end).toEqual({ x: 350, y: 0 });
    expect(named.fromArrow).toBe("50,50 44,62 56,62");
    expect(named.toArrow).toBeNull();
  });

  it("maps presets to theme colours and keeps hex colours", () => {
    expect(canvasColor("1")).toBe("var(--canvas-color-1)");
    expect(canvasColor("6")).toBe("var(--canvas-color-6)");
    expect(canvasColor("#a1B2c3")).toBe("#a1B2c3");
    expect(canvasColor("#abc")).toBe("#abc");
    for (const other of [undefined, null, "7", "0", "red", "#abcd", "url(x)"]) expect(canvasColor(other)).toBeNull();
  });

  it("names a link's site and follows only web and mail addresses", () => {
    expect(linkSite("https://www.example.com/a?b")).toEqual({ host: "example.com", initial: "E" });
    expect(linkSite("not a url")).toEqual({ host: "not a url", initial: "?" });
    expect(safeUrl("https://example.com")).toBe(true);
    expect(safeUrl("mailto:a@example.com")).toBe(true);
    expect(safeUrl("javascript:alert(1)")).toBe(false);
    expect(safeUrl("data:text/html,x")).toBe(false);
    expect(safeUrl("nope")).toBe(false);
  });
});
