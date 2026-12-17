// The folder tree, built in the browser from the vault's note list.

import type { NoteIdentity } from "./api";

export interface TreeFolder {
  name: string;
  /** The folder's path, `""` for the vault root. */
  path: string;
  folders: TreeFolder[];
  notes: TreeNote[];
}

export interface TreeNote {
  /** The name shown: the file name without `.md`. */
  name: string;
  path: string;
}

const byName = <T extends { name: string }>(left: T, right: T): number =>
  left.name.localeCompare(right.name, undefined, { numeric: true, sensitivity: "base" });

/**
 * Folders and notes, each level sorted by name, folders first. With a site
 * `root`, the tree starts there: notes under it are shown without it (paths
 * stay vault paths), anything else from the vault's top.
 */
export function buildTree(notes: readonly NoteIdentity[], siteRoot = ""): TreeFolder {
  const root: TreeFolder = { name: "", path: siteRoot, folders: [], notes: [] };
  const folders = new Map<string, TreeFolder>([[siteRoot, root]]);
  const folder = (path: string): TreeFolder => {
    const known = folders.get(path);
    if (known) return known;
    const cut = path.lastIndexOf("/");
    const parentPath = cut < 0 ? "" : path.slice(0, cut);
    // A folder above the root (a note outside it) hangs off the top.
    const parent = folder(parentPath === "" && siteRoot !== "" ? siteRoot : parentPath);
    const created: TreeFolder = {
      name: cut < 0 ? path : path.slice(cut + 1),
      path,
      folders: [],
      notes: [],
    };
    parent.folders.push(created);
    folders.set(path, created);
    return created;
  };
  for (const note of notes) {
    const cut = note.path.lastIndexOf("/");
    const parent = cut < 0 ? "" : note.path.slice(0, cut);
    folder(parent === "" && siteRoot !== "" ? siteRoot : parent).notes.push({
      name: noteTitle(note.path),
      path: note.path,
    });
  }
  for (const each of folders.values()) {
    each.folders.sort(byName);
    each.notes.sort(byName);
  }
  return root;
}

/** A note's name as shown: its file name without the `.md` extension. */
export function noteTitle(path: string): string {
  const name = path.slice(path.lastIndexOf("/") + 1);
  return name.replace(/\.md$/i, "");
}

/** The folders containing `path`, outermost first (`a`, `a/b` for `a/b/c.md`). */
export function ancestors(path: string): string[] {
  const parts = path.split("/").slice(0, -1);
  return parts.map((_, index) => parts.slice(0, index + 1).join("/"));
}
