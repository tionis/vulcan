import { describe, expect, it } from "vitest";
import {
  bounds,
  createLayout,
  filterGraph,
  MIN_ALPHA,
  neighbours,
  nodeAt,
  settle,
  type GraphData,
  type Layout,
} from "./graph";

const node = (id: string) => ({ id, path: id, title: id.replace(/\.md$/, ""), url: `/n/${id}` });

const data: GraphData = {
  nodes: ["a.md", "b.md", "c.md", "d.md", "lone.md"].map(node),
  edges: [
    { source: "a.md", target: "b.md" },
    { source: "b.md", target: "c.md" },
    { source: "c.md", target: "a.md" },
    { source: "c.md", target: "d.md" },
    { source: "d.md", target: "missing.md" },
  ],
};

const at = (layout: Layout, id: string) => layout.nodes.find((each) => each.node.id === id)!;
const distance = (layout: Layout, a: string, b: string) =>
  Math.hypot(at(layout, a).x - at(layout, b).x, at(layout, a).y - at(layout, b).y);

describe("the force layout", () => {
  it("keeps edges between known nodes and counts degrees", () => {
    const layout = createLayout(data);
    expect(layout.links).toHaveLength(4);
    expect(at(layout, "c.md").degree).toBe(3);
    expect(at(layout, "lone.md").degree).toBe(0);
  });

  it("comes to rest with linked notes nearer than unlinked ones, the same every time", () => {
    const layout = createLayout(data);
    settle(layout, 1000);
    expect(layout.alpha).toBeLessThan(MIN_ALPHA);
    for (const each of layout.nodes) {
      expect(Number.isFinite(each.x) && Number.isFinite(each.y)).toBe(true);
    }
    expect(distance(layout, "a.md", "b.md")).toBeLessThan(distance(layout, "a.md", "lone.md"));
    expect(distance(layout, "c.md", "d.md")).toBeLessThan(distance(layout, "b.md", "lone.md"));
    const again = createLayout(data);
    settle(again, 1000);
    expect(again.nodes.map((each) => [each.x, each.y])).toEqual(
      layout.nodes.map((each) => [each.x, each.y]),
    );
  });

  it("parts nodes that start in the same place", () => {
    const layout = createLayout({ nodes: [node("x.md"), node("y.md")], edges: [] });
    for (const each of layout.nodes) Object.assign(each, { x: 0, y: 0 });
    settle(layout);
    expect(distance(layout, "x.md", "y.md")).toBeGreaterThan(5);
  });

  it("starts a refetched graph where the last one was", () => {
    const layout = createLayout(data);
    settle(layout);
    const next = createLayout({ ...data, nodes: [...data.nodes, node("new.md")] }, layout);
    expect(at(next, "a.md").x).toBe(at(layout, "a.md").x);
    expect(next.alpha).toBe(1);
    expect(createLayout(data, layout).alpha).toBeLessThan(1);
  });

  it("finds the node under a point and the box they fill", () => {
    const layout = createLayout(data);
    const target = at(layout, "b.md");
    expect(nodeAt(layout, target.x + 1, target.y, 4)?.node.id).toBe("b.md");
    expect(nodeAt(layout, 1e6, 1e6, 4)).toBeNull();
    const box = bounds(layout)!;
    expect(box.minX).toBeLessThanOrEqual(target.x);
    expect(box.maxY).toBeGreaterThanOrEqual(target.y);
    expect(bounds(createLayout({ nodes: [], edges: [] }))).toBeNull();
  });
});

describe("filtering the graph", () => {
  it("keeps matching notes and the edges among them", () => {
    const some = filterGraph(data, "A");
    expect(some.nodes.map((each) => each.id)).toEqual(["a.md"]);
    expect(some.edges).toEqual([]);
    const all = filterGraph(data, " ");
    expect(all.nodes).toHaveLength(5);
  });

  it("drops orphans when asked", () => {
    const linked = filterGraph(data, "", false);
    expect(linked.nodes.map((each) => each.id)).toEqual(["a.md", "b.md", "c.md", "d.md"]);
  });

  it("names a note's neighbours", () => {
    expect([...neighbours(data, "c.md")].sort()).toEqual(["a.md", "b.md", "d.md"]);
  });
});
