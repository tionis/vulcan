// The link graph in the browser: a small force layout (no dependency) for
// the graph API's nodes and edges, the schema of a site's
// `assets/graph.json`.

export interface GraphNode {
  id: string;
  path: string;
  title: string;
  url: string;
}

export interface GraphEdge {
  source: string;
  target: string;
}

export interface GraphData {
  nodes: GraphNode[];
  edges: GraphEdge[];
  /** The note a local graph is drawn around. */
  around?: string | null;
}

export interface LayoutNode {
  node: GraphNode;
  x: number;
  y: number;
  vx: number;
  vy: number;
  /** Links in and out, which sizes the node. */
  degree: number;
}

export interface Layout {
  nodes: LayoutNode[];
  /** Edges between the layout's nodes. */
  links: [LayoutNode, LayoutNode][];
  /** How much the layout still moves; it stops below `MIN_ALPHA`. */
  alpha: number;
}

const LINK_DISTANCE = 50;
const LINK_STRENGTH = 0.4;
const REPULSION = 120;
/** Nodes farther apart than this do not push each other. */
const CUTOFF = 240;
const GRAVITY = 0.04;
const VELOCITY_DECAY = 0.6;
const ALPHA_DECAY = 0.0228;
export const MIN_ALPHA = 0.002;

/**
 * A layout of `data`, nodes starting where they were in `previous` (so a
 * refetched graph does not jump), new ones on a spiral around the centre.
 */
export function createLayout(data: GraphData, previous?: Layout): Layout {
  const before = new Map(previous?.nodes.map((each) => [each.node.id, each]));
  const index = new Map<string, number>();
  const nodes = data.nodes.map((node, i): LayoutNode => {
    index.set(node.id, i);
    const known = before.get(node.id);
    if (known) return { node, x: known.x, y: known.y, vx: 0, vy: 0, degree: 0 };
    // A phyllotaxis spiral: spread out, and the same every time.
    const radius = 10 * Math.sqrt(i + 0.5);
    const angle = i * Math.PI * (3 - Math.sqrt(5));
    return { node, x: radius * Math.cos(angle), y: radius * Math.sin(angle), vx: 0, vy: 0, degree: 0 };
  });
  const links: [LayoutNode, LayoutNode][] = [];
  for (const edge of data.edges) {
    const source = nodes[index.get(edge.source) ?? -1];
    const target = nodes[index.get(edge.target) ?? -1];
    if (!source || !target || source === target) continue;
    links.push([source, target]);
    source.degree += 1;
    target.degree += 1;
  }
  const settled = previous !== undefined && nodes.every((each) => before.has(each.node.id));
  return { nodes, links, alpha: settled ? 0.3 : 1 };
}

/** One step of the simulation; cools the layout a little. */
export function tick(layout: Layout): void {
  const { nodes, links, alpha } = layout;
  // Repulsion between nearby nodes, found through a grid of CUTOFF cells.
  const grid = new Map<string, [number, LayoutNode][]>();
  const cell = (value: number) => Math.floor(value / CUTOFF);
  nodes.forEach((each, i) => {
    const key = `${cell(each.x)},${cell(each.y)}`;
    const bucket = grid.get(key);
    if (bucket) bucket.push([i, each]);
    else grid.set(key, [[i, each]]);
  });
  nodes.forEach((a, i) => {
    const cx = cell(a.x);
    const cy = cell(a.y);
    for (let dx = -1; dx <= 1; dx += 1) {
      for (let dy = -1; dy <= 1; dy += 1) {
        for (const [j, b] of grid.get(`${cx + dx},${cy + dy}`) ?? []) {
          if (j <= i) continue;
          let x = b.x - a.x;
          let y = b.y - a.y;
          let distance2 = x * x + y * y;
          if (distance2 > CUTOFF * CUTOFF) continue;
          if (distance2 < 1) {
            // Coincident: part them in a direction fixed by their indices.
            x = Math.cos(i + j);
            y = Math.sin(i + j);
            distance2 = 1;
          }
          const force = (REPULSION * alpha) / distance2;
          a.vx -= x * force;
          a.vy -= y * force;
          b.vx += x * force;
          b.vy += y * force;
        }
      }
    }
  });
  // Links pull their ends towards LINK_DISTANCE apart.
  for (const [a, b] of links) {
    const x = b.x + b.vx - a.x - a.vx;
    const y = b.y + b.vy - a.y - a.vy;
    const distance = Math.sqrt(x * x + y * y) || 1;
    const pull =
      ((distance - LINK_DISTANCE) / distance) * alpha * (LINK_STRENGTH / Math.min(a.degree, b.degree));
    a.vx += x * pull * 0.5;
    a.vy += y * pull * 0.5;
    b.vx -= x * pull * 0.5;
    b.vy -= y * pull * 0.5;
  }
  for (const each of nodes) {
    // A weak pull to the centre keeps unlinked parts on screen.
    each.vx -= each.x * GRAVITY * alpha;
    each.vy -= each.y * GRAVITY * alpha;
    each.vx *= VELOCITY_DECAY;
    each.vy *= VELOCITY_DECAY;
    each.x += each.vx;
    each.y += each.vy;
  }
  layout.alpha += (0 - layout.alpha) * ALPHA_DECAY;
}

/** Runs the simulation until it rests, or for at most `limit` steps. */
export function settle(layout: Layout, limit = 400): void {
  for (let step = 0; step < limit && layout.alpha >= MIN_ALPHA; step += 1) tick(layout);
}

/** The node drawn within `radius` of the point, nearest first. */
export function nodeAt(layout: Layout, x: number, y: number, radius: number): LayoutNode | null {
  let best: LayoutNode | null = null;
  let bestDistance = radius * radius;
  for (const each of layout.nodes) {
    const distance = (each.x - x) ** 2 + (each.y - y) ** 2;
    if (distance <= bestDistance) {
      best = each;
      bestDistance = distance;
    }
  }
  return best;
}

/** The box the nodes fill, `null` for an empty layout. */
export function bounds(
  layout: Layout,
): { minX: number; minY: number; maxX: number; maxY: number } | null {
  if (layout.nodes.length === 0) return null;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const { x, y } of layout.nodes) {
    minX = Math.min(minX, x);
    minY = Math.min(minY, y);
    maxX = Math.max(maxX, x);
    maxY = Math.max(maxY, y);
  }
  return { minX, minY, maxX, maxY };
}

/** The drawn radius of a node with `degree` links. */
export const nodeRadius = (degree: number): number => 3 + Math.min(9, Math.sqrt(degree) * 1.6);

/**
 * The part of `data` whose title or path contains `text` (any case), with
 * the edges between what is left; without `orphans`, notes with no link
 * left are dropped too.
 */
export function filterGraph(data: GraphData, text: string, orphans = true): GraphData {
  const needle = text.trim().toLowerCase();
  let nodes = needle
    ? data.nodes.filter(
        (node) => node.title.toLowerCase().includes(needle) || node.path.toLowerCase().includes(needle),
      )
    : data.nodes;
  const kept = new Set(nodes.map((node) => node.id));
  const edges = data.edges.filter((edge) => kept.has(edge.source) && kept.has(edge.target));
  if (!orphans) {
    const linked = new Set(edges.flatMap((edge) => [edge.source, edge.target]));
    nodes = nodes.filter((node) => linked.has(node.id));
  }
  return { ...data, nodes, edges };
}

/** The ids linked to `id`. */
export function neighbours(data: GraphData, id: string): Set<string> {
  const found = new Set<string>();
  for (const edge of data.edges) {
    if (edge.source === id) found.add(edge.target);
    if (edge.target === id) found.add(edge.source);
  }
  return found;
}
