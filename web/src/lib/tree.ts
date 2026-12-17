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

/** Folders and notes, each level sorted by name, folders first. */
export function buildTree(notes: readonly NoteIdentity[]): TreeFolder {
  const root: TreeFolder = { name: "", path: "", folders: [], notes: [] };
  const folders = new Map<string, TreeFolder>([["", root]]);
  const folder = (path: string): TreeFolder => {
    const known = folders.get(path);
    if (known) return known;
    const cut = path.lastIndexOf("/");
    const parent = folder(cut < 0 ? "" : path.slice(0, cut));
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
    folder(cut < 0 ? "" : note.path.slice(0, cut)).notes.push({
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

/** The note a vault opens on: a root `Home`, `index` or `README`, if any. */
export function homeNote(notes: readonly NoteIdentity[]): string | null {
  for (const name of ["home.md", "index.md", "readme.md"]) {
    const found = notes.find((note) => note.path.toLowerCase() === name);
    if (found) return found.path;
  }
  return null;
}
