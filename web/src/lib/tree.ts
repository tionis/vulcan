// The folder tree, built in the browser from the site's note list.

import type { CanvasEntry, NoteIdentity } from "./api";
import { naturalCompare } from "./natural";

export interface TreeFolder {
  /** The name shown: the folder note's title, else the folder's name. */
  name: string;
  /** The folder's path, `""` for the vault root. */
  path: string;
  /** The folder's own note, when it has one among the pages. */
  note: string | null;
  folders: TreeFolder[];
  notes: TreeNote[];
}

export interface TreeNote {
  /** The name shown: the note's title. */
  name: string;
  path: string;
  /** Set on a canvas, which opens in the canvas view. */
  canvas?: true;
  /** Set on an `.excalidraw` drawing, which opens in the drawing view. */
  drawing?: true;
}

const byName = <T extends { name: string }>(left: T, right: T): number =>
  naturalCompare(left.name, right.name);

/**
 * Folders and notes, each level sorted naturally by the name shown,
 * folders first. A folder note (`folder_note`) names its folder and is not
 * listed inside it. With a site `root`, the tree starts there: notes under
 * it are shown without it (paths stay vault paths), anything else from the
 * vault's top. Canvases and drawings are listed among the notes of their
 * folders.
 */
export function buildTree(
  notes: readonly NoteIdentity[],
  siteRoot = "",
  canvases: readonly CanvasEntry[] = [],
): TreeFolder {
  const root: TreeFolder = { name: "", path: siteRoot, note: null, folders: [], notes: [] };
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
      note: null,
      folders: [],
      notes: [],
    };
    parent.folders.push(created);
    folders.set(path, created);
    return created;
  };
  const parentOf = (path: string): string => {
    const cut = path.lastIndexOf("/");
    const parent = cut < 0 ? "" : path.slice(0, cut);
    return parent === "" && siteRoot !== "" ? siteRoot : parent;
  };
  for (const note of notes) folder(parentOf(note.path));
  for (const note of notes) {
    const named = note.folder_note == null ? undefined : folders.get(note.folder_note);
    // The folder note of a folder with pages names it; of the site's root, or
    // of a folder holding nothing else, it stays an ordinary note.
    if (named && named !== root && (named.folders.length > 0 || hasOtherNotes(notes, named.path, note.path))) {
      named.note = note.path;
      named.name = note.title ?? named.name;
      continue;
    }
    folder(parentOf(note.path)).notes.push({ name: note.title ?? noteTitle(note.path), path: note.path });
  }
  for (const canvas of canvases) {
    folder(parentOf(canvas.path)).notes.push(
      canvas.kind === "drawing"
        ? { name: canvas.title, path: canvas.path, drawing: true }
        : { name: canvas.title, path: canvas.path, canvas: true },
    );
  }
  for (const each of folders.values()) {
    each.folders.sort(byName);
    each.notes.sort(byName);
  }
  return root;
}

function hasOtherNotes(notes: readonly NoteIdentity[], folder: string, except: string): boolean {
  const prefix = folder === "" ? "" : `${folder}/`;
  return notes.some((note) => note.path !== except && note.path.startsWith(prefix));
}

/** A note's name from its path: the file name without the `.md` extension. */
export function noteTitle(path: string): string {
  const name = path.slice(path.lastIndexOf("/") + 1);
  return name.replace(/\.md$/i, "");
}

/** The folders containing `path`, outermost first (`a`, `a/b` for `a/b/c.md`). */
export function ancestors(path: string): string[] {
  const parts = path.split("/").slice(0, -1);
  return parts.map((_, index) => parts.slice(0, index + 1).join("/"));
}

/** A folder's path and its ancestors' (`a`, `a/b` for `a/b`). */
export function folderAndAncestors(path: string): string[] {
  return path === "" ? [] : [...ancestors(path), path];
}
