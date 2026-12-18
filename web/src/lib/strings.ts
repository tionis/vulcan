// The app's words, English first (docs/specs/wiki-shell.md §5.2): every
// component takes its text from here, so a translation replaces one table.

const en = {
  "app.name": "Vulcan",
  "app.loading": "Loading…",
  "app.unreachable": "Vulcan is unreachable",
  "app.retry": "Try again",
  "skip.content": "Skip to content",
  "nav.folders": "Folders",
  "nav.openMenu": "Open folders and pages",
  "nav.closeMenu": "Close folders and pages",
  "nav.main": "Main",
  "nav.graph": "Graph",
  "nav.tags": "Tags",
  "nav.properties": "Properties",
  "nav.hub": "Hub",
  "nav.wiki": "Wiki",
  "nav.switch": "Wiki or hub",
  "nav.unread": "{count} unread",
  "search.label": "Search",
  "search.placeholder": "Search  /",
  "search.open": "Search",
  "search.shortcut": "Ctrl K",
  "search.input": "Search pages, or type an operator such as tag:",
  "search.close": "close search",
  "search.hints": "Search operators",
  "search.recent": "Recent pages",
  "search.pages": "Pages",
  "search.results": "Full-text results",
  "search.completions": "Completions",
  "search.allResults": "All results for “{query}”",
  "search.nothing": "Nothing matches “{query}”.",
  "search.searching": "Searching…",
  "search.error": "This query cannot run: {message}",
  "search.try": "Try:",
  "search.preview": "Preview",
  "search.more": "{count} more sections",
  "search.moreOne": "1 more section",
  "search.matchedAlias": "alias {name}",
  "search.matchedHeading": "heading {name}",
  "search.keys": "↑↓ to move, Enter to open, Tab to complete, Esc to close",
  "search.count": "{count} notes",
  "search.countMore": "{count}+ notes",
  "search.moreResults": "More results",
  "search.page": "Search the vault",
  "vault.label": "Vault",
  "site.label": "Site",
  "theme.label": "Colour theme: {theme}",
  "theme.system": "Auto",
  "theme.light": "Light",
  "theme.dark": "Dark",
  "live.open": "Live",
  "live.connecting": "Connecting…",
  "live.closed": "Offline",
  "live.title": "Updates as the vault and the hub change",
  "explorer.label": "Notes",
  "explorer.empty": "No notes you can read.",
  "explorer.toggle": "Show or hide {name}",
  "explorer.more": "Show {count} more (of {total})",
  "crumbs.label": "Breadcrumbs",
  "note.notFound": "Not found",
  "note.notFoundText": "There is no note {path} you can read in this vault.",
  "note.failed": "Could not open this note",
  "note.outside": "Outside {site}:",
  "note.openAll": "open in All notes",
  "note.gone": "This note was deleted or moved. What you see is its last version.",
  "note.properties": "Properties",
  "note.tags": "Tags",
  "note.updated": "Updated {date}",
  "note.words": "{count} words",
  "note.notices": "{count} rendering notices",
  "note.notice": "1 rendering notice",
  "side.label": "About this page",
  "side.outline": "On this page",
  "side.graph": "Local graph",
  "side.graphAll": "all",
  "side.backlinks": "Backlinks",
  "side.noBacklinks": "No note you can read links here.",
  "side.links": "Links",
  "side.unresolved": "Unresolved, or not a note you can read",
  "side.history": "History",
  "folder.notFound": "No such folder",
  "folder.notFoundText": "There is no folder {path} with notes you can read here.",
  "folder.folders": "Folders",
  "folder.notes": "Pages",
  "folder.empty": "Nothing here you can read.",
  "folder.failed": "Could not open this folder",
  "folder.count": "{count} pages",
  "folder.countOne": "1 page",
  "missing.title": "Page not found",
  "missing.text": "Nothing lives at this address.",
  "missing.back": "Back to the start page",
  "home.text": "{count} notes. Pick one in the explorer, search with /, or browse the tags.",
  "enhance.copy": "Copy",
  "enhance.copied": "Copied",
  "enhance.copyFailed": "Could not copy",
  "enhance.copyLabel": "Copy code",
  "enhance.table": "Table {index}",
  "enhance.tableNamed": "Table: {name}",
  "enhance.fold": "Show or hide",
  "route.loaded": "{title}",
} as const;

export type StringKey = keyof typeof en;

/** The text of `key`, with `{name}` placeholders filled from `values`. */
export function t(key: StringKey, values: Record<string, string | number> = {}): string {
  return en[key].replace(/\{(\w+)\}/g, (whole, name: string) =>
    name in values ? String(values[name]) : whole,
  );
}

/** The language the table speaks, for `lang` and `Intl`. */
export const LANG = "en";

const dateFormat = new Intl.DateTimeFormat(LANG, { dateStyle: "medium" });

/** A date as readers see it, through `Intl`; the input as given when unreadable. */
export function formatDate(value: string | number | Date): string {
  const date = value instanceof Date ? value : new Date(value);
  return Number.isNaN(date.getTime()) ? String(value) : dateFormat.format(date);
}
