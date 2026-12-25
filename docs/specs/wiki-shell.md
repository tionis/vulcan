# Wiki shell: one rendering pipeline, one page shell, static and live

Status: **draft, revision 3** (2026-12-17), after two first-round adversarial reviews (pipeline,
data model, security, performance; product, UX, architecture) and a second-round review. Replaces the static site builder
(`vulcan-app/src/site*`, [guide/static-sites.md](../guide/static-sites.md)) and the note views of
the web app ([web-app.md](web-app.md) §7), and rewrites the Markdown-to-HTML stage of
`vulcan-core/src/html.rs`. Keeps the dynamic-content evaluators, `render_inputs`, the routed
`RenderCache`, `SelectionPlan`, the 9.41 publication binding, redaction and gate, the graph JSON
schema, the search query parser (`vulcan-core/src/search.rs`), and the web app's router,
live-update and store plumbing.

Decided with Eric (2026-12-17): **one shell, two modes**; the current static site builder may be
largely thrown away; every step gets adversarial review.

## 1. Problem

- **Correctness:** the renderer resolves links with its own path-keyed map (≈680 dead links in a
  Grimoire build); callouts, block references, highlights, image sizes, custom task statuses and
  Unicode heading slugs are missing or wrong; frontmatter tags corrupted bodies; tables were off
  until 2026-12-17.
- **Leaks:** the site renders through an unguarded renderer (embeds and Dataview lists publish
  excluded notes); `%%comments%%` reach search, excerpts and previews.
- **Scope:** the web app shows every note the reader may read; a vault whose wiki is a folder
  (Grimoire: `wiki/`, next to `scripts/`, `dotfiles/`, `archive/`) cannot say so.
- **Structure:** HTML spliced into Markdown and patched with string replaces; links resolved
  twice; three selection syntaxes; ≈3,200 lines of HTML, CSS and JS in Rust strings while the
  Svelte app reimplements the shell; hand-written schemas and TypeScript types.
- **Scale:** 600 notes produce 210 MB (the explorer inlined into every page, a 110 MB related
  file); one edit re-renders most notes; single-threaded.
- **Presentation:** no outline, weak search without hints or grouping, poor previews, no math,
  Mermaid or highlighting in the app, file names as titles, an odd page structure.

## 2. Sites

### 2.1 What a site is

A **site** is a named reader-facing presentation of a vault, built statically or served live.
(Not "view": that word already means Bases views, saved views and app views.)

```toml
[sites.wiki]
root = "wiki"                      # navigation scope; must contain home
home = "Home"                      # relative to root; required if root has no index.md/README.md
title = "Grimoire"
lang = "en"
selection = { exclusions = { query = "from notes where tags contains draft" } }   # a SelectionPlan; omitted = everything
permissions = "public-reader"      # audience ceiling for static builds and anonymous readers
dataview_js = "static"             # off | static | on (on: trusted vault, declared readers only)
properties = { show = ["status", "owner"], hide = ["review"] }
css = ["wiki/.theme/site.css"]
outside_links = "redact"           # redact | text (static only, §2.3)
remote_images = false              # load http(s) images in notes
[sites.wiki.publish]               # static targets; devices may override these keys only
deploy_path = "/grimoire/"
base_url = "https://example.org/grimoire/"
output_dir = "public"

[sites]
default = "wiki"                   # the site the live app opens; a device may override it
```

Definitions live in `.vulcan/config.toml` (synced; they bind permissions). Device configuration
(the vault's registration in `daemon.toml`, `site = "…"`) and CLI flags may override only
`[sites.*.publish]` (deploy path, base URL, output directory) and the default site; nothing a
device sets can widen what a site shows. `[site.profiles.*]` is replaced; `vulcan site migrate` converts one. Every
vault has an implicit site `all` (root = vault, no selection).

### 2.2 Universe and pages

Two sets, never conflated:

- **Universe** = what evaluators, embeds, backlinks, properties and previews may read.
  Static: the ceiling's readable notes ∩ root ∩ selection (= pages; a reader of static output can
  reach nothing else). Live: the **reader's own profile**; a site's `permissions` applies live
  only to anonymous readers (web-app.md M3).
- **Pages** = universe ∩ root ∩ selection: what has a URL and appears in the explorer, search,
  graph, tags, folder pages and feeds.

So in the live app a site is navigation scope, not authority: Eric opening Grimoire's `wiki`
site sees `wiki/` in the explorer and search, while a wiki page's query over `scripts/` or an
embed of `archive/x` still renders for him, and a link to `AGENTS.md` opens it under site `all`.
`selection` is evaluated under the ceiling (a graph clause never traverses notes the ceiling
hides). For a signed-in live reader, `selection` is evaluated under the reader's profile.

### 2.3 Link kinds

Each link target resolves to exactly one kind:

| Kind | Static | Live |
|---|---|---|
| `page` | link | link |
| `outside` (readable, not a page) | text, marked; `outside_links = "redact"` (default) drops the title too | link under site `all` |
| `redacted` (not readable, or 9.41 says redact) | `redacted` text per 9.41, no title, no URL | indistinguishable from `unresolved` |
| `unresolved` | text, marked | text, marked |

Page data never carries a URL or path for `outside`/`redacted`/`unresolved` targets in static
output, and nothing that distinguishes `redacted` from `unresolved` live. In static output a reader
can tell `redacted` (placeholder) from `unresolved` (the author's link text); that is accepted,
since the author's own text is shown either way.

**9.41 in sites.** Sites handle links themselves, so the gate's link rules
(`links_within_selection`, `embeds_within_selection`, `excluded_target_policy`, `keep_alias`) do
not apply to site builds; `outside_links` is the only link knob. `forbid_comments` is moot
(comments never render). The remaining gate rules (content checks, required properties) apply per
note; `on_pre_publish` hooks run in static builds only, never per live request. A note that fails
the gate is not a page; links to it become `redacted`, so one failure does not cascade.

### 2.4 URLs

- **Static:** root-relative to `deploy_path`, from the root-stripped vault path, NFC-normalized,
  case kept, every character outside RFC 3986 unreserved and `/` percent-encoded (`#`, `?`, `%`,
  spaces, non-ASCII), one directory with `index.html` per page (`/Architecture/Task%20System/`).
  A folder note (any `folder_notes` placement, including `X.md` next to `X/`) is the folder's page
  at `/X/`. Pages that collide under case-insensitive comparison are build errors listing both.
  A `permalink` property overrides a page's URL (validated: no `_vulcan`, no `..`, no collision).
  Redirects come from aliases (skipped and reported when two pages share one) and from a
  `redirect_from` property; redirects from Git rename history are opt-in
  (`publish.rename_redirects`), listed in the build report, and never for notes that were not
  pages under their old name. No `<base>` element.
- Everything generated lives under one reserved prefix, `_vulcan/`: data, search, assets, tag
  pages (`_vulcan/tags/<tag>/`), the search page (`_vulcan/search/?q=`); a note path starting
  with `_vulcan` is a build error.
- **Live:** keeps vault paths: `/app/<vault>/n/<vault path>`, folder pages
  `/app/<vault>/f/<folder>`, with `?site=<name>` when not the default; the site only scopes
  navigation. Hub posts and agents keep citing vault paths. Article hrefs are vault paths without
  the site; the client keeps the current site while navigating.
- `file://` viewing of static output is unsupported (data fetches fail); pages still read.
- Heading ids are Unicode slugs (lowercase, whitespace → `-`, punctuation dropped, duplicates
  `-1`, `-2`, a change from today's ASCII slugs), prefixed `h-` so they cannot clobber shell ids; navigation accepts both the raw
  Obsidian fragment (`#Heading Text`) and the slug. One function produces ids, outline entries
  and link fragments.

### 2.5 Attachments

An asset is published iff a page references it and the site's ceiling (static) or the reader's
profile (live) may read it, regardless of root and selection (which select notes, not files), at `_vulcan/files/<content hash>/<name>`. Unreferenced files under the root are not
published. SVG and HTML attachments are served with `Content-Disposition: attachment` live and
are published statically only as images inside `<img>` (never linked for direct opening) unless
the site definition sets `active_attachments = true`. `.base` and canvas embeds follow note rules.

## 3. Pipeline

One pipeline for static builds, the live app, `note get --mode html`, MCP `note_get` HTML,
`render --mode html`, and hub post bodies (fragment mode). Input: **(source text, note identity
or none, audience)**, never a path to re-read, so unsaved buffers and Yjs drafts can be previewed
later.

### 3.1 Parse once

The parser's output is an owned **document tree**, and eventually the indexer derives its rows
(links, tags, block refs, headings, chunks) from the same tree, so renderer and indexer cannot
disagree. This is staged: first the tree feeds the renderer, with a test that rows derived from
it equal the current parser's rows over every fixture vault; then the indexer switches once,
with byte-identical chunk text (or a stated re-embedding) and a scan-time budget. Byte offsets
stay those of the original source (comment removal keeps an offset map), since move-rewrite and
refactors consume them. Obsidian syntax is real nodes. Required passes, each with golden cases:

- **Comments** removed before block parsing with an offset map; `%%` inside code, math and URLs is
  not a comment; an unclosed `%%` hides to the end of the file; links inside comments keep their
  rows (origin `comment`, so renames rewrite them) but produce no reader-facing backlinks, graph
  edges or page data.
- **Callouts:** `[!type]`, `[!type]-`/`+` fold state, titles with inline content, nesting in
  lists and callouts, lazy continuation.
- **Block anchors:** at paragraph end, on list items (target = the item subtree), on the line
  after a table, quote or fence.
- **Highlights** pair `==` across sibling inline nodes, never in code or math.
- **Embeds:** inline in the source, block content in output (hoisted out of paragraphs); note,
  heading, block, image with size (`|100`, `|100x80`); heading and footnote ids namespaced per
  embed; depth and cycle limits.
- Wikilinks in tables with `\|`, in headings (slug from visible text) and footnotes; `[[a|b|c]]`;
  `$5 and $10` is not math.

### 3.2 Resolve

Links are resolved by the **indexer's resolver function** over the full index, called with
(source identity or none, raw target), so the target always equals `vulcan links` for scanned
notes (a test asserts this over the fixture vaults); the target is then classified by universe
and pages into a kind (§2.3). Resolving over the universe instead would silently retarget
`[[Foo]]` from a hidden note to a visible namesake. Fragments without a source (hub posts,
stdin) resolve as from the vault root. Links produced by query output and property values resolve
the same way.

### 3.3 Evaluate

Query blocks (dataview, dataviewjs, tasks, base) and embeds are evaluated by the kept evaluators
under the audience's guard, passed as a guard, not a profile name. `dataview_js = "on"` is
clamped to `static` when any reader may be anonymous or undeclared. Static builds pin one build
time as "now" and show "as of <time>" on time-dependent blocks. A block that fails shows readers a
neutral "this block could not be shown" and the build report or author the reason; `--strict`
fails.

### 3.4 Emit

The emitter writes HTML **escaped by construction** and allowlists URL schemes (http, https,
mailto, relative); untrusted subtrees (raw HTML, DataviewJS output) are parsed and sanitized as
balanced subtrees with ammonia; a whole-document ammonia pass is a test assertion, not a runtime
step. Block elements carry `data-line` source positions. Output: the article HTML and the page
data (§4). Obsidian class names (`callout`, `data-callout`, `internal-link`, `is-unresolved`,
`markdown-rendered`) are kept so CSS snippets mostly work.

### 3.5 Consistency with the index

A source is rendered only if its BLAKE3 equals the indexed hash; otherwise live serves the
previous render (or waits for the scan) and a static build scans first and aborts on mismatch.
Readability, tags and the 9.41 gate therefore always describe the text being rendered. The rule
applies to every note body read, embeds included. Exempt: a caller with write access rendering
its own text (an editor preview, a draft, `note get --mode html` and `render` without a daemon,
which read the file under the guard as today). Live readers wait up to 2 seconds for the scan,
then get the previous article, or "this note is being updated" when there is none. A static build
re-scans and retries a mismatching note up to three times, then fails naming it. Live public
sites apply the 9.41 gate per note.

### 3.6 Cache

- **Article** (HTML, outline, links, embeds, query block HTML) is cached under a key of: source
  hash, renderer version, vault config hash, site, the **audience key** (a hash of the resolved
  read rules of the audience: ceiling ∩ reader; not a profile name), and a **link digest**: every
  raw target → (kind, href, title, heading existence) and every embed dependency's hash, computed
  from the index before lookup. Files read during the render (today's `RenderInputs`) are added
  to the entry and checked on lookup. Renders that read the wall clock are cached only in static
  builds (one pinned "now" per build, part of the key). Profiles with policy hooks are never
  cached. Today's `RenderCache` (an in-memory LRU of 128 keyed by profile name and invalidated by
  any index write) is replaced: live keeps an in-memory LRU bounded by bytes; static builds keep a
  persistent cache under the output's `.vulcan-cache/`, bounded by size.
- **Context** (backlinks with rendered context, properties, tags, modified, local graph) is
  computed from the index per request live and in a cheap pass per build statically; it is never
  part of the article key.
- Blocks with queries depend on the store clock: re-evaluated when it moves, output compared by
  hash. Shared per-site data (tree, graph, tags, search) is per audience key live.
- Rendering is parallel: one renderer per rayon thread sharing an `Arc` note index (rquickjs
  runtimes are not `Send`). Live, one long-lived session per audience key (`NoteStoreSession`,
  retained JS universes), one change watcher fanned out to every client.

## 4. Page data

Generated JSON Schema and TypeScript types from the Rust types; versioned. Two parts:

- **Article:** `{v, id, url, title, aliases, html, outline [{level, text, id}], links [{href?,
  kind}], embeds, query_blocks [{id, html, deps}] (unstable until islands ship)}`.
- **Context:** `{backlinks [{href, title, context_html}] (capped, lazy remainder), properties
  (resolved, redacted, filtered by `properties.show/hide`), tags, modified (commit time or
  property, not mtime), local_graph}`.

Never in reader page data: diagnostics (static: build report; live: a separate field for callers
with write access), vault paths outside the page's own view-relative path, query source.
Per site, under `_vulcan/`: `tree/` (explorer, lazy per folder), `graph.json` (pages only, no
ghost nodes), `tags.json` (pages only), `search/` (§6). Nothing per site is inlined into pages (§5.1).

**Article header contract:** title = `title` property > first H1 > file name; a leading H1 equal
to the title is not repeated; properties collapsed by default; tags as pills; no prev/next; a
folder page is the folder note's body plus a child listing.

## 5. Shell

### 5.1 One frame, two mounts

- **Rust renders every static region once, for both modes:** the article, breadcrumbs, title
  block, properties, outline and backlinks. The page data carries them as region HTML; the static
  document places them into the grid, and the live app inserts the same HTML. No region is
  rendered twice in two languages.
- **Svelte owns only the interactive widgets:** explorer, search palette, graph, previews, theme
  toggle, hub frames and (later) the editor, mounted into empty slots. Static pages without
  JavaScript have the article, breadcrumbs, outline, backlinks and a plain-links explorer stub
  (Rust) and navigate by ordinary links.
- All behaviour on server HTML (copy buttons, callout folding, previews, Mermaid, heading anchors,
  table scroll boxes, scroll spy) attaches through one idempotent `enhance(root)` with cleanup,
  called on load, navigation, live update, previews and search preview.
- Static pages inline nothing but a page id; client navigation fetches the next page's data
  (regions and context) as JSON, on hover or touch start, with a concurrency cap; no viewport
  prefetch. Dates are formatted in Rust with the site's `lang` (no `Intl` dependency in regions).
- **Two Vite entries** sharing components, CSS and the contract: `static` (no hub, auth, SSE,
  editor; budget ≈40 KB gzipped before lazy search and graph, checked in CI) and `app`.
- **Frames:** `note` (three columns), `listing` (folder and tag pages, Work), `full` (graph, hub).
- Live updates replace changed blocks by a hash of their HTML without `data-line` (keeping scroll,
  open callouts, selection),
  not the whole article. An expired session shows a re-auth state that keeps the page; sign-in
  returns to the deep link with its fragment.

### 5.2 Layout and components (milestone 1)

Three-region grid; breakpoints ≈800 and 1200 px (right column under the article on tablets, the
explorer a drawer on phones); semantic colour tokens with light and dark themes applied by a tiny
blocking external script (no inline script); self-hosted fonts; tables scroll inside a focusable,
labelled box; shell CSS in a cascade layer; about twenty Obsidian variables (`--text-normal`,
`--background-primary`, …) aliased to the tokens; `theme-dark`/`theme-light` on `body`.

Components: explorer (ARIA tree with arrow keys, natural sort, folder-note titles, remembered
state, scoped to the site root), breadcrumbs, title block, outline with scroll spy, backlinks with
context, local graph from page data, link previews (hover delay, keyboard focus, dismissible and
hoverable per WCAG 1.4.13; touch just navigates), callouts as `<details>`, heading anchor links,
code copy, unresolved and outside link styling, a 404 page, tag and folder pages, theme toggle,
skip link, focus management and a route announcer, scroll restoration, reduced motion, print
stylesheet, a string table (English first) and dates through `Intl`.

Later: global graph, reader mode, stacked pages, social images, RSS and sitemap (static first),
canvas, interactive DataviewJS (sandboxed iframe), offline support (no service worker in
milestone 1).

### 5.3 Rendering choices

- **Math:** server-side MathML Core with the TeX in `<annotation>`; one math font loaded only on
  pages with math; unsupported macros render as source with an author diagnostic.
- **Code highlighting:** server-side `syntect` (pure-Rust regex backend, curated syntax set) with
  class output and CSS variables for both themes; skipped for very large blocks.
- **Mermaid:** bundled, loaded only on pages that contain it, rendered inside a sandboxed iframe
  (`sandbox="allow-scripts"`, its own document with its own style policy) that reports its height;
  prototyped before slice 7. Bases chart SVG is emitted with classes, not inline styles.
- Table alignment and image sizes are emitted as classes and attributes, never inline `style`.

### 5.4 Security headers

Live: CSP header `default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:
[https: when the site sets remote_images]; connect-src 'self'; frame-src 'self'; object-src
'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'` (`base-uri 'self'` keeps the
`<base href>` the live app is served with). Static: the same as `<meta http-equiv>` (which cannot
carry `frame-ancestors`) plus a `_headers` file that can. Remote images are off unless the site
definition enables them (they disclose readers' addresses to other hosts).

## 6. Search

- **One grammar:** the parser in `vulcan-core/src/search/parse.rs`, repaired in slice 4. Before
  it, `path:wiki/Arch` was an FTS syntax error, `-path:`/`-tag:` were ignored, two `tag:` or
  `path:` filters kept only the last, a filter-only query was refused, and `-[prop]` was an
  error. Filters are now expression nodes (negatable, combinable, quoted and slashed values,
  filter-only queries) and `path:` is a substring match as in Obsidian; the conformance corpus
  `tests/fixtures/search-conformance.json` pins each case (user guide: `docs/guide/search.md`). Operators: terms, phrases, `-`, `OR`, parentheses, `path:`, `file:`, `tag:`,
  `content:`, `line:`, `block:`, `section:`, `task:`, `task-todo:`, `task-done:`, `[prop]`,
  `[prop:value]`, `match-case:`, `ignore-case:`, `/regex/`. A site's scope is a note-set filter
  applied after parsing, never the user's `path:`. Each backend
  publishes a **capability list** (static: `_vulcan/search/manifest.json`; live: an API field);
  hints and completion show only supported operators.
- **Palette:** ⌘K / Ctrl-K, `/` outside inputs, and a visible search button. Empty input shows
  operator hints (click inserts) and recent pages. Plain text matches titles, aliases and headings
  instantly from an always-loaded title index (both modes), with full-text results below.
  Operators switch to query mode, with completion of tags, properties, values and folders; Tab
  accepts, Enter opens; parse errors show the parser's suggestions. Results group by note (at most
  three section hits each) with highlighted matches and a preview pane. Ranking: title and alias
  matches, then headings, then body BM25. Phones: full-screen palette, no preview, operator chips.
  `/search?q=` is a linkable results page.
- **Live:** FTS5 filtered to the site's pages, grouped by note server-side
  (`vulcan_core::search::grouped`); hybrid search when configured.
- **Static:** design after evaluating Pagefind's architecture (hash shards, per-page fragments);
  phrases by candidate verification against per-page text, not positions; property and negation
  filters over a pages-only table; regex hidden. Budgets: always-loaded bytes and fetches per
  query, checked at 1k and 10k notes. Comments and redacted text never enter any index.
- A shared **conformance corpus** (query → AST → expected note set on a fixture vault) runs in
  `cargo test` and Vitest.

## 7. Security tests

- **Deletion equivalence:** the output of a site over a fixture vault (static files and every live
  endpoint for an audience) equals the output over the same vault with every note outside the
  universe physically deleted, after one declared normalisation: the site uses
  `outside_links = "redact"`, and in the reduced build `unresolved` links render as `redacted`.
  Catches leaks, counts and existence oracles.
- Audience isolation: two readers with different profiles never receive each other's cached
  output.
- Strict-CSP run in Playwright failing on any console violation; a JavaScript-disabled run.

## 8. Contracts

| Kept | Changed | Dropped |
|---|---|---|
| `vulcan site build/serve` (`--site`), `note get --mode html`, MCP `note_get` HTML, `render --mode html`, graph JSON, web API endpoints | `[site.profiles]` → `[sites]` (`vulcan site migrate`); heading ids (Unicode, `h-` prefix) and markup classes in HTML output (noted in the changelog and skills; `HtmlRenderResult` gains a version); site reports; `site doctor` | the site shell partials and `site/assets.rs`, manifests, the old client search, `link_policy`, the frontend-bundle export mode, the separate preview server |

`note get --mode html` and MCP keep relative hrefs to vault paths. The `publishing-and-export`
skill and the static-sites guide are rewritten with the slice that changes the CLI.

## 9. Slices

1. **Fixes readers hit now** (in progress): index link resolution in the renderer, frontmatter
   corruption, `[[#heading]]` indexed as a tag, comment leaks, the unguarded site renderer.
2. **Sites as navigation scope in the live app** (implemented 2026-12-17): config, root, home,
   explorer and search scoped, implicit `all`, vault-path URLs. Grimoire's app shows `wiki/`.
   `[sites.*]` coexists with `[site.profiles.*]` until slice 8. As built: `config.local.toml`
   counts as device configuration (it may set only `[sites] default` and a defined site's
   `publish`), and a device default naming no shared site is dropped so the shared default
   stays; an invalid site definition (home or root escaping, a bad selection, a reserved name
   such as `all` or `default`) is dropped with a diagnostic, and a `default` naming no site falls
   back to `all`; roots and homes are compared in NFC, a leading `./` is dropped and a configured
   home matches regardless of case; a site's `selection` may have exclusions without clauses (it
   then starts from every note); seeds or excluded notes hidden from the reader are skipped, but
   one that names no single note fails the selection for everyone, and `vulcan doctor` reports
   it with roots that hold no notes and homes that are no note; a configured `home` the reader
   cannot open falls through to the lookup; `me` leaves out sites with no page for the reader;
   live events carry pages, readable notes outside the site, and page-set changes;
   `properties.hide` is display only; `active_attachments` (§2.5) is parsed with the other
   unused keys.
3. **Layout on today's API** (implemented 2026-12-18): grid, explorer, outline from existing
   headings, title rule, table boxes, article header contract, frames, phone switch. Playwright
   from here on (screenshots at 390/900/1400 px, light and dark, axe). As built: the title rule
   is `vulcan_core::note_title` (blank values count as absent; a `title` from the frontmatter
   counts when the index types it as text, a link or a date, and `note` reads its title from
   the index too, so page and explorer agree), and `h1_is_title` says the first H1 equals the
   title wherever it is, the app hiding it only when it starts the article and making any
   other article H1 an H2 under the title block's; `notes` also carries `folder_note`; a
   folder note alone in its folder stays an ordinary explorer row, and the site's root folder
   page stands in for a missing home; `enhance()` also marks up Obsidian callouts (`[!type]±`
   at the start of a quote, and GFM alert classes), since the renderer has no callout markup
   yet, and heading anchors are mouse affordances hidden from assistive technology (the outline
   is the keyboard's way to a section); a link into a folded callout opens it; the explorer
   shows 100 children of a folder at a time with a "show more" row; the drawer takes focus to
   the page's row and makes the page behind it inert; a focused title is not announced again;
   the system font stack, no self-hosted font yet;
   Obsidian variable aliases wait for slice 7. Sign-in for tests by a minted web session (§10
   item 8) is not built: the tests use a loopback listener without a token, which admits local
   callers as a connection to its vault.
4. **Search palette** (implemented 2026-12-18, live mode; static search is slice 8). As built:
   top-level filter conjuncts are evaluated to one note set within the readable notes before
   ranking and limits, and filters nested in `OR` or `-( )` are checked per candidate note; a
   query of exclusions only applies them per note (`-sync` lists notes without the word); a
   filter-only query returns one hit per note (notes with no indexed text are not found);
   words still meet within one indexed chunk, not anywhere in the note (a gap the corpus
   records); `tag:` matches nested tags case-insensitively while the CLI's `--tag` stays exact;
   `[prop:value]` keeps the equality semantics of `--where`; `path:` and `file:` are
   case-insensitive substrings; `task:`, `task-todo:` and `task-done:` are scopes like `line:`;
   scope and text operators reject filters inside them with a suggestion to move the filter
   out; unknown `word:` prefixes are text with a "did you mean" warning; unclosed quotes,
   brackets and regexes are closed leniently with a warning; parse errors carry character
   offsets. `block:` parses (blank-line paragraphs, list items not split) and `has:`/`property:`
   are accepted, but both stay out of the capability list. The web API's `search` answers grouped
   results (at most 2,000 sections considered, at most three per note, ranked title or alias,
   then heading, then body BM25; highlight ranges in UTF-16) while CLI and MCP search keep their
   chunk hits; `search/capabilities`, `search/complete` (from the site's readable pages only)
   and `search/titles` (cached per site, profile and store state) are new. The palette is an
   ARIA combobox over one listbox of `group`s; recent pages are kept in `localStorage` per vault;
   the preview pane uses `preview` and shows from 900 px; below 640 px the palette fills the
   screen with operator chips. The Vitest suite runs the corpus's parse half (operators used)
   against the client tokenizer in `web/src/lib/searchquery.ts`. After the adversarial review:
   queries are capped at 4,096 bytes, 64 nesting levels and 64 parts (nested parentheses had
   overflowed the stack); filter-only queries start from `documents`, so empty and
   frontmatter-only notes match; text exclusions are note-level everywhere except inside a
   scope; only uppercase `OR` is the operator, and lowercase `or` between terms warns; `/usr/bin` is
   text; `word*` is a prefix of two or more characters (`a*` is the word `a`, with a warning:
   a one-letter prefix expands to most of the index), which the palette adds to the word being
   typed; the hybrid fallback shows a fixed warning and hands the cause to the host's log; the title tier needs every term; grouped search
   ranks ids only, caches the ranking per (site, profile, query, store clock) and loads content
   for one page (uncached palette requests on 4,300 notes went from 0.7–1.8 s to 0.1–0.35 s in a
   debug build, cached pages about 15 ms); the shell is inert while the palette is open, focus
   returns where it was, IME composition keeps Enter and the arrows; recent pages are kept per
   vault, site and reader and pruned to readable pages; the client keeps the title index across
   opens for 30 s, per vault, site and reader. Not done: serving titles as cached bytes with an ETag (the web API has no
   request headers), opening a duplicate heading by its section id, and FTS narrowing for terms
   beside a filter inside `OR`.
5. **Document tree and emitter** in the parser, indexer rows derived from it, behind the existing
   APIs; golden suite; the resolver oracle; a categorised differential run over Eric's vaults
   (local script, counts only) with every class of difference signed off (implemented
   2026-12-25, the indexer switch staged after the sign-off). As built: the tree is
   `vulcan_core::parser::tree`, the emitter `vulcan_core::emit`; the tree parses with GitHub
   alerts off, so `[!NOTE]` is a callout like `[!note]`; a later `---` metadata block is a rule and
   a setext heading, as in Obsidian; a wikilink wrapped across lines names its target with spaces;
   Markdown images naming notes are embeds; `data-line` is 0-based and absent in embedded notes and
   query output; ids are `h-<slug>` for headings, `^id` for block anchors, `fn-<n>` and
   `fnref-<n>` for footnotes, with `e<n>.` after the prefix inside the n-th nested render; links
   are `internal-link`, `external-link` (`rel="noopener nofollow"`) or `internal-link
   is-unresolved`, tags `<a class="tag">` or `<span class="tag">`, table alignment `align-*`
   classes; `tel:` and `obsidian:` links render as text (the allowlist); raw HTML whose slots do not
   come back exactly once (a `<title>` or `<script>` turning them into text, an unclosed
   attribute) is sanitized one tag at a time; quotes, lists, emphasis and links nested deeper than
   64 merge into their parent. Dynamic content (queries, inline fields and expressions, base
   embeds) is evaluated as before and spliced into the tree as rendered nodes; one that cannot be
   placed shows as written with a diagnostic. `DocumentTree::rows` equals the parser's rows over
   every fixture vault (links in comments included); the indexer keeps the parser until the
   sign-off. The pipeline before the tree stays as `VaultHtmlRenderer::render_legacy` for the
   differential run (`vulcan-core/examples/shell_differential.rs`) and goes with it.
6. **Page data contract**, generated types, audience-keyed cache and sessions, deletion-equivalence
   tests on live endpoints.
7. **Remaining components** (previews, backlinks with context, local graph, highlighting, math,
   Mermaid, Obsidian variables).
8. **Static mode:** frame templates, `site build --site`, parallel cached builds, static search,
   redirects, `_headers`; delete the old builder.
9. **Live query islands.**

Each slice: its section reviewed adversarially before code, the implementation reviewed
adversarially before commit.

## 10. Decisions for slices 2 and 3

**Slice 2 (sites as navigation scope in the live app):**

1. Config as in §2.1; `selection` is a `SelectionPlan`, omitted = all notes under the root.
   `home` lookup: the `home` key, else `<root>/index.md`, `<root>/README.md`, `<root>/Home.md`,
   else the root's folder page. `permissions`, `css`, `dataview_js`, `outside_links`,
   `remote_images` and `publish` are parsed and validated but unused live until anonymous read and
   static mode.
2. The default site is `[sites] default`, overridable per device by `site = "…"` on the vault's
   registration in `daemon.toml`; without either, `all`.
3. Every wiki API endpoint (`notes`, `note`, `search`, `graph`, `tags`, `properties`, `preview`,
   the live stream) takes `site` and enforces it server-side; pages per (site, audience, store
   clock) are cached in the vault's session.
4. `me` lists each vault's sites (name, title, root, home, `properties` show/hide); the app shows a
   site switcher next to the vault switcher when a vault has more than `all`.
5. The current site lives in the route (`?site=`), so shared links keep it.
6. Following a link to a readable note outside the site shows it with a banner ("Outside
   *Grimoire*: open in All notes") and keeps the explorer on the current site.
7. Explorer and breadcrumbs strip the root from labels; URLs keep vault paths; hub posts resolve
   links under `all`.
8. Tag, property and graph counts are over the site's pages; `vault.changed` events are filtered
   to them.

**Slice 3 (layout on today's API):**

1. Components are Svelte (widgets) plus today's server HTML for the article; regions that §5.1
   moves to Rust stay client-built until slice 7 replaces them, and are written to be replaceable
   (no logic beyond presentation).
2. Outline: `note` returns the renderer's `headings` (DOM ids); the outline reads them.
3. Titles: `notes` and `note` gain `title` (title property > first H1 > file name) and
   `h1_is_title`; the client hides a leading H1 equal to the title.
4. Table scroll boxes, copy buttons and heading anchors via `enhance()` on today's HTML.
5. Folder pages: route `/app/<vault>/f/<folder>`, endpoint `folder` (the folder note's body per
   the vault's `folder_notes` convention, else none, plus the child listing).
6. Frames: notes `note`; folder, tags, properties, search results `listing`; graph and hub
   `full`. Breakpoints 800 and 1200 px.
7. Phone switch: Wiki · Hub, until hub slice S2 adds Needs me.
8. Playwright joins `web/` devDependencies with a fixture vault under `web/e2e/fixtures/`; the
   tests read the app as the loopback listener's connection, and sign in for real through a local
   IndieAuth test issuer against a named remote behind HTTPS (no minted sessions, so no
   `vulcan daemon web-session mint`; [web-app.md](web-app.md) §10); screenshots at 390/900/1400 px in light and dark, axe checks, a CI job; the
   string table starts with the first component.

## 11. Settled questions

1. **Static embeds (Eric, 2026-12-17):** static output contains only the site's pages; links to
   anything else follow `outside_links` (default `redact`), and embeds of non-pages render as
   unavailable. `outside_links = "text"` lets private sites show titles.
