// The explorer as a flat list of visible rows, and what a key does in it:
// the keyboard model of the ARIA tree pattern (WAI-ARIA APG, tree view).

import type { TreeFolder } from "./tree";

export interface TreeRow {
  /** A note's path, or a folder's path with a trailing `/`. */
  id: string;
  path: string;
  label: string;
  folder: boolean;
  /** Whether a folder row is open; `false` for notes. */
  expanded: boolean;
  /** 1 for the top level. */
  level: number;
  /** The row's parent folder row, `null` at the top. */
  parent: string | null;
  /** Its position among its siblings, from 1, and their number. */
  position: number;
  siblings: number;
}

/** The id of a folder row. */
export const folderId = (path: string): string => `${path}/`;

/** The rows a reader sees: every folder and note under an open folder, in order. */
export function visibleRows(tree: TreeFolder, open: ReadonlySet<string>): TreeRow[] {
  const rows: TreeRow[] = [];
  const walk = (folder: TreeFolder, level: number, parent: string | null): void => {
    const siblings = folder.folders.length + folder.notes.length;
    let position = 0;
    for (const child of folder.folders) {
      const expanded = open.has(child.path);
      const id = folderId(child.path);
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
    }
    for (const note of folder.notes) {
      rows.push({
        id: note.path,
        path: note.path,
        label: note.name,
        folder: false,
        expanded: false,
        level,
        parent,
        position: ++position,
        siblings,
      });
    }
  };
  walk(tree, 1, null);
  return rows;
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
export function treeKey(rows: readonly TreeRow[], current: string, key: string): TreeAction {
  const index = rows.findIndex((row) => row.id === current);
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
