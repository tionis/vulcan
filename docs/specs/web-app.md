# Web app

Status: milestone 1 implemented, 2026-12-17. Replaced the page at `<endpoint>/hub`
(`hub_web.html`, a single hand-written page, removed; the path now redirects into the app) with one web application that is both the vault's wiki and its agent
hub, and updates live. It realizes roadmap Phases 13, 14 and 16 in a new order (§9) and settles
what they left open. Eric's decisions of 2026-12-17 are marked **Decided**; choices this spec
makes in their light are marked **Vulcan decision** with the reason.

## 1. What it is

A person opens one address and gets their vault as a wiki (rendered notes, search, backlinks,
graph, tags, properties) and the hub (inbox, threads, questions, scheduled posts, subscriptions,
and for operators the request log, connections and webhooks), all in one shell. Whatever
changes, a note edited in Obsidian, a post from an agent, a sync that lands, appears without a
reload. Later milestones add editing with several people and agents in the same note at once,
and a public read mode.

**Principles:**

- **The vault stays canonical.** The app reads through the same services as the CLI and the MCP
  tools and writes through the same workflows; it keeps no data of its own. Live co-editing
  state (§6) is a transient layer flushed to the `.md` file, never a second store.
- **One renderer.** Note HTML comes from the shared render pipeline (`vulcan-core::html`,
  `vulcan-app::site`) used by `note get --mode html` and `vulcan site build`, so a note looks
  the same in the app, the static site and the CLI.
- **Same authority as everywhere else.** A signed-in person acts under a permission profile, as
  an MCP connection does; the app adds no second authorization model.
- **Works on the existing listener.** The app is served by the named MCP listener that already
  terminates IndieAuth sign-in behind the HTTPS proxy, next to `/mcp`, `/events` and the hub API.

## 2. Stack

**Decided:** a TypeScript single-page app, compiled into the `vulcan` binary.

**Vulcan decision:**

- **Svelte 5 with Vite.** Small bundles and fine-grained reactivity suit a UI that is mostly
  live lists and documents; no virtual DOM to reconcile on every event. Solid would do as well;
  React's runtime and ecosystem weight buy nothing here.
- **CodeMirror 6** for every editor and source view (the note editor, the hub's compose and
  reply boxes, raw-source views); the Yjs binding of §6 targets it.
- **Graph:** a canvas force layout over the graph JSON the static site already emits
  (`assets/graph.json` shape), so the site and the app read one schema.
- **Source:** `web/` at the repository root (`package.json`, `src/`, `vite.config.ts`), its own
  lint, type check (`svelte-check`) and unit tests (Vitest).
- **Embedding:** `vulcan-daemon` embeds `web/dist/` at compile time. When `web/dist/` is missing,
  the build embeds a one-page notice saying the app was not built, so `cargo build`,
  `cargo test` and `cargo clippy` keep working without Node. CI builds `web/` before the Rust
  jobs that package or test the served app, and every release builds it.
- **Pinned toolchain:** Node and the package manager are pinned (`web/package.json`
  `packageManager`, `.node-version`); the lockfile is committed; no network access at runtime.

## 3. Serving and addresses

Under the listener's endpoint (`<endpoint>`, e.g. `https://grimoire.example/mcp`):

| Path | What |
|---|---|
| `<endpoint>/app/` and below | The app's static files; any other path below it serves `index.html` (client routing) |
| `<endpoint>/app/api/…` | The wiki API (§4) |
| `<endpoint>/hub/api/…` | The hub API, unchanged (programs and service tokens use it) |
| `<endpoint>/app/live` | The live stream (§5) |
| `<endpoint>/hub` | Redirects to `<endpoint>/app/hub` |
| `<endpoint>/hub/login`, `/hub/logout` | Kept; the app's sign-in and sign-out use them |

Client routes carry the vault, so a link names what it shows on a remote serving several:
`/app/<vault>/` (home note), `/app/<vault>/n/<note path>`, `/app/<vault>/search?q=`,
`/app/<vault>/graph`, `/app/<vault>/tags/<tag>`, `/app/<vault>/hub/…`, and for note management
`/app/<vault>/new` and `/app/<vault>/m/<note path>`, for history `/app/<vault>/h/<note path>`
and `/app/<vault>/changes`, and for operators `/app/<vault>/admin/vaults` and
`/app/<vault>/admin/health` (§7).

Wiki routes also carry the site they show (`?site=<name>`, left out for the vault's default
site; [wiki-shell.md](wiki-shell.md) §2.4). A site only scopes navigation: note routes keep vault
paths, links in rendered notes are vault paths without the site, and the client keeps the current
site while following them. Hub routes have no site.

- **Session:** the hub's web session (IndieAuth sign-in, 12-hour `HttpOnly`, `SameSite=Strict`
  cookie) is widened in scope from `<endpoint>/hub` to `<endpoint>`, and named
  `vulcan_web_session`. A change is a JSON `POST` whose `Origin`, when sent, is the listener's.
- **Content security policy:** `script-src 'self'`, `style-src 'self'`, `connect-src 'self'`,
  `img-src 'self' data:`, no framing. Assets are hashed by Vite and served immutable; `index.html`
  is never cached.
- **Bearer tokens** (OAuth grants, service tokens) are accepted on the APIs and the live stream
  too, acting as their grant, so programs can use what the app uses.

## 4. People and authority

**Decided:** sign-in stays IndieAuth; Phase 17 is not a prerequisite.

**Vulcan decision:**

- People are the vault's `[hub.humans.<name>]` entries, whose `me` is their IndieAuth identity
  (unchanged; the table keeps its name so existing configs stay valid).
- `[hub.humans.<name>] profile = "<permission profile>"` bounds what that person reads and
  writes through the app, and what they do in the hub through any transport (agent-hub spec,
  "A person's authority"). It is capped by the named remote's ceiling profile, like an OAuth
  grant. Unset, the remote's default profile applies: the same authority that person gets by
  approving an OAuth grant for themselves, so the app gives nobody more than they could already
  obtain.
- Operators (`[hub.roles] operator`) additionally see the admin views (§7).
- Every read goes through the profile's read paths: a note outside them is absent from the
  tree, search, backlinks, graph and rendered embeds alike, and transclusions of it render as
  unavailable, exactly as for an MCP connection.

## 5. Live updates

**Vulcan decision:** one server-sent event stream per open tab carries everything that changes;
the browser sends changes with ordinary JSON requests. SSE needs nothing the listener lacks (it
already streams `/events`), survives proxies, and reconnects with `Last-Event-ID`. WebSocket
arrives with co-editing (§6), whose sync protocol is bidirectional and binary.

`GET <endpoint>/app/live?vault=<id>` (`text/event-stream`), events as JSON:

- `vault.changed`: `{paths: [{path, change}], generation}` (`change` is `added`, `modified` or
  `deleted`), sent once the index has taken the change in, so a refetch sees the new state. The
  stream compares the index's documents and hashes each second, so it works on a standalone
  listener as on the daemon, whoever changed the file. Paths outside the caller's read paths
  are left out, and a change only to those sends nothing. With `&site=<name>` (the vault's
  default site when absent; an unknown site is 404) `paths` holds changed notes that were or are
  pages (so a note leaving the site is seen to go) and other readable files; changed readable
  notes that are not pages come in `outside` (a page may embed one, or the app may have it open);
  and `site: {joined, left}` names the notes that joined or left the pages, whatever moved them
  (an edit to another note, a changed selection, a changed profile). The site's definition is
  read again on every poll; when the site is gone or its pages cannot be worked out, the stream
  sends `closed` (`site_changed`) and the client reads again.
- `hub.event`: a hub feed event, as in the push feed (`GET feed`), for the signed-in person;
  its event id is the hub position.
- `hub.unread`: `{unread}`, first when the stream opens and then when it changes.
- `sync.status`: `{state, phase, detail?}`, the vault's sync state when it changes, first as
  soon as it is known: `state` is `idle`, `syncing`, `error` or `paused`, `phase` the sync
  engine's own state (`fetching`, `conflicted`, …), and `detail` what the engine says about it,
  only for a profile with Git access. It comes from the process's sync host (the daemon's
  supervisor, or the running daemon or its job ledger for a separate `vulcan mcp`), so a vault
  Vulcan does not synchronize sends none.
- `presence` (§6): `{path, people: [{name, color, mode}]}` when someone joins or leaves a
  co-edited note the reader may read (checked against the document's live text, so a tag that
  hides the note hides its presence); an empty list once for a note that turned hidden. A new
  stream reports every co-edited note again.
- `closed`: `{reason}`, when the session ends or the person's profile changes; the client
  reconnects and so re-reads under the new authority.
- A comment line every 5 seconds keeps proxies from closing the stream and lets the daemon
  notice a client that left.
- Waiting streams count against the daemon's stream limit (128), not its request limit (64);
  a full stream limit answers 503 with `Retry-After: 5`, and the client opens the stream again
  after 5 s, doubling with each failure up to a minute.

The caller is authenticated like the API (§8): a signed-in person, or a bearer connection,
which gets `vault.changed` only.

The client keeps a cache of what it fetched (notes, lists, threads) and refetches or patches the
affected entries on each event; nothing on screen polls. On reconnect it resumes from its last
event id. The hub resumes after that position; vault changes are not kept between
connections, so a resumed stream opens with `reset`, and the client refetches what is on
screen.

## 6. Co-editing (milestone 2)

**Decided:** Yjs, with `yrs` on the server. The design, its two adversarial reviews and the
implementation notes are [`docs/design/web-coediting.md`](../design/web-coediting.md); this
section is the contract that settled.

**Vulcan decision:**

- **One document per open note per process**, held by the listener (the daemon's named
  listener or `vulcan mcp --transport http`) while anyone edits it: one root `Y.Text` named
  `content` holding the whole file, frontmatter included, as UTF-8 text without a byte-order mark
  and with `\n` line breaks (the file's own style is put back on every write). Each document has
  an **epoch**, a ULID naming one Yjs history; a client syncs only with the epoch it holds.
- **Endpoint:** `GET <endpoint>/app/collab?vault=<id>&path=<note>[&epoch=<ulid>]` with
  `Upgrade: websocket`, authenticated like `/app/api` (§4, §8). Whenever `Origin` is present it
  must be the listener's own, in every auth mode; a session cookie without `Origin` is refused.
  A refusal is plain JSON before any upgrade: 401, 404 for a note that is missing or hidden (the
  same answer), 403 for a foreign origin, 409 `not_coeditable` (over `[web]
  collab_max_note_bytes`, 1 MiB by default, not UTF-8, or not a note), 503 with `Retry-After`
  at a limit. A plain GET of the same address answers the refusal a join would get, else 426:
  a browser cannot read why an upgrade failed, so the client asks this way.
- **Protocol:** y-protocols frames (sync step 1, step 2, update; awareness; query awareness)
  plus Vulcan's JSON messages under type `100`: `hello {epoch, mode, reason?, holder?, path,
  maxBytes, settled, flushed?}` first on every connection, `ack {clocks}` per client id once the
  update is in the update log, `status {saved, flushedAt?, error?}` (also right after `hello`),
  `ping`/`pong` every 10 s, and `closing {reason, retry}` before a deliberate close. Neither side
  syncs before `hello` settles the connection `fresh` (no epoch asked for: start empty),
  `resume` (the same epoch) or `stale` (an epoch the server no longer has: nothing syncs, and
  `flushed` says whether its text reached the file). y-websocket is not used: Vulcan's provider
  (`web/src/lib/collab/provider.ts`) holds local edits until it has answered the server's sync
  step 1, reconnects only when `closing.retry` says so (after 30 s without a frame, and with a 1 s
  to 60 s backoff otherwise), and is the only client the gate was designed for. A reader
  (`mode: "read"`) applies the document and sends nothing but presence; the server applies
  nothing else from it. A connection that gets no document (`epoch: ""`: `not_open` for a
  reader when nobody edits the note, `held` when a HedgeDoc share, an editor's live session or
  another listener holds it, naming only the holder's connector and kind) is closed after
  `hello`, and the client shows the rendered note until `presence` says a document exists.
- **Presence:** awareness carries cursors and selections as Yjs relative positions; the server
  overwrites each entry's `user.name` (the person, or the connection's client name) and
  `user.color` (from a fixed palette by the name), and `presence` on `/app/live` (§5) lists who
  is in each note.
- **Flush:** the document is written to the `.md` file through the ordinary note-write workflow
  (permission check, plugins, mdbase, attribution, the auto-commit policy) 2 s after the last
  change, at most 30 s into continuous typing, 5 s after the last editor left (that flush
  commits), on shutdown, and before a move or delete. It runs under the most recent contributor
  who may still write the note; a refused flush keeps the text and is retried, and editors see
  why in `status`.
- **Outside changes:** a change to the file from elsewhere (Obsidian, sync, an agent's
  `note_patch`, a connector route) is seen within 250 ms (a hash every 2 s catches same-size
  writes) and merged into the document line-aware against the text both last shared, so open
  editors see it arrive as an edit and nobody's typing is lost. The document is a
  `LiveDocument` (`vulcan-app::integrations::live`), and the note is claimed in
  `integrations::sessions` like a HedgeDoc share, so a note shared to HedgeDoc is read-only in
  the app while that share lasts, and vice versa. A Vulcan move or delete asks the holder to
  flush first (`flush_rekey`), and open editors follow the note to its new path. A rename made
  outside Vulcan is followed the same way when, within a 10 s grace, exactly one note holds the
  document's last flushed text (matched by size and hash). A file that disappears otherwise
  makes the document an **orphan**: read-only, still holding its text,
  until someone recreates the note at its path with exactly that text ("Recreate here"), which
  makes it the note again, or it becomes a recovery record.
- **Agents in the room:** an agent's note write to an open note is an outside change; reads and
  `expected_hash` see the file, which lags open editors by up to the quiet period.
- **Crash recovery:** each epoch's Yjs update log is kept in device-local state, never synced;
  an editor's update is acknowledged only once logged, so a crashed or killed listener recovers
  every acknowledged edit and resumed clients send the rest. The log is compacted after each
  flush and deleted when the epoch ends; text that cannot reach its note becomes a recovery record
  (`vulcan web collab recoveries`, `vulcan doctor`). See the design's §6.6 and §18.
- **The editor** (`/app/<vault>/e/<note path>`, the note view's Edit action; roadmap 14.1):
  CodeMirror 6 with y-codemirror.next's sync and Yjs undo (undo reverts only your own edits),
  the Markdown language, and the status line (saved, saving, offline with the number of
  unacknowledged changes, read-only and why, a refused flush and its reason). It keeps editing
  through disconnects and merges on reconnect; a copy that cannot be merged any more (a `stale`
  connection with edits the server never acknowledged, or whose old epoch did not reach the
  file) is offered as "Save my version as a copy" (`<name> (offline copy <date> <time>).md`
  through the create route) or "Discard"; a stale copy with nothing to lose reloads by itself.
  Nothing is kept in the browser across a reload, so the page warns before closing with
  unacknowledged edits. The app's CSP holds: the editor runs in a shadow root, where CodeMirror's
  styles are constructed style sheets, and peer colors are classes per palette entry.
- **Editor assistance** (roadmap 14.1, the `editor/*` routes of §8): completion through
  CodeMirror's autocompletion over `editor/complete`, asked only where the server completes
  something (inside `[[…`, after a tag's `#`, an inline field's `[`, anywhere in the frontmatter;
  Ctrl-Space asks anywhere), the server's ranking shown as is; a **Preview** toggle rendering the
  shared text through `editor/preview` 350 ms after typing pauses, beside the editor or below it on
  a narrow window (the rendered HTML is the wiki's sanitized HTML in the page, like a note's); and
  a **Properties** form over the frontmatter, typed by `editor/properties`. The form reads scalars
  and lists of scalars (`web/src/lib/collab/frontmatter.ts`) and turns each edit into the smallest
  change to the `content` text, applied as one Yjs transaction, so it merges with typing, reaches
  every editor like a keystroke and is undone by Yjs undo; values it cannot edit (maps, block
  scalars) are shown raw and never rewritten. Preview and form are only asked for by an editor
  that may write the note.
- Replaces the Automerge plan of roadmap 14.1 and 16.5. rpg-engine's Automerge documents are a
  different system and stay so; nothing crosses between them.

## 7. Views

**Milestone 1 (read and hub):**

- **Shell** ([wiki-shell.md](wiki-shell.md) §5.2, slice 3): a three-region grid of explorer,
  article and a side column (outline, backlinks, links, local graph, history); from 1200 px the
  three sit side by side, from 800 px the side column moves under the article, and below 800 px
  the explorer is a drawer opened from the header and the header shows a **Wiki · Hub** switch.
  Frames: notes use `note`; folder, tag, property and search pages `listing`; graph and hub
  `full` (no explorer). Vault switcher (on a remote serving several), site switcher next to it
  (when the vault defines a site besides `all`), search button, the hub's unread count, sign-in
  state, and a theme toggle (auto, light, dark) over semantic colour tokens applied before the
  first paint by the external blocking script `theme.js` (the CSP allows no inline script);
  the system font stack; a skip link, focus moved to the new page's title after client
  navigation (the route announcer speaks only when focus lands elsewhere), scroll restored on
  back, forward and reload, reduced motion respected, a
  print stylesheet; `/` and Ctrl+K (Cmd+K) open the search palette; every string from one
  English table (`lib/strings.ts`),
  dates through `Intl`.
- **Explorer:** an ARIA tree of the site's pages (one row in the tab order; arrow keys, Home,
  End, `*` and type-ahead), naturally sorted by title, folders named by their folder note and
  opening their folder page, open folders remembered per vault and site (folders that are gone
  forgotten), the current page's folders opened when the page changes; a folder shows 100
  children at a time and a "show more" row. On phones the drawer takes focus to the page's row,
  the page behind it is inert, and rows and chevrons are at least 32 px touch targets.
- **Note:** breadcrumbs to folder pages; the title block of the article header contract
  (wiki-shell.md §4): the title (`title` property, else first H1, else file name) once, a
  leading H1 equal to it left out, tags as pills, the date of the last commit, properties folded
  away (the site's `properties` show and hide apply); the rendered note (callouts, embeds,
  math, Mermaid, code highlighting, Dataview and Bases results as the renderer produces them)
  enhanced in the browser by one idempotent `enhance(root)` with cleanup: tables in focusable,
  labelled scroll boxes, copy buttons on code, heading anchor links, Obsidian callouts marked up
  and foldable when they say `-` or `+` (a link to a heading inside a folded one opens it);
  links within the note point at the page; article H1s under the title block become H2s;
  unresolved links styled; an outline from the renderer's headings with scroll spy; backlinks and outgoing links, local graph, hover
  previews of links, the note's recent history.
- **Folder pages** (`/app/<vault>/f/<folder>`): the folder note's body, when the folder has one
  among the site's pages, then its folders and pages; the site's root folder page stands in for
  a site without a home note. A missing note, folder or address shows a 404 page.
- **Search:** a palette (`docs/specs/wiki-shell.md` §6): an ARIA combobox that matches titles,
  aliases and headings at once from the title index, runs full-text queries in Obsidian's search
  syntax (`docs/guide/search.md`) with completion of operator values, shows parse errors with
  the parser's suggestions, groups results by note with highlighted matches, and previews the
  active page on wide screens; on phones it fills the screen with operator chips and no preview.
  `/app/<vault>/search?q=` is the linkable results page; hybrid search where configured.
- **Graph:** the global graph, filterable, clicking through to notes.
- **Canvas** (`/app/<vault>/c/<path>`, roadmap 18.5): a JSON Canvas drawn read-only in the
  `canvas` frame (the explorer, no width limit). Nodes sit at their positions on a surface
  fitted to the canvas once (reloads after live changes keep the reader's view); dragging pans
  (from 4 px of movement, so clicks on links still follow them), Ctrl or Cmd with the wheel (a
  pinch) zooms about the pointer, the wheel alone pans except over a card whose content
  scrolls, and with the surface focused the arrow keys pan, `+` and `-` zoom and `0` fits;
  buttons zoom and fit too. Groups lie beneath, labelled above their top edge, with their
  background image when readable; edges are SVG cubic curves between side midpoints (the
  facing sides when the canvas names none) with arrowheads and HTML labels; the other nodes are
  drawn over them in the file's order. Text nodes show the server's rendered Markdown with
  `enhance()`; file nodes a note's title (and heading) linking to it over the start of it, an
  image, a link to another file or canvas, or "Not available"; link nodes the host with its
  initial in place of a favicon (the CSP loads no image from elsewhere), linked in a new tab
  only for `http`, `https` and `mailto`. Presets `1` to `6` are the theme's
  `--canvas-color-N` tokens in light and dark; hex colours are used as written. Canvases are
  rows of the explorer among their folder's notes, marked "canvas".
- **Drawing** (`/app/<vault>/d/<path>`, roadmap 18.8.3): an Excalidraw drawing (a `.excalidraw`
  file or a `.excalidraw.md` note) drawn read-only in the `canvas` frame on the canvas view's
  pan and zoom surface (the `PanZoom` component: the same fitting, dragging, wheel, pinch,
  keyboard and buttons), over the drawing's background colour. Elements are drawn in scene
  order as one SVG: rectangles (with Excalidraw's proportional and adaptive corner radii),
  ellipses, diamonds, lines and arrows (smoothed when rounded, closed lines filled) with their
  arrowheads (`arrow`, `bar`, `dot`/`circle`, `triangle`, `diamond` and the outline forms),
  freehand strokes as smoothed lines, text in its wrapped lines aligned as written, frames
  with their names above, and images; opacity, rotation, stroke width and dashed or dotted
  strokes are kept. Only plain colours (hex, `rgb()`, `hsl()`, named) from a drawing reach the
  page. Element links are links laid over their elements with a badge in the corner: notes,
  canvases, drawings and files open in the app, `http`, `https` and `mailto` addresses in a
  new tab; a target the reader cannot follow shows a muted "Not available" badge and no link.
  `.excalidraw` drawings are rows of the explorer marked "drawing"; a `.excalidraw.md`
  drawing is a note, and its note page links "View the drawing".

  *Vulcan decision: plain SVG, not Excalidraw's renderer.* The view does not embed
  Excalidraw's React component or rough.js: strokes are clean instead of hand-drawn
  (`roughness` is ignored), hachure and cross-hatch fills are line patterns at rough.js's
  hachure angle (zigzag is drawn as hachure), freehand strokes are smoothed lines of even width
  instead of pressure outlines, Excalidraw's fonts are replaced by local font stacks (Virgil and
  Excalifont by a handwriting stack ending in `cursive`, Cascadia and Comic Shanns by
  monospace, the rest by the system sans-serif), image crops are not applied, and children are
  not clipped to their frames. This keeps the app small, loads no fonts or scripts from
  elsewhere, and draws every element a reader needs to read the drawing; embedding the editor
  is 18.8.4's question.
- **Tags and properties:** browse by tag and by property value.
- **Hub:** everything today's page does (inbox, open questions, threads with reply and resolve,
  compose, scheduled posts with send-after and cancel, subscriptions), rebuilt in the shell and
  fed by the live stream instead of polling; posts link the notes and requests they cite.
- **Operators:** the request log, connections (rename, revoke, new service tokens), webhooks
  with delivery state, and the vault's sync and index state (the operator views below).

**Milestone 2 (write):** the note editor with co-editing (§6) and a live preview, wikilink and
tag completion from `vulcan-app::editor::completion`, a properties form, create, move and delete
with link-rewrite and broken-link previews, history and diff, inbox capture.

Note management (built): **New** in the header (`/app/<vault>/new`, `?folder=` the folder of
the page shown) holds the create form (folder, name, template, text; the path it will get shown
as typed) and the inbox capture; a note's **Move or delete** link (`/app/<vault>/m/<path>`)
holds the move form, whose preview lists every link the move rewrites in notes the reader can
read and which moves only to the destination previewed, and the delete, previewed on opening with
the links it leaves broken and sent with the content hash read, so a note changed since is not
deleted. A refusal shows the server's reason in place.

History and diff (built): a note's **History** link (`/app/<vault>/h/<path>`, also "All" by the
side column's recent history) shows its uncommitted change as a side-by-side diff, the timeline
of commits that changed it page by page (followed across renames, a withheld message shown as
hidden), each commit's changes, a compare form for any two versions or a version and the file
now, and restore, previewed first and sent with the content hash read. `/app/<vault>/changes`
lists the readable files with uncommitted changes, each note linking to its history. The app
works out the diff from the two sides the server sends (`web/src/lib/diff.ts`: Myers over
lines, unchanged runs folded to three lines around a change).

**Milestone 3 (wiki mode and admin):** public read mode with an explicit public profile, theming
(per-vault tokens, logo, header and footer), server-rendered first paint for links shared outside,
daemon administration (vaults, tokens, health).

Operator views (built, roadmap 13.2): an operator of the vault (`[hub.roles] operator`) finds
**Operator** in the header and the folder menu. `/app/<vault>/admin/vaults` lists each vault of
this listener they operate with one status (online, syncing, indexing, an error and its cause, or
paused, offline and unindexed, which need a look), its sync state and conflicts, its index and the
last sync attempt; `/app/<vault>/admin/health` shows the daemon (running, uptime, resident memory,
services), this listener (version, uptime, memory, whether it runs inside the daemon, MCP
sessions), the watcher components of the operated vaults with their restarts, and their newest
errors. Both refresh every 10 seconds while the tab is visible, and say when no daemon answers.
Tokens are made in the hub's Connections: a name, a profile among those within the remote's
ceiling, and a lifetime of a day to a year; the token shows once with a Copy button and leaves the
page with **Done** (it is never stored in the browser), and revoking one is immediate. Registering
and removing vaults and editing their configuration from the browser are not built: they wait for
Eric's decision, since `daemon.toml` is the device's declarative manifest (roadmap 10.12).

## 8. API

The wiki API returns what the CLI's `--output json` returns for the same request, as the hub API
returns MCP results; errors are `{"error": {"code", "message"}}` with an HTTP status.
Milestone 1:

- `GET app/api/me`: `{signed_in, subject, vaults: [{id, human, profile, operator,
  default_site, sites}], sign_in, version}`. A vault whose person has a profile beyond the
  ceiling is listed with an `error` instead. A single-vault listener's vault has the id
  `default`; a named remote's are its wiki ids. `sites` lists the vault's sites, `all` first,
  each `{name, title, root, home, properties: {show, hide}}` (`home` among the site's pages for
  this reader, `null` when there is none); a site with no page this reader may read is left
  out, so a reader does not learn of a site it cannot see into, and one whose pages cannot be
  worked out is listed without a home. `default_site` is the one the app opens
  (`[sites] default`, a device's `site = "…"`, else `all`); the `home` that `notes` returns
  wins over this one once loaded.

Every read goes through the reader's **universe**: the notes the profile's read rules admit,
with `tag:` rules checked against the index and, for a profile with a policy hook, the notes the
hook lets it read (one hook call per note per listing, so such profiles are slower). Listings,
links, backlinks and the graph are judged by membership in it, so they agree with single-note
reads.

Every wiki read below takes `site=<name>` (the vault's default site when absent; an unknown site
is 404) and the server enforces it ([wiki-shell.md](wiki-shell.md) §2.2, §10): listings (`notes`,
`search`, `graph`, `tags`, `properties`) cover the site's **pages**, the notes of the universe
under the site's root that its `selection` picks (a graph clause never passes through a note
outside the universe), and their counts are over the pages. When the pages cannot be worked out,
a listing is 500 `site_selection_failed` with a generic message (the detail can name notes the
reader cannot read; the host logs it and `vulcan doctor` reports it). Single-note reads (`note`,
`preview`, `history`, `files`) stay bounded by the universe alone, so a page's links, embeds,
backlinks and queries reach everything the reader may read; `note` and `preview` say
`outside: true` for a readable note that is not a page (`null` when the pages cannot be worked
out), and the app shows it with a banner ("Outside *Grimoire*: open in All notes", a link that
names `site=all`) while the explorer stays on the site. Universes and pages are cached per vault,
profile, site and store clock by a listener for every vault it serves (never for a profile with
a policy hook), else computed per request.

- `GET app/api/<vault>/notes`: the site's readable pages' paths, filenames, aliases, `title`
  and `h1_is_title` (as for `note`) and `folder_note` (the folder the note is the folder note of
  by the vault's `folder_notes` convention, else `null`), with
  `site: {name, title, root, home, properties}`; the folder tree (starting at the site's root,
  labels without it) and link completion are built from it in the browser. `canvases` lists the
  site's canvases and drawings as `canvas` does, for the explorer.
- `GET app/api/<vault>/canvas`: `{canvases: [{path, title, kind}]}`, the indexed JSON Canvas
  files (`kind: "canvas"`, `title` the file name without `.canvas`) and `.excalidraw` drawings
  (`kind: "drawing"`, `title` without `.excalidraw`) under the site's root the profile may
  read, by path. `.excalidraw.md` drawings are notes and listed as notes.
- `GET app/api/<vault>/canvas/<path>` (the path percent-encoded as for `files`): one canvas
  parsed by `vulcan_core::canvas::parse_canvas` (roadmap 18.1): `{path, title, site, nodes,
  edges}`. `nodes` keep the file's order (its z-order), each with `type`, `id`, `x`, `y`,
  `width`, `height`, `color` (a preset `"1"` to `"6"` or hex) and its type's fields: a text
  node's `text` and `html` (rendered as notes are, with app links); a file node's `file`,
  `subpath` and `ref`; a link node's `url`; a group's `label`, `background`,
  `background_style` and `background_href` (when the reader may read the image). `ref` is
  `{status: "note", path, title, heading, href, html, truncated, outside}` for a note of the
  reader's universe (`html` the `preview` of it, or of the heading `subpath` names),
  `{status: "file" | "canvas" | "drawing", path, title, href, media_type, image}` for another
  readable file (a canvas's `href` is its canvas route, a `.excalidraw` drawing's its drawing
  route), and `{status: "unavailable"}` for a file that is
  missing or the reader may not read, alike, so a canvas does not reveal which hidden notes
  exist (absence is the API's rule everywhere; roadmap 18.7 follows it).
  `edges` are `{id, from_node, from_side, from_end, to_node, to_side, to_end, color, label}`,
  ends defaulting as the spec says (`none` at `from`, `arrow` at `to`). A canvas outside the
  read paths, missing, or not a `.canvas` path is 404; one that does not parse is 422
  `invalid_canvas` with the first problem and where it is. Links to canvases in rendered notes
  point at the canvas route.
- `GET app/api/<vault>/excalidraw/<path>` (percent-encoded as for `files`; roadmap 18.8.3): one
  Excalidraw drawing read by `vulcan_core::excalidraw::read_scene`: `{path, title, site,
  format, background, elements}`, `format` how it is stored (`excalidraw`, `json` or
  `compressed-json`), `background` the scene's `viewBackgroundColor`. `elements` are the live
  elements in scene order (deleted ones dropped), each with `id`, `type`, `x`, `y`, `width`,
  `height` and, as the drawing writes them, `angle`, `stroke_color`, `background_color`,
  `fill_style`, `stroke_width`, `stroke_style`, `roughness`, `opacity`, `roundness`, `points`,
  `start_arrowhead`, `end_arrowhead`, `text` (wrapped as drawn), `font_size`, `font_family`,
  `text_align`, `vertical_align`, `line_height`, `container_id`, `frame_id`, `name` (a
  frame's), `scale` and `crop`; nothing else of an element (no `customData`) is passed on.
  An element with a link has `link`: `{status: "note", path, title, heading, href}` for a note
  of the reader's universe, `{status: "file" | "canvas" | "drawing", path, title, href}` for
  another readable file, `{status: "external", url}` for an `http`, `https` or `mailto`
  address, and `{status: "unavailable"}` for anything else, missing and unreadable alike. An
  image has `image`: `{status: "file", path, href}` for a readable vault image (a note's
  `## Embedded Files`), else `{status: "embedded", href}` with the drawing's own base64 `data:`
  URL for a PNG, JPEG, GIF, WebP, AVIF, BMP or SVG image (the CSP allows `data:` images), else
  `{status: "unavailable"}`; a vault image the reader may not read is never replaced by data
  the drawing carries for it. Links and images resolve through the drawing's indexed links
  (`vulcan_app::canvas`, as `vulcan canvas refs`). The drawing is found as `vulcan canvas list`
  finds it, by exact path: one outside the read paths, missing, not indexed as a drawing, or
  not a vault path is 404 `not_found` with the same message; one that does not parse is 422
  `invalid_drawing` with the first problem and where it is. Links to `.excalidraw` files in
  rendered notes point at the drawing route; `note` answers `drawing_href`, the drawing route,
  for a drawing note (its name ends in `.excalidraw.md` or its frontmatter has
  `excalidraw-plugin`), else `null`.
- `GET app/api/<vault>/note?path=`: rendered HTML, `title` (the `title` property when the
  index types it as text, a link or a date, else the first level-one heading, else the file
  name, read from the index as `notes` reads it), `h1_is_title` (whether the first H1 says the
  title), `headings` (`[{level, text, id}]`, the renderer's, with the ids of the HTML),
  properties, outline, links, backlinks, the content hash, file facts. Links in the HTML point at app routes (`/app/<vault>/n/<path>`,
  `/app/<vault>/tags/<tag>`, attachments at `app/api/<vault>/files/<path>`); links to notes the
  profile cannot read stay unresolved.
- `GET app/api/<vault>/folder?path=`: a folder page of the site: `{path, site, title, note,
  folders: [{path, name, title, note, count}], notes: [{path, title}]}`. `path` empty is the
  site's root; paths compare NFC-normalised, as site roots do. `note` is the folder note's `note` answer when the folder note (per
  `folder_notes`) is one of the site's pages the reader may read, else `null`; a folder's own
  note and a child folder's note placed beside it are not listed again. A folder outside the
  site's root or holding no such page is 404, like a missing one.
- `GET app/api/<vault>/preview?path=&heading=`: a short rendered excerpt for hover previews:
  `{path, heading, html, truncated}`, whole blocks of the note (or of the section a heading's
  text or a link fragment such as `later-on` or `^block` names) up to about 600 characters,
  rendered with app links like the note.
- `GET app/api/<vault>/search?q=&mode=&limit=&offset=`: over the site's pages, a note-set
  filter applied after the query is parsed, never through the query's own `path:`. Results are
  grouped by note and paged by note (`limit` notes, default 20, at most 50):
  `{query, site, notes: [{path, title, matched, sections: [{heading_path, section_id, line,
  snippet, highlights}], more_sections}], total, capped, offset, has_more, warnings}`, where
  `matched` is `title` (title or alias), `heading` or `body`, the ranking tiers in that order with
  BM25 within each, at most three sections per note, and `highlights` are `[start, end)` UTF-16
  offsets into the snippet. `total` counts notes among the first 2,000 matching sections
  (`capped` when there were more). The ranking (ids, heading paths and tiers, no content) is
  kept per site, profile, query and store state, so later pages are cut from it; snippets and
  section ids are loaded for the page only. `mode=hybrid` that fails for any reason but a
  parse error or a missing index answers keyword results with the fixed warning "hybrid search
  is unavailable; showing keyword results"; the cause goes to the host's log
  (`WebApiResponse::log`, which the daemon writes to standard error). A query that does not
  parse is a 400 with `{error: {code: "invalid_query", message, suggestions, start, end}}` (character offsets).
- `GET app/api/<vault>/search/capabilities`: `{backend: "live", syntax: "obsidian", operators:
  [{name, insert, example, description, kind, completes}], sections_per_note}`, the operators this
  backend supports, which hints and completion offer; operators with known gaps are left out.
- `GET app/api/<vault>/search/complete?kind=&prefix=&key=`: completion values for `tag`,
  `property` (keys), `value` (of property `key`), `folder` and `file`, taken from the site's
  pages the profile may read only and ordered by how many notes use each: `{kind, items: [{value,
  count}]}`, at most 50.
- `GET app/api/<vault>/search/titles`: the title index of the site's pages, `{site, entries:
  [{path, title, aliases, headings}]}`, cached per site, profile and store state like the pages.
- `GET app/api/<vault>/graph?around=&depth=`: the graph schema of `assets/graph.json`
  (`{nodes: [{id, path, title, url}], edges: [{source, target}]}`, built by the function the site
  uses, with app URLs) over the readable notes: a note outside the read paths is neither a node
  nor the end of an edge. With `around`, the notes within `depth` links of it either way (1 by
  default, at most 3); `around` names the note it resolved to.
- `GET app/api/<vault>/tags`, `GET app/api/<vault>/tags/<tag>` (its notes),
  `GET app/api/<vault>/properties` (every key with its note count and observed types) and
  `GET app/api/<vault>/properties?key=` (that key's values, most common first, each with its
  notes; every list item counts as a value), all counted over the readable notes only.
- `GET app/api/<vault>/history?path=&limit=&skip=`: a page of the commits that changed the note,
  newest first, followed across renames (`{path, entries, next, pending, unavailable}`; each entry
  `{commit, short, author, committed_at, summary, redacted, path, deleted, files}`, 20 by default
  and at most 100, without addresses; `path` is the note's path in that commit, `files` the
  readable files the commit changed, `next` the `skip` of the next page or `null`, `pending`
  whether the note has uncommitted changes). Empty, with `unavailable` saying why
  (`not_a_repository`, `git_not_permitted`), when the vault is not in a Git repository or the
  profile has no Git access, which the MCP `git_log` tool also requires. See below for what
  history leaves out.
- `GET app/api/<vault>/history/version?path=&commit=`: `{note, version}`, the commit as the
  timeline lists it with the note's `content` there (`null` where the commit deleted it).
  `commit` is 4 to 64 hexadecimal digits naming a commit of the note's own history; any other
  commit is 404.
- `GET app/api/<vault>/history/diff?path=&from=&to=`: `{note, from, to}`, the two sides of a
  diff from commit `from` to commit `to`, or to the working tree without `to` (`commit: null`),
  each with `content`; the app diffs them, so a rename between them diffs content, not paths.
- `GET app/api/<vault>/pending`: `{files: [{path, untracked, exists}], unavailable}`, the
  readable files with uncommitted changes. With `path`, that note's change: `{note, pending,
  from, to}`, `from` the note at `HEAD` (`null` where it is new) and `to` the working tree.

History (roadmap 14.3, `vulcan_app::web_api::history`) never shows more than the profile reads.
A note outside the read paths answers exactly as a missing one (the same 404 and message). A
timeline follows a note across renames only while its path there is readable: before a move from
a hidden path it ends, and those versions are 404. A commit that also changed files the reader
may not read, or files outside the vault's folder, lists only the readable files and has
`summary: null` and `redacted: true`, since its message may name the others. Hidden files are
neither listed nor counted among pending changes. Versions, diffs and a note's pending change
need the Git permission (403 without it, 409 `unavailable` outside a repository).
- `GET app/api/<vault>/files/<path>`: an attachment. Raster images, audio, video and PDF are
  served inline with their media type; everything else (HTML, SVG, unknown kinds) is a download
  of `application/octet-stream`, and every file carries `nosniff` and a sandboxing CSP, so no
  vault file runs script in the app's origin.

Milestone 2, note management (roadmap 14.2, `vulcan_app::web_api::manage`): each change is a
JSON `POST` that takes `dry_run` (the preview: nothing is written) and answers what the MCP tool
of the same workflow answers. A note outside the read paths answers exactly as a missing one (404
`not_found`, the same message); one the reader may read but not change is 403
`permission_denied`; a clash with what is on disk is 409 (`exists`, `conflict`). The writes are
the workflows the CLI and MCP tools use (templates, the rewrite journal, the ordinary-write lock,
the index refresh, auto-commit), so a change shows in the next read and on the live stream.

- `GET app/api/<vault>/templates`: `{templates: [{name, source, path}]}`, the templates the
  create form offers: those in `.vulcan/templates` and those in the template folders the profile
  may read.
- `POST app/api/<vault>/notes/create`: `{path, template?, body?, dry_run?}` (`.md` added), as
  `note_create`: needs write access to the path, never overwrites (409 `exists`), and takes only a
  template `templates` lists (else 404). The dry run answers `{path, dry_run, would_create,
  template}`.
- `POST app/api/<vault>/notes/move`: `{path, destination, dry_run?}`, a move or rename that
  rewrites the links to the note, as `note_move` (`{dry_run, source_path, destination_path,
  rewritten_files: [{path, changes: [{before, after}]}]}`, with the generated-navigation impact).
  Needs the refactor grant on the note, write access to the destination and to every file the
  move changes: a move that would rewrite a file the reader may not write is refused, naming only
  the files the reader may read (a note they may not read only makes the refusal say "notes you
  may not change"). Rewritten files the reader may not read are left out of the answer.
- `POST app/api/<vault>/notes/delete`: `{path, dry_run?, expected_hash?}`, as `note_delete`
  (`{path, dry_run, deleted, backlink_count, backlinks}`): needs write access and `destructive`;
  `backlinks` are the links the delete leaves broken, counted over the notes the reader may read.
- `POST app/api/<vault>/notes/restore`: `{path, commit, dry_run?, expected_hash?}` (roadmap
  14.3), the note set back to its version at `commit` (as `history/version` finds it) through
  `note_set`, answering what `note_set` does plus `commit`; the dry run says whether the note
  `would_change` and gives its `content_hash`. Needs write access and the Git permission; a
  version where the commit deleted the note is 400.
- `POST app/api/<vault>/inbox`: `{text, dry_run?}`, a quick capture into the configured inbox
  note, as `vulcan inbox`: `{path, appended}`, or `{path, dry_run, would_create}`; needs write
  access to the inbox note.

Milestone 2, editor assistance (roadmap 14.1, `vulcan_app::web_api::editor`): JSON `POST`s that
carry the editor's current text, since that is the co-editing document's and may not have
reached the file yet. Each needs write access to the note, as the editor does (403
`permission_denied`); a note outside the read paths is 404 as a missing one; a body that does not
fit is 400. Nothing is written.

- `POST app/api/<vault>/editor/complete`: `{path, text, line, character}` (zero-based, the column
  in UTF-16 code units as the browser counts), completion at the cursor from the services `vulcan
  lsp` answers with (`vulcan_app::editor`, [editor-integration.md](editor-integration.md)): link
  targets and aliases, headings and block ids after `#` and `#^`, tags, frontmatter keys and the
  values a matched mdbase type allows. Answers `{range: {start, end}, items: [{label, kind,
  insert, filter, detail}], incomplete}`, every item's `insert` replacing `range`; `kind` is
  `note`, `alias`, `attachment`, `heading`, `block`, `tag`, `property` or `value`; `{items: []}`
  when nothing is being completed. Only what the reader's profile may read is offered.
- `POST app/api/<vault>/editor/preview`: `{path, text}`, the text rendered as the note's page
  renders it (`{html, headings, diagnostics}`, app links as for `note`; the frontmatter's lines
  render empty so each block's `data-line` is the editor's line). It renders the caller's own
  text, the editor-preview exemption of [wiki-shell.md](wiki-shell.md) §3.5; links resolve
  against the index, and an attachment links to its file when the note's indexed links reach it.
- `POST app/api/<vault>/editor/properties`: `{path, text}`, the properties form's types:
  `{properties: [{key, type, source, values, declared, required}]}`, `type` one of `text`,
  `list`, `number`, `checkbox`, `date`, `datetime`, `object`. A matched mdbase type's schema
  (matched against the posted frontmatter; `source: "schema"`, `declared`, `required`, and the
  enumerated `values` it allows) wins over the vault's configured property types
  (`.obsidian/types.json`, `source: "vault"`), which win over the types the readable notes'
  values have (`source: "observed"`).

Creating at a path that exists but the reader may not read is still 409, so a profile that may
write where it may not read learns that the path is taken; a move into such a path likewise.

A caller is a person signed in with the web session (cookie `vulcan_web_session`, scoped to the
endpoint and shared with the hub page) or a bearer connection, read through its own profile
and limited to its own vault. Not signed in is 401; a signed-in identity the vault does not
declare, or a profile beyond the ceiling, is 403; a note outside the read paths is 404, like a
missing one. Changes go through the same profile, capped by the remote's ceiling. Only the
management and editor routes take `POST`; any other method than `GET` elsewhere is 405. A change must be a
JSON `POST` whose `Origin`, when sent, is the listener's own (its public URL's, else the
request's host), whoever makes it: a session cookie rides along on any request a browser sends,
and a loopback listener without a token admits any local caller, another site's page included.

Milestone 3, operator views (roadmap 13.2, `vulcan-daemon/src/web_admin.rs`), on the hub API
(`<endpoint>/hub/api/…?vault=<id>`) beside the grants, for a person signed in on the web whom the
vault's `[hub.roles] operator` names; anyone else is 403 `permission_denied` (a person who is no
operator and every bearer connection alike), and any method but `GET` is 405. They read what
`vulcan daemon status` and `vulcan vault list` read (the registry, the daemon's durable state, and
a running daemon's companion transport for job progress, watchers and cache freshness), so they
work for a listener inside the daemon and for one run on its own, and cover only the vaults of
this listener the caller operates:

- `GET hub/api/admin/vaults`: `{daemon_running, checked_unix_ms, vaults: [{id, wiki_id,
  registered, health, cache, watcher}]}`. `health` is `vulcan vault list`'s (`state`, `detail`,
  `sync_state`, `unresolved_conflicts`, `last_sync_attempt_unix_ms`, `last_failure` while sync
  needs attention), `cache` the running daemon's cache state (else the last scan it recorded),
  `watcher` its components; a vault not registered on this device has `registered: false` and
  nulls.
- `GET hub/api/admin/health`: `{version, checked_unix_ms, daemon: {running, pid, started_unix_ms,
  uptime_ms, memory_rss_bytes, probe_error, services} | null, listener: {pid, in_daemon,
  started_unix_ms, uptime_ms, memory_rss_bytes, mcp_sessions}, watchers: [{vault, running,
  total, components}], errors: [{at_unix_ms, vault, source, message, component?, fix?}]}`.
  `services` leaves out those of other vaults; `errors` are the 50 newest of the operated vaults'
  open problems (`problem`, with the notice's `fix`), recorded sync failures (`sync`, redacted),
  watcher exits (`watcher`) and scan errors (`index`). Memory is the resident set where the system
  tells it (`/proc` on Linux), else `null`.
- Tokens: `POST hub/api/grants/token` and `token_profiles` in `GET grants`
  ([agent-hub.md](agent-hub.md) §12). The token is the connection's only secret; the store keeps
  its hash, nothing logs it, and the answer is `no-store`. Daemon REST API tokens (`vat_`) are not
  made here: they act under the registration's profile, which may exceed what the remote's ceiling
  lets an operator hand out.

Handlers are thin adapters over `vulcan-app` services, running on the blocking pool like the hub
API; anything reusable lands in `vulcan-app`, not in `vulcan-daemon`.

## 9. Roadmap mapping and milestones

| Milestone | Delivers | Replaces in the roadmap |
|---|---|---|
| 1 | `web/` app, build and embedding, shell, wiki reading views, hub views, live stream, people's profiles | 13.1, 13.3, the hub page of 9.45 |
| 2 | Co-editing with Yjs, editor, note management, history and diff | 14.1–14.4, 16.5 |
| 3 | Public read mode, theming, admin | 13.2, 16.1–16.4 |

The old page stayed until milestone 1 reached parity with it and was then removed together with
`hub_web.html`; `<endpoint>/hub` (with `?vault=<id>`, `<endpoint>/app/<id>/hub/inbox`) redirects
into the app, and sign-in, sign-out and the JSON API stay under `<endpoint>/hub/`.

## 10. Testing

- **Rust:** the API and live stream through the HTTP driver with a signed-in person, including
  read-path filtering of every endpoint and of `vault.changed`; the management routes' authority
  (the person's write paths, refactor and destructive grants, the remote's ceiling, same-origin
  changes, hidden notes answering as missing), restore through a person's profile, and history's
redaction of hidden files and renames from hidden paths; the operator views and token creation
  (operators only, connections and other people refused, only operated vaults and their errors,
  profiles within the ceiling, the token shown once); the embedded-assets fallback.
- **Web:** Vitest for stores and the live-event cache; component tests for the views; the
  co-editing provider against a scripted socket (`hello` first, the gate, held updates, `ack`
  per client id, `retry`, the watchdog, the backoff, refusals) and the stale-copy decision.
- **Co-editing:** Rust tests in `vulcan-app::collab` (the host with a fake clock and file, the
  update log at every crash point, fault injection across frames, property tests with restarts)
  and through a real listener in `vulcan-daemon::collab_ws` (the design's §13 and §18).
- **End to end:** Playwright (`web/e2e/`, `npm run e2e`) against `vulcan mcp --transport http`
  on a loopback port over the fixture vault `web/e2e/fixtures/` (`e2e/serve.mjs` copies and
  scans it; `VULCAN_BIN` names the binary, which must embed a fresh `web/dist`). A loopback
  listener without a token admits local callers as a connection to its vault, so the tests read
  the app without a sign-in path of their own. They cover the shell's layout, explorer (closing
  the current page's folder, paging a generated 250-note folder), header, outline,
  enhancements, folder pages, skip link, scroll restoration, phone switch and drawer focus, and
  404 page, note management (`e2e/manage.spec.ts`: create from a template, move after the
  rewrite preview, delete after the broken-link preview, inbox capture, a foreign origin refused),
  history (`e2e/history.spec.ts`, over the fixture vault `serve.mjs` makes a Git repository: the
  pending diff, the timeline, a commit's changes, restore, the changes page), editor assistance
  (`e2e/assist.spec.ts`: link, heading and tag completion, the live preview, a properties edit a
  second editor sees), the operator views (`e2e/admin.spec.ts`, against the signed-in named remote
  where Eric operates the hub: the vault list and health page, a service token made, copied, used
  and revoked, a reader's connection refused),
  run axe (WCAG 2.1 A and AA; also with the drawer open, on the 404 page and with a
  callout expanded) and take screenshots at 390, 900 and 1400 px in light and dark, and fail on any console error
  (a CSP violation included). A second project, `signin` (`e2e/signin.spec.ts`), runs against a
  named remote over its own copy of the vault (`e2e/serve-signin.mjs`, with the device's
  configuration in XDG directories under `e2e/.run-signin/`) behind a Node HTTPS proxy with a
  self-signed certificate made per run by `openssl`: a person signs in through a local IndieAuth
  test issuer (`e2e/issuer.mjs`, plain HTTP on loopback, which Vulcan accepts for an IndieAuth identity on
  loopback and the endpoints it names, never for an HTTPS identity's endpoints;
  it checks PKCE, client and redirect) and lands back on the page they left, then sees a note
  edited on disk and a hub post an agent sends with a service token arrive in the open page
  without a reload. Co-editing (`e2e/coedit.spec.ts`) runs a listener of its own over another
  copy of the vault, which it kills and restarts: two contexts typing into one note, a write to
  the file while it is open, a context offline and back, the listener killed mid-typing, an
  over-size note, a note deleted outside Vulcan and recreated, axe with a peer present, and a note
  a HedgeDoc share holds (hedgesync's test server, `HEDGESYNC_TESTSERVER`, which CI builds at the
  pinned revision); its reader case runs on the sign-in remote with service tokens (a read-only
  one `serve-signin.mjs` makes), whose proxy passes WebSocket upgrades through. Runs in CI
  without retries; not part of `cargo test`.
