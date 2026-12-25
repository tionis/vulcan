// The explorer as a flat list of visible rows, and what a key does in it:
// the keyboard model of the ARIA tree pattern (WAI-ARIA APG, tree view).

import type { TreeFolder } from "./tree";

export interface TreeRow {
  /** A note's path, a folder's path with a trailing `/`, or a "more" row's id. */
  id: string;
  /** The note's or folder's path; for a "more" row, the folder it pages. */
  path: string;
  label: string;
  folder: boolean;
  /** Set on a canvas's row. */
  canvas?: true;
  /** Set on a drawing's row. */
  drawing?: true;
  /** Whether a folder row is open; `false` for notes. */
  expanded: boolean;
  /** 1 for the top level. */
  level: number;
  /** The row's parent folder row, `null` at the top. */
  parent: string | null;
  /** Its position among its siblings, from 1, and their number. */
  position: number;
  siblings: number;
  /** On a "show more" row: how many children of `path` it stands for. */
  more?: number;
}

/** The id of a folder row. */
export const folderId = (path: string): string => `${path}/`;

/** The id of the "show more" row that ends a folder's children. */
export const moreId = (path: string): string => `${path}/\u0000more`;

/** How many children a folder shows before a "show more" row, and how many more each asks for. */
export const TREE_PAGE = 100;

/**
 * The rows a reader sees: every folder and note under an open folder, in
 * order. A folder shows its first `limits.get(path) ?? TREE_PAGE` children
 * and a "show more" row for the rest, so a folder of thousands stays cheap;
 * the row `keep` (the page shown) is always among those shown.
 */
export function visibleRows(
  tree: TreeFolder,
  open: ReadonlySet<string>,
  limits: ReadonlyMap<string, number> = new Map(),
  keep: string | null = null,
): TreeRow[] {
  const rows: TreeRow[] = [];
  const walk = (folder: TreeFolder, level: number, parent: string | null): void => {
    const children = [
      ...folder.folders.map((child) => ({ id: folderId(child.path), child, note: null })),
      ...folder.notes.map((note) => ({ id: note.path, child: null, note })),
    ];
    let limit = limits.get(folder.path) ?? TREE_PAGE;
    if (keep !== null && children.length > limit) {
      const index = children.findIndex((each) => each.id === keep || keep.startsWith(each.id));
      if (index >= limit) limit = index + 1;
    }
    const shown = children.slice(0, limit);
    const hidden = children.length - shown.length;
    const siblings = shown.length + (hidden > 0 ? 1 : 0);
    let position = 0;
    for (const { id, child, note } of shown) {
      if (child) {
        const expanded = open.has(child.path);
        rows.push({
          id,
          path: child.path,
          label: child.name,
          folder: true,
          expanded,
          level,
          parent,
          position: ++position,
          siblings,
        });
        if (expanded) walk(child, level + 1, id);
      } else if (note) {
        rows.push({
          id,
          path: note.path,
          label: note.name,
          folder: false,
          ...(note.canvas ? { canvas: true as const } : {}),
          ...(note.drawing ? { drawing: true as const } : {}),
          expanded: false,
          level,
          parent,
          position: ++position,
          siblings,
        });
      }
    }
    if (hidden > 0) {
      rows.push({
        id: moreId(folder.path),
        path: folder.path,
        label: "",
        folder: false,
        expanded: false,
        level,
        parent,
        position: ++position,
        siblings,
        more: hidden,
      });
    }
  };
  walk(tree, 1, null);
  return rows;
}

/** Every folder path in `tree`, for forgetting remembered folders that are gone. */
export function folderPaths(tree: TreeFolder): Set<string> {
  const paths = new Set<string>();
  const walk = (folder: TreeFolder): void => {
    for (const child of folder.folders) {
      paths.add(child.path);
      walk(child);
    }
  };
  walk(tree);
  return paths;
}

export type TreeAction =
  | { kind: "focus"; id: string }
  | { kind: "expand"; path: string }
  | { kind: "collapse"; path: string }
  | { kind: "expandSiblings"; paths: string[] }
  | { kind: "none" };

/**
 * What `key` does on the row `current`: Up and Down move, Home and End
 * jump, Right opens a folder or enters an open one, Left closes an open
 * folder or goes to the parent, `*` opens the folders beside it, and a
 * printable character moves to the next row starting with it. Enter is the
 * link's own.
 */
export function treeKey(
  rows: readonly TreeRow[],
  current: string,
  key: string,
  at: number = rows.findIndex((row) => row.id === current),
): TreeAction {
  const index = rows[at]?.id === current ? at : rows.findIndex((row) => row.id === current);
  const row = rows[index];
  if (row === undefined) return rows[0] ? { kind: "focus", id: rows[0].id } : { kind: "none" };
  const focus = (target: TreeRow | undefined): TreeAction =>
    target ? { kind: "focus", id: target.id } : { kind: "none" };
  switch (key) {
    case "ArrowDown":
      return focus(rows[index + 1]);
    case "ArrowUp":
      return focus(rows[index - 1]);
    case "Home":
      return focus(rows[0]);
    case "End":
      return focus(rows[rows.length - 1]);
    case "ArrowRight":
      if (!row.folder) return { kind: "none" };
      if (!row.expanded) return { kind: "expand", path: row.path };
      return rows[index + 1]?.parent === row.id ? focus(rows[index + 1]) : { kind: "none" };
    case "ArrowLeft":
      if (row.folder && row.expanded) return { kind: "collapse", path: row.path };
      return row.parent === null ? { kind: "none" } : { kind: "focus", id: row.parent };
    case "*": {
      const paths = rows
        .filter((each) => each.parent === row.parent && each.folder && !each.expanded)
        .map((each) => each.path);
      return paths.length > 0 ? { kind: "expandSiblings", paths } : { kind: "none" };
    }
    default:
      return typeAhead(rows, index, key);
  }
}

function typeAhead(rows: readonly TreeRow[], index: number, key: string): TreeAction {
  if (key.length !== 1 || key.trim() === "") return { kind: "none" };
  const wanted = key.toLocaleLowerCase();
  for (let step = 1; step <= rows.length; step++) {
    const row = rows[(index + step) % rows.length]!;
    if (row.label.toLocaleLowerCase().startsWith(wanted)) return { kind: "focus", id: row.id };
  }
  return { kind: "none" };
}
