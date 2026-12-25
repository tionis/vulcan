// Note management in the app (roadmap 14.2): where a new note goes, and
// what a move or delete preview says. The server decides what is allowed;
// these only shape the forms.

/** The folder holding `path` (`""` at the top level). */
export function folderOf(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash < 0 ? "" : path.slice(0, slash);
}

/**
 * The vault path of a note named `name` in `folder`: slashes trimmed,
 * `.md` added. `null` while the name is empty.
 */
export function notePathFor(folder: string, name: string): string | null {
  const trimmed = name.trim().replace(/^\/+|\/+$/g, "");
  if (trimmed === "") return null;
  const file = trimmed.toLowerCase().endsWith(".md") ? trimmed : `${trimmed}.md`;
  const base = folder.trim().replace(/^\/+|\/+$/g, "");
  return base === "" ? file : `${base}/${file}`;
}

/** The vault path a move form's input names, `.md` added. */
export function destinationPath(input: string): string | null {
  return notePathFor("", input);
}
