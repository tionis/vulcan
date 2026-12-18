// The article header contract (docs/specs/wiki-shell.md §4): the page
// shows the note's title once, so a leading level-one heading saying the
// same is left out.

const normalise = (text: string): string => text.replace(/\s+/g, " ").trim();

/**
 * The heading to hide in a rendered note `root`: its first element when
 * that is an `<h1>` whose text is `title`. `null` when the note does not
 * say its H1 is the title (`h1IsTitle`) or the article does not start
 * with it.
 */
export function leadingTitle(root: ParentNode, title: string, h1IsTitle: boolean): HTMLElement | null {
  if (!h1IsTitle) return null;
  const first = root.firstElementChild;
  if (first?.tagName !== "H1") return null;
  const text = normalise(first.textContent ?? "");
  return text === normalise(title) ? (first as HTMLElement) : null;
}

/**
 * Makes the level-one headings below `root` other than `keep` (the hidden
 * leading title) level two, so the title block's `<h1>` is the page's only
 * one. Attributes and content carry over.
 */
export function demoteHeadings(root: ParentNode, keep: Element | null): void {
  for (const heading of root.querySelectorAll("h1")) {
    if (heading === keep) continue;
    const demoted = document.createElement("h2");
    for (const { name, value } of heading.attributes) demoted.setAttribute(name, value);
    demoted.append(...heading.childNodes);
    heading.replaceWith(demoted);
  }
}

/** The tags a note's frontmatter lists, without `#`, deduplicated. */
export function frontmatterTags(frontmatter: Record<string, unknown> | null | undefined): string[] {
  const raw = frontmatter?.tags ?? frontmatter?.tag;
  const values = Array.isArray(raw) ? raw : typeof raw === "string" ? raw.split(/[,\s]+/) : [];
  const tags = values
    .filter((value): value is string => typeof value === "string")
    .map((value) => value.trim().replace(/^#/, ""))
    .filter((value) => value !== "");
  return [...new Set(tags)];
}

/** Properties the title block shows elsewhere (the title and tags) or never. */
export const HEADER_KEYS = new Set(["title", "tags", "tag", "position"]);
