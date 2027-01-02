# Changelog

## Unreleased

### Highlights

- Hub pairing: an agent that cannot sign in with a browser asks for its own hub token with
  `vulcan hub pair --remote URL --name NAME --profile PROFILE --token-file FILE`, and prints a
  short code. An operator enters the code on the web app's new Pair page, sees what is asked and
  where the request came from, and approves it, possibly with a smaller profile or a shorter
  lifetime. The token goes straight into the agent's file and never passes through a person.
  Pairing is off until a remote turns it on in `daemon.toml`, and it never hands out profiles with
  urgent posts, the admin tools, `address = "all"` or host execution. See
  `docs/guide/mcp-remotes.md`.
- Central sync notifications: every device that runs the daemon can forward its sync notices and a
  regular heartbeat to one vault, whose notification routes then deliver them by email or Home
  Assistant. `vulcan notify devices` there shows the health of every checkout, and a device that
  has not reported for 3 days is pointed out. A device holds only a token made with `vulcan vault
  token create VAULT --forward --device NAME --person PERSON`, which can send its own notices and
  read nothing. `[notifications.forward]` in `daemon.toml` turns it on, and `vulcan notify forward
  test` checks it. See `docs/guide/notifications.md`.

### Changed

- `[hub.remote] token_file` names a file that holds the bearer token, as `vulcan hub pair` writes
  it, instead of `token_env`.
- MCP remotes take `trusted_proxies`, the reverse proxies whose `X-Forwarded-For` names the client,
  in `daemon.toml`. Pairing uses it for its limits and for the address the Pair page shows, and
  `vulcan doctor` reports pairing on a remote that seems to need it.
- Sync and route notices that cannot be delivered are given up on instead of being retried forever:
  at once when a webhook answers with a 4xx other than 408, 425 and 429, and otherwise after a week.
  `vulcan daemon alert-status` lists them and `vulcan doctor` reports them for two weeks. Webhooks
  that answer 429 are retried no sooner than their `Retry-After` asks.
- Fixed sync notices carry `closes`, the keys of the problems that are now closed. When one outage
  hits several wikis, its notification stays open until the last of them syncs again.
- `vulcan vault token revoke --scope SCOPE` revokes every token of one scope.

### Fixes

- Local edits that a pull merged with remote ones are no longer overwritten by the next remote change.
  rpg-engine, SilverBullet and Git wiki pull routes, and Outline pulls that merge with conflict
  markers, took a merged note for an unedited one, so the next change replaced the whole note, and
  a `missing_policy` of `archive` moved it. Notes merged by an earlier version are protected too.
- rpg-engine pulls set a page's new type as the note's `kind` on its own, so it no longer conflicts
  with local edits beside it, and a new type alone no longer conflicts with a note deleted in the
  vault. A `kind` changed on both sides is still a conflict.

### Upgrade notes

- Vulcan 0.7.2 and older refuse a `[hub.remote]` that sets `token_file`, and a vault's `mcp_remote`
  opt-in that sets `trusted_proxies` or `pairing`. Remove them before downgrading.
- Vulcan 0.7.2 and older refuse the whole API token store while it holds a `forward` token. Before
  downgrading the device that collects notices, run `vulcan vault token revoke --scope forward` and
  wait until `vulcan notify status` shows nothing pending.

### Fixes

- Notification subjects and texts lose terminal escape sequences and invisible characters, so a
  sender with a `notify` token can no longer write them to the terminal of `vulcan notify status`.

## 0.7.2 — 2027-01-02

Vulcan 0.7.2 adds data templates, which turn JSON data into notes with the Knap template language,
lets `vulcan hub channel` catch up on posts sent while it was closed, and records what happened to
every attachment whose text it extracts, so one unreadable file no longer stops a scan. It also
fixes a parser crash on non-ASCII text before a URL and wikilinks with display text in table cells.
It is the first stable release signed in CI, with a key that only 0.7.1 and later trust: update an
older install to 0.7.1 before this release, or install 0.7.2 once by hand from the checksummed
archive or package.
Vulcan is still pre-alpha: keep independent backups and review mutations with `--dry-run`.

### Highlights

- Data templates: `vulcan data-template render` turns JSON data into Markdown with a template in
  the Knap language, the template language of Obsidian Web Clipper (`{{ }}` variables, `if`,
  `for` and `set` tags, and its text, number, collection, Markdown and date filters; the HTML
  cleanup filters report `UNSUPPORTED_FILTER`).
  `vulcan data-template check` validates a template, `vulcan note create --data-template NAME
  --data FILE` creates a note from one, and scripts render with `vulcan.dataTemplate.render` at
  every sandbox tier. Templates live in the `[data_templates] folder` or in `*.knap.md` files,
  which are not indexed as notes, and rendering is bounded by the section's limits. See
  `docs/guide/templates.md`.

### Changed

- `vulcan note create` accepts `--dry-run`.
- `vulcan hub channel` keeps its place in the hub's feed on the device, so posts sent while a
  session was closed, or while its channel was starting, arrive when it starts again, each once.
  After a long absence it pushes at most `--replay` posts (default 50), the newest, with one notice
  of how many older ones wait unread in the inbox; `--replay 0` starts at the hub's end every time.
- Attachment text extraction records an outcome for every attachment it covers (`extracted`,
  `no_text`, `failed`, `timed_out`, `output_too_large`, `tool_missing`). Scans report failures with
  their outcome, and `vulcan doctor` lists them. `[extraction] timeout_seconds` (default 30) sets
  the time limit, and changing `[extraction] cache_key` after upgrading a tool extracts everything
  again. The new guide page `docs/guide/attachment-extraction.md` states what extraction does and
  does not promise, and when to import MDAF artifacts instead.

### Upgrade notes

- Two `vulcan hub channel` processes under the same identity (grant and `--session`) no longer both
  receive every post: the newest takes over, so a restarted session's old channel stops pushing.
  Agents that share a grant side by side need distinct `--session` labels.
- The parser version changed, so the first scan after upgrading indexes every note again.
- `vulcan self-update` in 0.7.0 and older does not trust this release's signing key. Installs that
  skipped 0.7.1 need one manual, checksummed installation; later updates work as before.

### Fixes

- A note with a non-ASCII character right before a bare URL's scheme, such as `→https://…` or
  `éhttp://…`, no longer crashes the parser, which stopped `vulcan scan` and indexing of the whole
  vault.
- A wikilink with display text in a table cell, written `[[Note\|Shown]]` so the pipe does not end
  the cell, resolves to `Note`. The index used to keep the backslash and record the unresolvable
  target `Note\`.
- An attachment whose `[extraction]` command fails (an unreadable or encrypted PDF, a timeout, a
  missing tool) no longer aborts `vulcan scan` and every command that scans first, such as
  `vulcan search`. It is indexed without text, the scan summary lists it under
  `extraction_failures`, and `vulcan doctor` reports it until a later scan extracts it.
- The Home Assistant notification listener no longer drops its connection when a signal interrupts
  a socket read or write, such as one sent when a background Git process exits. The browser callback
  of `vulcan sync forge login` retries an interrupted read the same way.
- rpg-engine push routes no longer treat a page whose type the server changed as edited in the app,
  which made the note's next push a conflict. A page replaced under a new id keeps its type, notes
  with `kind: links` make `links` pages, and a page type the server refuses is left out of the
  write (`type-refused`) instead of failing it.

## 0.7.1 — 2027-01-01

Vulcan 0.7.1 links imported VCF contacts to existing person notes and treats every `type: person`
note as a contact, fetches images behind a login for `assets localize` with a browser's cookies,
adds `assets convert` to re-encode local images, and fixes where worldbuilding items on a branch
line end. It also trusts two more stable signing keys, an offline standby and the key stable releases
will be signed with in CI from 0.7.2 on: update to 0.7.1 with `vulcan self-update` before then, or
an older binary will need one manual, checksummed installation.
Vulcan is still pre-alpha: keep independent backups and review mutations with `--dry-run`.

### Changed

- `vulcan contact import-vcf` links each card to an existing person note by UID, then email, then
  name, and reports `matched_by`. Ambiguous matches are skipped and listed, and a note with a
  different UID of its own is never taken over.
- Any `type: person` note is a contact note: `contact export-vcf` and `contact validate` cover it,
  and the starter `person` type (version 2) accepts the native contact keys, reading `emails` as
  further addresses. Person matching (`contact show`, the person panel, meeting notes) also
  recognizes VCF-style keys such as `EMAIL[HOME]`, `FN` and `N.GN`.
- `vulcan assets localize --credentials` can fetch images behind a login with cookies from Firefox
  or a Chromium-family browser (Chrome, Chromium, Brave, Edge) on Linux, macOS and Windows: a
  credential profile `browser = { name, profile | path }` with a per-profile domain allowlist,
  behind the new `browser_cookies` permission, which only `unrestricted` has. A dry run never
  opens the cookie store; Chrome's app-bound cookies on Windows are reported as unsupported.
  MCP connections approved before the permission existed keep working: an approval that allows
  `execute` covers it, and one without `execute` needs `vulcan mcp connections reapprove` once
  its profile allows `browser_cookies`.
- `vulcan assets convert --to png|jpeg|webp` re-encodes local images on request, reports what
  each conversion loses, keeps the originals unless told otherwise, and rewrites links.
  Localizing still stores images byte for byte.

### Upgrade notes

- When `contact import-vcf` matches a note by email or name, the card leads: contact keys the card
  lacks are removed from the note, and `emails` is moved under `email` on update. Run it with
  `--dry-run` first on notes you edited by hand.
- Update to 0.7.1 before 0.7.2: from 0.7.2 on, stable releases are signed with a key that only
  0.7.1 and later trust, so older binaries then need one manual, checksummed installation.

### Fixes

- Worldbuilding: on a branch line, a state, placement or geometry item with no `to` and nothing
  after it now ends at that line's own end (its `by_branch` `to`), not the trunk's. This corrects
  `position`, `shapeAt` and `explain` on that branch (C80); `valueAt` was already right.
- Security: the HTML sanitizer (ammonia 4.2.9, RUSTSEC-2026-0756) no longer panics on deeply
  nested CSS.

## 0.7.0 — 2026-12-30

Vulcan 0.7.0 adds notifications: the daemon delivers sync problems, route results, validation
problems, daily digests, reminders and agent hub messages by email or as Home Assistant pushes
whose buttons complete tasks and answer asks, and it takes notifications from other systems such
as Alertmanager. Typed relationships, language checks and link titles are reachable over MCP and
REST, Tasks queries gain `does not include` and priority relations, and `daily list` without
dates now lists every daily note. The release fixes reconciles and imports of more than 32 notes,
stale cache rows after full scans, and moves that reshaped links they did not break.
Vulcan is still pre-alpha: keep independent backups and review mutations with `--dry-run`.

### Highlights

- **Notifications by email and Home Assistant.** A vault's `[notifications]` section names the
  device that sends, the people to notify, and each person's routes per kind, quiet hours,
  `digest_time` and level of detail. A device with `[notifications.email]` in daemon.toml sends
  mail over SMTP (implicit TLS on 465 by default, STARTTLS on 587, the password only from
  `password_env`), and one with `[notifications.home_assistant]` (`url`, `token_env`) pushes to
  each person's companion apps with action buttons, accepting presses only from that person's
  `home_assistant_users`. A local outbox retries with backoff; while Home Assistant's websocket is
  down pushes carry only an Open button, and a push not delivered within two minutes, or refused
  by the configuration, goes by email instead. Sync problems, route results, validation problems,
  a daily digest, reminders (with Done, Snooze and Later buttons) and agent hub messages, watches
  and asks can be routed. Home Assistant buttons answer hub asks as the person, through the hub's
  own permission checks (Allow on a permission ask only on a device with `allow_permission`),
  Reply posts text, and Mute thread or Mute sender holds posts back for seven days; an ask
  answered, expired, withdrawn or forwarded anywhere clears from every channel.
  `vulcan notify test|status [--probe]`, `vulcan notify unmute` and `vulcan doctor` manage the
  setup, and `vulcan help notifications` is the guide. Telegram, ntfy, desktop, webhook and
  command delivery are unchanged, except that the Telegram bot no longer sends the kinds a vault
  or person routes to the new pipeline.
- **Notifications from other systems.** `POST <endpoint>/notify/<vault>` on the MCP listener takes
  Vulcan's own JSON or an Alertmanager webhook (at most 256 KiB and 100 alerts a request) and
  sends it through the notification pipeline as an external notification with Open and
  Acknowledge buttons; a repeated `dedupe` key or alert updates one notification, and a
  resolution settles it. Sources authenticate with a new `notify` token scope,
  `vulcan vault token create <vault> --notify --person <name> --label <source>` with
  `--may-alert` and `--per-hour N` (30 by default); REST routes refuse these tokens. The daemon's
  `/health` reports the notification outbox, and a new `GET /metrics` on the loopback listener
  (bearer token required) serves it and vault health as Prometheus gauges.

### Changed

- `vulcan help --search` matches every word of a query anywhere in a topic, including commands'
  long help, and finds the Obsidian-workflow commands by their native name or the plugin they
  replace (for example "local images plus" or "wayback archiver"). The guides for link titles,
  attachments, contacts, web archival, language checks and relationships are help topics.
- Tasks queries support the plugin's `does not include` for `description`, `path`, `heading`,
  `filename`, tags, contexts and projects, and `tags include` / `tags do not include`. MCP
  `task_query` accepts `query` together with structured arguments, which add their conditions,
  sorting and grouping to it.
- `vulcan config import wayback-archiver` seeds `[web.archive]` from Wayback Archiver's settings:
  each plugin profile becomes `[web.archive.profiles.<id>]`, the date format is converted to
  `strftime`, and settings Vulcan cannot take over are reported. The Save Page Now keys are never
  imported.
- Typed relationships, language checks and link titles are reachable over MCP and REST:
  `graph_relationships` (`GET /{id}/graph/relationships`), `relationships_reconcile`
  (`POST /{id}/refactor/relationships/reconcile`), `lint_language` and `lint_apply`
  (`GET /{id}/lint/language`, `POST /{id}/lint/apply`), and `link_titles`
  (`POST /{id}/refactor/link-titles`). The mutating ones preview unless called with
  `dry_run: false`; the language checks need `language_check.endpoint`, and `link_titles` is
  listed under a new "network and write access" requirement. The new `refactor` and `lint` REST
  route groups are open to vault API tokens.

### Upgrade notes

- **`daily list` windows are open-ended.** Without dates, `vulcan daily list` and the MCP `daily`
  tool list every daily note instead of only today's (MCP pages them newest first up to
  `limit`); `--from` alone lists that date onward, and `--to` alone everything up to it.
  `daily export-ics` keeps its defaults.

### Fixes

- Tasks `priority` filters rank on the vault's priority scale and take the plugin's relations,
  `priority [is] [above|below|not] <level>`, also through MCP `task_query`'s `priority`. Before,
  `priority is above normal` was read as a level named "above normal", and a level such as `high`
  matched nothing in a vault with numeric TaskNotes priorities; an unknown level is now an error
  that names the valid ones.
- Navigation reconcile, relationship reconcile and contact import no longer fail on runs that
  change more than 32 notes.
- Full scans no longer leave stale canvas, Excalidraw and percent-comment rows in the cache; the
  percent-comment rows grew with every full scan.
- Contact validation and export find an avatar whose link a move rewrote to its short form.
- `vulcan assets localize` checks that it may write every note it would change before it
  downloads anything.
- Navigation reconcile, contact import, `assets localize|dedupe|orphans`, `lint apply` and note
  rename fire `on_refactor` hooks after their commit like the other refactors, and contact import
  and the asset commands reconcile or report the generated navigation they make stale.
- Contact import refuses to overwrite an avatar file that appeared with other bytes while it ran.
- A move rewrites only the links whose resolution it changes, so a vault-path link such as
  `[[Garden/Beds/README]]` keeps its form and moving a note back restores it byte for byte.
- Contact export writes a linked organization's name (the link's alias, else the note's name) to
  the vCard `ORG` instead of the wikilink brackets, and importing the card back keeps the link.

## 0.6.2 — 2026-12-28

Vulcan 0.6.2 brings a batch of Obsidian plugin workflows to the command line: link titles, local
attachments, contact notes with vCard, web archival, spelling and grammar checks through
LanguageTool, and typed relationships between notes. Linux gains static musl builds for Alpine and
other musl systems, rpg-engine pulls keep page names, and the release fixes a deadlock in the MCP
HTTP server, lost last edits when live sessions stop, co-edited moves on Windows, rpg-engine world
wikis whose shelves have no role, and hub tool results that strict MCP clients rejected.
Vulcan is still pre-alpha: keep independent backups and review mutations with `--dry-run`.

### Highlights

- **Static Linux builds for musl.** Stable and rolling releases publish statically linked
  `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` archives with every feature of the
  glibc build, so Vulcan runs on Alpine and in other musl containers. `install.sh` picks them on a
  musl system (`--libc musl|gnu` or `VULCAN_INSTALL_LIBC` chooses explicitly), and a musl
  binary's `self-update` stays on musl. There is no Debian package of the musl build.
- **rpg-engine pages keep their names.** Pulls over `/v2/sync` name a page's file, and its
  children's folder, by the page's note name where the GMs' route serves one, else by its title.
  A rename in the app changes the title, not the note name, so the file stays where links find
  it. With a writing GM token, a pull reports file names back for app-led pages made in the app
  and for names the vault had to change. Pushes send every note's file name as its note name,
  untyped notes included, so a GM's pull names them as the vault does; pages pushed earlier get
  it on their next push.

- **Link titles.** `vulcan refactor link-titles` gives web links the titles of their pages: bare
  URLs become `[Title](url)`, and empty labels, labels that repeat the URL and leftover Auto Link
  Title placeholders get the title. `--overwrite` also replaces authored labels, narrowed by a
  query and `--url` prefixes. Only the changed spans are rewritten, and fetches follow the
  permission profile and robots.txt. `[link_titles]` configures it, and `vulcan config import
  auto-link-title` imports the plugin's exclusions and title length. `web fetch` now reports a
  page's `title` and where it came from.
- **Local attachments.** `vulcan assets localize` downloads remote images and decodes data images
  into vault attachments, verifies each write, and only then rewrites the references; failed
  sources keep their remote links. Downloads follow the permission profile, and a named credential
  profile's values go only to its domains over HTTPS. `vulcan assets duplicates` and `dedupe` find
  attachments with identical bytes, point every link at one copy and move the rest to `.trash/`;
  `vulcan assets orphans` lists unreferenced attachments and trashes them with `--trash`. Files
  that only HTML `<img>` references are left alone. `[assets.localize]` configures it, and
  `vulcan config import local-images-plus` imports Local Images Plus settings.

- **Contact notes and vCard.** `vulcan contact` (alias `contacts`) imports vCard 3.0 and 4.0
  files into contact notes, exports them as vCard 4.0, validates them and queries them. An import
  is planned whole before it writes: a card updates the note with its UID, new cards become notes
  named by `[contacts]`, and a card that would lose data is refused unless `--accept-loss`. Inline
  photos become attachments and are embedded again on export. Notes use Vulcan's plain keys or the
  VCF Contacts plugin's format; `[contacts]` configures the folder, names, avatars and fields, and
  `vulcan config import vcf-contacts` imports the plugin's settings but never its CardDAV
  credentials. A bundled `contacts` skill and `docs/guide/contacts.md` describe it.

- **Web archival.** `vulcan web archive [query] [--note] [--profile]` records an archive snapshot
  next to each external link in the selected notes, in the formats the Wayback Archiver plugin
  writes: an appended annotation link, a replaced destination, or a frontmatter list. It looks up
  snapshots on the Wayback Machine and archive.today and can capture new ones through Save Page
  Now with keys from the environment. A link that already has a matching snapshot is left alone,
  so a repeat run contacts nobody, and `--dry-run` plans from the notes alone. Profiles in
  `[web.archive.profiles]` choose providers, mode, recording and filters; provider endpoints and
  credentials stay device-local in `[web.archive.providers]`.

- **Spelling and grammar checks.** `vulcan lint language [query] [--profile]` checks the prose of
  the selected notes with a LanguageTool server you configure in `[language_check]` (there is no
  default endpoint; a premium API key is read from the environment). Code, math, links, tags and
  other markup are left out, and dictionaries and disabled rules filter the results.
  `vulcan lint apply <report> --accept ID[=N] | --all [--dry-run]` applies the suggestions you
  accept from a saved report, offline and as one journaled change, and refuses stale or
  overlapping edits. `vulcan config import languagetool` imports the plugin's settings but never
  its API key.

- **Typed relationships.** A `[relationships]` registry names link types, and an `@type`
  annotation in a wikilink's alias (as the Wikilink Types plugin writes it) or a link in a
  frontmatter property named after a type makes a typed edge. Edges are derived when read, so
  registry changes need no rescan. `vulcan graph relationships` filters and groups them by type,
  source and target, `file.relationships` exposes them to DQL and Bases, and `doctor` reports
  unknown or malformed annotations, unresolved targets and drift. `vulcan refactor relationships
  reconcile` reports where annotations and frontmatter disagree and, with `--direction`, adds the
  missing side without removing anything. `vulcan config import wikilink-types` imports the
  plugin's registry.

### Fixes

- rpg-engine routes read world wikis whose shelves have no role, as rpg-engine's shelf redesign
  serves them, instead of failing to parse the whole wiki; a missing shelf's error names shelves
  by title when they have no role.
- The agent hub's MCP `inbox` with `expects_reply` and `thread` with `task` return results that
  match their declared output schemas, so clients that validate structured content no longer
  reject them.
- The MCP HTTP server no longer hangs when a request arrives as its index watcher starts a scan.
  The request answered only at its 120 s deadline, indexing stopped, and writers stayed locked
  out of the vault until a restart. A deadline answer now carries `resultType` like every other
  modern result.
- Stopping an editor live session (`didClose` or `vulcan.live.stop`) sends a keystroke made just
  before it instead of dropping it, and a `vulcan hedgedoc share` session sends a save made just
  before its stop instead of leaving it for the next session.
- Stopping co-editing on a note, or moving or renaming a co-edited open note, no longer fails
  when saving it is refused for a moment (an I/O error, or a file Windows holds open): the save is
  retried within the wait, so the note is released or moved instead of failing with "the open
  note could not be saved".

## 0.6.1 — 2026-12-26

Vulcan 0.6.1 lets people and agents edit notes together live in the web app. Canvases and
Excalidraw drawings join the vault: they are indexed, searched, linked and drawn in the web app.
Notes render from one document tree, every multi-file refactor is all-or-nothing, and the web app
can create, move, delete and restore notes and show their history.
Generated navigation reads and writes Waypoint regions, link diagnostics name broken headings and
blocks, automatic Git work can be pinned to a branch and snapshotted, calendar changes reach the
hub and plugins, the agent hub gains a bounded `wait`, and the MCP server is easier on agents.
Vulcan is still pre-alpha: keep independent backups and review mutations with `--dry-run`.

### Changed

- **HTML rendering.** `note get --mode html`, MCP `note_get` HTML, `render --mode html`, the web
  app, hub posts and site pages render from one document tree with an emitter that escapes by
  construction (docs/specs/wiki-shell.md, shell slice 5). The markup changes: heading ids are
  Unicode slugs prefixed `h-` (`# Café Größe` is `h-café-größe`, repeats `-1`, `-2`), and link
  fragments follow; links carry Obsidian classes (`internal-link`, `is-unresolved`,
  `external-link`) and tags are `<a class="tag">`; callouts are rendered on the server, foldable
  ones as `<details>`; custom task statuses (`- [/]`), highlights, block anchors (`id="^id"`),
  image sizes (`![[a.png|100x80]]`) and footnotes render; block elements carry `data-line`;
  table alignment is a class; an unclosed `%%` hides the rest of the note; links and images keep
  only http, https, mailto and relative URLs; raw HTML is sanitized one element at a time with
  the Markdown inside it kept. `HtmlRenderResult` carries `version` (2).

### Highlights

- **Editing notes together in the web app.** A note's **Edit** link opens
  `<endpoint>/app/<vault>/e/<note>`, where several people and agents edit the whole file at once
  and see each other's cursors. The shared text reaches the `.md` file through the usual write
  path (permissions, plugins, mdbase validation, auto-commit) about 2 seconds after typing stops.
  The editor keeps working offline and merges on reconnect; when it can't merge safely it offers
  to save your text as a copy. Notes held elsewhere (a HedgeDoc share, an editor's live session),
  notes you may only read, and notes over the size limit open read-only with the reason. Moves and
  deletes in Vulcan (CLI, MCP, scripts' `vault.refactor.move()` and transaction deletes, and
  editor renames over LSP) flush the open text first and editors follow the note. A note renamed
  outside Vulcan is followed too, when within 10 seconds exactly one note with the same content
  appears elsewhere. Agent writes and connector pulls merge into open editors, and `note_move`,
  `note_delete`, `vulcan note delete`, pull plans and the LSP's `vulcan.note.move` list live
  editors. Edits are logged before they're confirmed, so a crash loses nothing: text that can't be
  written back is kept as a recovery record, which `vulcan web collab recoveries
  [--restore|--discard]` manages and doctor's new `collab` section reports. Five `[web] collab_*`
  keys set limits and the quota. The editor completes links, headings, block ids, tags and
  frontmatter keys and values from what you may read, shows a live preview beside the text, and
  edits frontmatter in a properties form typed by mdbase schemas and the vault's property types;
  form edits merge with typing like keystrokes. Guide: docs/guide/web-editing.md.
- **Canvases.** JSON Canvas files are their own document kind. A scan stores their nodes, edges
  and groups, indexes text nodes for search, and registers file nodes as links, so canvases join
  the graph and a note's backlinks include the canvases that show it. `vulcan canvas` lists,
  summarizes and validates them (`nodes`, `edges`, `refs`, `validate`), search takes
  `type:canvas` and `type:note`, doctor reports missing targets in `broken_canvas_refs`, and moves
  rewrite canvas file nodes. The web app draws canvases read-only at `/app/<vault>/c/<path>`
  (pan, zoom, groups, labelled edges, rendered text and note previews), and they appear in the
  explorer and the browse TUI. Links written in text nodes are indexed, file-node subpaths are
  checked by doctor, and `note links`, `note backlinks` and `graph path` accept a canvas by path
  or file name.
- **Excalidraw drawings.** Plain `.excalidraw` scenes and the Obsidian plugin's `.excalidraw.md`
  notes (plain or LZ-String compressed) are read: text elements and frame names are searched,
  element links and embedded images are links, and drawings are graph nodes like canvases.
  `vulcan canvas` lists and summarizes drawings beside canvases, and search hits name their
  `document_type` (`note`, `canvas`, `excalidraw`). The web app draws drawings read-only at
  `/app/<vault>/d/<path>` as plain SVG on the canvas view's pan and zoom surface (clean strokes
  rather than hand-drawn, hachure and cross-hatch fills as line patterns), with element links
  and images resolved for the reader.
- **Canvases and drawings elsewhere.** The daemon REST API serves them (`GET /{id}/canvas`,
  `GET /{id}/canvas/{path}?view=`), and ZIP and JSON exports carry the canvases and drawings the
  exported notes link, listed under `canvases` in the manifest.
- **All-or-nothing refactors.** The move journal becomes a rewrite journal. Property, tag, alias,
  heading and block-ref renames, bulk property sets, bulk replace, link mentions, `refactor
  folder-notes`, `refactor move --stdin`, `split-note`, task line-to-note conversion and TaskNotes
  archive moves each apply as one change: a file edited since planning refuses the whole change
  (`rewrite_stale`), a failed write restores what was written (`rewrite_rolled_back`), and a
  crash is rolled back by the next scan, move or refactor. Vault-wide refactors are no longer
  capped at 32 files, and MCP errors carry the codes.
- **Note management in the web app.** People whose profile allows writes can create notes (from
  a template), capture to the inbox, and move or delete notes, with previews of the links a move
  rewrites or a delete leaves broken.
- **History and diffs in the web app.** A note's history page (`/app/<vault>/h/<path>`) shows the
  uncommitted change as a side-by-side diff, the commit timeline followed across renames, each
  commit's changes, a compare form for any two versions, and restore, previewed first, where the
  reader may write. `/app/<vault>/changes` lists the readable files with uncommitted changes.
- **Operator views in the web app.** Operators (`[hub.roles] operator`) get an **Operator** page
  listing the vaults they run with a live status (online, syncing, indexing, error), and a health
  page with the daemon's uptime, memory, services, watchers and recent errors. The hub's
  Connections page can make service tokens within the remote's ceiling, shown once with a Copy
  button. Guide: docs/guide/web-operator.md.
- **Git branch and snapshots.** `[git] branch` pins auto-commits and Git sync to one branch;
  while another is checked out they skip or pause with the reason, and Vulcan never switches
  branches itself. `vulcan git snapshot <name>` and `POST /{id}/git/snapshot` tag (or branch)
  the current commit, and `vulcan checkpoint create <name> --git` tags it alongside the cache
  checkpoint. Snapshots stay local. `[git] message` takes `{profile}` and `{grant}`, so
  auto-commits name the MCP connection that wrote them, and batched commits never mix writers.
- **Git mirrors.** `sync.mirror_device_backup` pushes the device backup ref to mirrors, and
  `sync.mirror_tags` copies the primary's tags to mirrors, never moving or deleting one.
- **Calendar changes fan out.** A changed calendar or contact source writes a `source.changed`
  hub record (counts only, never item content) for subscriptions to `source:<name>` or
  `source:*`, and runs the new `on_source_change` plugin hook, on the device that owns the route.
- **Calendar reminders.** `[integrations.routes.<name>.reminders]` sets a calendar or contact
  route's reminders: `alarms` mirrors its events' VALARMs, `rules` reminds a duration before an
  item starts or at a local time on its day (timed and all-day events, contact birthdays), and
  `recipients` names who gets them. The Telegram bot sends them on the device that owns the route
  through the task reminders' ledger, so each is sent once, and edits it to "Moved to …" or "No
  longer in the calendar" when the event moves or goes away.
- **Calendar source health.** Doctor (and `GET /{id}/doctor`) gains a `sources` section:
  `source-refresh-failed`, `stale-source` (no refresh for four times the source's refresh
  interval) and `duplicate-source-uid` (an item UID stored twice, typically one collection read
  twice), each naming its fix. `GET /{id}/calendar/generations` reports each readable source's
  generation without reading items, and the companion plugin's agenda and person views poll it to
  stay live.
- **Remote companion views.** The Obsidian companion's calendar agenda and person panel can read
  from a daemon on another device through a path-limited HTTPS proxy
  (`integrations/obsidian-vulcan/proxy/Caddyfile`), using a read-only API token and never the
  companion credential.
- **Read-only API tokens.** `vulcan vault token create --read-only` creates API tokens that reach
  only the REST reads; every write is refused with 403. `GET /capabilities` reports the
  presenting credential's scope.
- **SilverBullet links.** A `[silverbullet]` section names vault folders read as SilverBullet 3.0
  spaces (`spaces = [...]`, and with `routes = true` every SilverBullet route's local folder).
  Notes there parse in SilverBullet's dialect and their links resolve as SilverBullet resolves
  them (exact path, then case-insensitive path suffix; `$anchor`, `@offset` and
  `@L<line>C<col>` references, caret links), ported from SilverBullet 3.0.1. Doctor checks them by
  SilverBullet's rules, with new `missing-anchor` and `position-out-of-range` codes. The same
  rules apply everywhere else: note checks, the editor (resolve, complete, rename), moves (which
  rewrite links in SilverBullet syntax), renders and DataviewJS `Link` values and `dv.evaluate`,
  exports and EPUB (inline expressions included), DQL and inline expressions, `vulcan dataview
  inline`, `tasks list --filter` expressions, Bases rows from custom sources, Numerals
  `[[Note]].$prop`, Meta Bind fields naming another note, and Kanban cards that inherit a linked
  page's metadata. SilverBullet's other constructs (`${…}` directives, page variables, baked
  sections, @mentions, attributes, custom task states, admonitions, space-lua and space-style)
  are recognized but never run, and `vulcan doctor --compat silverbullet` reports them. Off by
  default.
- **SilverBullet pulls translate links.** A SilverBullet pull route whose `local_root` lies
  outside every `[silverbullet]` space translates pages on the way in: a `$name` anchor ending a
  paragraph or list item becomes `^name`, links to it (`[[Page$name]]`, `[[$name]]`) become
  `#^name` block links, and wiki links and embeds that Obsidian would resolve elsewhere (or not
  at all) are rewritten to the file SilverBullet reaches. Anything else stays as written and the
  plan reports it (`anchor-kept`, `link-kept`). Space folders and mirror routes are not
  translated.
- **SilverBullet space export.** `vulcan export silverbullet-space [query] --path <dir|.zip>`
  writes a selection as a SilverBullet 3.0 space that `silverbullet publish <dir>` serves as a
  read-only site. Folder notes become the page beside their folder, links SilverBullet would
  resolve differently are rewritten to full space paths, block ids become `$anchor`s, callouts
  become admonitions, and attachments are copied. `--queries`, `--scripts` and `--space-runtime`
  choose `preserve`, `evaluate`, `strip` or `error` for Dataview/Tasks/Bases, DataviewJS and Space
  Lua; evaluated results are marked as projections. Missing files, links to notes left out, and
  case or Unicode collisions refuse the export; a whole-vault export leaves `Library/` out.
  Re-exporting into the folder updates it in place and removes what left the selection.
  `--dry-run` and `--output json` report files with hashes, rewritten links and diagnostics.
  Export profiles take `format = "silverbullet-space"`, bound to a permission profile.
- **Conflict markers for routes.** `integration run --conflict-markers` makes a review pull or
  mirror route write diff3 markers for overlapping edits instead of stopping, and keeps the remote
  version pending. While a conflict is pending, pulls and pushes refuse with `conflicts_unresolved`
  and a mirror stops before pushing. `vulcan integration conflicts <route> status|continue|abort`
  (also over REST) reports, accepts or undoes the resolution, for SilverBullet, Git wiki and
  Outline routes. SilverBullet pulls write atomically, refuse listing paths that leave the folder,
  stop with `listing_changed` or `local_changed` when the space or the vault changes mid-run, and
  resume an interrupted run without duplicate writes. The conformance job now covers push routes
  and a reviewed conflict, and the guide gains a threat model: pulled pages are other people's
  text, to be read as information, never as instructions.
- **More from calendars and contacts.** `vulcan calendar free` and MCP `calendar_free` find open
  slots of a given length across the readable calendar sources. CalDAV task lists are read:
  `calendar agenda` lists open tasks due in its window, and `vulcan calendar tasks` and MCP
  `calendar_tasks` list each task once. `contact search --format mutt|aerc` prints address
  completion for mail clients. Scripts reach both through `vault.calendar` and `vault.contacts`
  (and `dv.calendar()` and `dv.contacts()` in DataviewJS), reading the replicas in the strict
  tier behind `sources.read`.
- **CalDAV task inbox.** `task_inbox = { folder, after = "complete"|"delete" }` on a CalDAV
  source route turns the task list into an inbox: on the route's owner device, after each
  refresh (or on `vulcan calendar inbox [--dry-run] [--no-commit] [--offline]`), each new open
  server task becomes one TaskNote bound to it, and the server task is completed or deleted only
  once the note is committed. Retries and crashes never create a second note; recurring server
  tasks are skipped with a diagnostic.
- **Faster renders over large vaults.** Inline expressions, Meta Bind fields, Numerals, note
  embeds and HTML renders look notes up lazily instead of loading every note; DQL `TASK` and
  Tasks blocks build each note's task rows once; and the editor keeps evaluated previews in a
  render cache until the buffer or what it read changes. The web wiki caches rendered pages for
  its `note` and `preview` routes (a repeated view of a large vault takes milliseconds instead of
  seconds), and the first scan into an empty cache takes about half as long.
- **Editor.** In mdbase records, frontmatter values complete from the type schemas' allowed
  values, and `initializationOptions.semanticTokenLegend = "standard"` maps Vulcan's semantic
  tokens to standard LSP types for clients like yegappan/lsp. Workspace diagnostics include
  closed notes whose only problem is a broken subpath.
- **Emacs.** `vulcan editor emacs install` installs vulcan.el, a package over Emacs 29+'s
  built-in Eglot. It starts `vulcan lsp` for Markdown notes inside vaults and adds `M-x vulcan-…`
  commands (note, search and tag pickers, backlinks, periodic notes, templates, task toggling,
  capture, moves, section extraction, scans, doctor, TUIs, live sessions, `vulcan-health`). It
  draws query results and the backlink count as overlays and keeps buffers on notes the server
  moves.
- **Plugin compatibility.** `vulcan board` is an alias of `vulcan kanban`, and MCP `task_create`
  accepts `kind: "file"`. `vulcan doctor` lists Seafile `(SFConflict …)` conflict copies under
  `sync_conflict_copies`, beside Syncthing's, and reports leftover Auto Link Title placeholders
  (`[Fetching Title#…](url)`) in a new `link_title_placeholders` section (code
  `link-title-placeholder`).
- **MkDocs.** `vulcan doctor` reports what breaks only on an MkDocs site in a new `mkdocs`
  section: nav entries naming missing files or files outside `docs_dir`, links from pages to
  vault files outside `docs_dir`, and an unparsable `mkdocs.yml`. `vulcan site build` follows the
  MkDocs `nav` for a vault that is the `docs_dir`: the explorer shows the nav's order, titles,
  sections and links, and previous/next links run through its pages.
  `[site.profiles.<name>.navigation] mkdocs_nav` turns it off, or on for a vault at the project
  root.
- **Externally synced vaults.** Vaults registered with `--no-sync` report their sync as
  `external` in `vault list` and `show`, the daemon's sync status, `health.sync_state` and the
  web operator view. `sync status <id>` lists them instead of failing, and `sync doctor` gives a
  single `sync.external` note.
- **rpg-engine `/v2/sync`.** rpg-engine routes can speak rpg-engine's `/v2/sync`: set
  `api_version = 2` in `[integrations.rpgengine.profiles.<name>]` (default 1). A v2 token is
  minted for one reader class (`gm`, or the read-only `readers`) over one or more wikis; the
  profile's `wiki` must be one of them. Push routes over v2 send note frontmatter as `props`
  where the server offers `properties`: player pages carry only public tags and the pack's
  public tag prefixes, typed worldbuilding notes travel whole and are written against their
  `props_hash`, note renames reach rpg-engine, and entity ids rpg-engine mints are written back
  into the notes. Pushes keep body tags as literal text and hold back player pages with private
  body tags. Pulls over v2 write page props as note frontmatter; references the vault cannot
  name are held back and restored on push after `integration adopt`.
- **Binding graph.** `vulcan graph bindings` lists every relationship between a note and a
  remote object as a typed edge (`published_to`, `imported_from`, `mirrors`, `references`,
  `proxies`). It draws on `vulcan.bindings`, HedgeSync properties and the route state of Outline,
  SilverBullet, Git wikis, HedgeDoc and rpg-engine, and keeps the authored frontmatter beside the
  parsed and resolved forms. Edges flag `multiply-bound`, `conflicting-binding`, `unbound-remote`,
  `stale-binding` and `pending-conflict`. `file.bindings` exposes them to DQL and Bases,
  `vulcan doctor` reports binding problems with codes, the daemon serves
  `GET /{id}/graph/bindings`, and MCP adds `graph_bindings`.
- **Generated navigation.** A `[navigation]` section and `vulcan navigation plan|reconcile`
  generate folder-note navigation trees in Waypoint and Landmark regions, rewriting only the
  lines between a region's markers. `vulcan config import waypoint` maps Waypoint's settings.
  Doctor gains a `navigation` section; moves and renames report the navigation they change, or
  regenerate it with `[navigation] on_change = "reconcile"` (the daemon then reconciles after
  each scan); `[navigation] export` decides whether exports publish regions as stored, refuse
  stale ones, regenerate them, or publish and warn (`warn`). `note_move` over MCP reports the
  navigation a move changes, and markers are found through the index rather than by reading
  every note.
- **Link diagnostics.** Links are classified in core with stable codes (missing note, outside
  the vault, ambiguous, missing heading, missing block, malformed subpath) and repair suggestions
  that are reported, never applied. Doctor gains `broken_subpaths`, checked against the current
  headings and block ids so a renamed heading breaks links from unchanged notes, and `vulcan lsp`
  reports missing headings and blocks, an open buffer included. Headings match as Obsidian
  matches them. `vulcan doctor --group-by folder|file|target` groups link issues as Obsidian's
  Broken Links plugin does, and `--path`, `--code` and `--target` filter them (also over REST).
- **Hub wake-ups.** The hub's `wait` tool blocks until the caller's feed has something that
  wakes it or a timeout passes (`[hub.limits] wait_seconds`, default 60), for clients without a
  push. `inbox` with `expects_reply`, `vulcan hub inbox --expects-reply` and `GET inbox/awaiting`
  list open posts that wait on the caller's reply beside the asks. The agent hub guide has one
  recipe for getting woken when someone answers.
- **MCP ergonomics.** Admin tools (`index_scan`, `config_*`, `graph_communities`,
  `link_suggestion*`, `changeset_*`, `sync_*`) move behind an opt-in `admin_tools` profile field,
  on for the built-in `maintainer` and `unrestricted` profiles. Note tools accept `path` as an
  alias of `note`; topic lines in the server instructions list the kinds each topic takes; the
  hub instructions appear wherever the hub tools do; a call that falls back to the bare grant
  after using a session gets a warning; the provenance sentence stays on tools that quote others;
  and the consent page suggests a client metadata document's `client_name` (or its host) as the
  connection name.
- **MCP request stats.** `vulcan mcp requests stats` aggregates the request log: calls, errors by
  outcome, truncated and paged results, and latency percentiles, per tool and per grant. The
  listing, the stats and the hub API's `requests` route take `--until`.
- **Worldbuilding.** `vulcan wb check` passes the conformance set at type pack 1.2.1: geometry
  (shapes, outlines and positions in a frame, per branch and conversion reading), GM-only
  branches in computation, prepared subjects' plans, order chains through notes, and the pack's
  `excluded_paths`. `wb explain --op shape --frame` explains outlines. `vulcan wb refresh` writes
  stale and missing `sort_derived` values, `wb check --since` checks agent writes and frozen
  codes in the history (profiles mark agents with `agent = true`), the history.playerBase lint
  flags player bases that read GM notes, and the REST `bases/eval` route answers with the
  worldbuilding model. Managed mdbase writes keep `sort_derived` current in the notes they write,
  unless the profile cannot read every record (then `vulcan wb refresh` catches up).

### Upgrade notes

- **Admin tools are opt-in.** Connections whose profile does not set `admin_tools = true` stop
  listing the maintenance tools above, and calls to them fail naming the pack. Set it on the
  profiles of agents that maintain the vault; `maintainer` and `unrestricted` already have it.
- **Cache schema v47, parser version 23.** Canvases and Excalidraw drawings previously indexed
  as attachments are re-read, existing notes are re-parsed, and the binding graph is built on the
  next scan; nothing needs doing.
- **`doctor --fail-on-issues` counts binding findings.** Every binding finding, warnings
  included, now fails the check; before, only HedgeDoc's binding checks did.
- **Hub index schema 19.** The hub index is rebuilt from the stream on first start.
- **Hub grant routes answer 403.** A bearer connection asking the hub API for `grants` now gets
  403 instead of 404.
- **HTML markup.** Integrations that parse Vulcan's rendered HTML should read the Changed section
  above: heading ids, link classes and callout markup differ.
- **`integration plan|run --output json` prints one report per route.** Each route's output is
  now one `RouteRunReport` (one per line in a batch), the same document the daemon's
  `/integrations/routes/{name}/plan` answers, with each step's report under `folder_pull`,
  `folder_push`, `hedgedoc` and the like. It used to print each step's report as its own line,
  so a mirror route printed two documents. Scripts that parsed the per-step lines need
  updating; exit codes are unchanged.
- **Git tags stay local.** Vulcan's Git commands override a user's `push.followTags`, so sync no
  longer carries local tags (snapshots included) to the primary and mirrors.
- **The first scan locks out readers.** A scan into an empty cache now writes through a rollback
  journal instead of the WAL, so other readers wait and fail with "database busy" after the
  5-second busy timeout, where they used to see an empty cache. Incremental scans are unchanged.
- **Ambiguous links stay unresolved everywhere.** DQL, Bases, Meta Bind link objects and
  DataviewJS used to pick one candidate for an ambiguous link; they now leave it unresolved, as
  the index and doctor do. Qualify such links with enough of their folder path to pick one note.
- **Sync label `external`.** Vaults registered with `--no-sync` show `external` instead of `off`
  in `vault list`'s Sync column, and `health.sync_state` and the daemon's sync status gain the
  value `external`; scripts that matched `off` need updating.
- **Moving an rpg-engine route to v2.** Mint the v2 token as the successor of the route's v1
  integration (`succeeds`), then set `api_version = 2`. The first v2 run lists the wiki again.
  Pushed pages whose body is unchanged stay led by the vault; a page edited in the app since is
  reported as a conflict, never overwritten. A push whose v2 token doesn't succeed the old
  integration is refused (`route_state_invalid`).
- **SSH keys.** ssh-key 0.7 replaces 0.6 for device identities and signed schedules. Keys and
  signatures are unchanged.

### Fixes

- `template` commands and QuickAdd template choices find templates in the folder imported from
  QuickAdd (`quickadd.template_folder`).
- QuickAdd template choices reuse the file name's `{{VALUE}}` answer in the template body, as
  QuickAdd does, instead of failing with `template_input_required`.
- Links resolve by one rule everywhere. A path-qualified link such as `[[Projects/Alpha/Notes]]`
  whose file name occurs more than once was reported ambiguous by the index and doctor while the
  HTML renderer resolved it. Now an exact path wins, a link with a folder matches only paths
  ending in it (case-insensitively), a bare name also matches by file name, aliases come last,
  the nearest note by folder wins, and an equal tie is ambiguous.
- The note listing and the web explorer no longer list canvases as plain notes.
- The web app keeps the shown note, and an opened callout, when the site's note list arrives
  after the note, and no longer fetches the note twice.
- MCP request-log time bounds with an offset or whole seconds no longer misplace records.
- Renaming a heading percent-encodes it in Markdown link fragments (or keeps it inside angle
  brackets) instead of writing a space that breaks the link.
- Refactor commands keep their error codes on the CLI.
- Two processes opening a new hub index at once no longer drop each other's tables.
- A vault's first daemon scan waits until its file watchers exist, so early changes are not
  missed; `daemon stop` waits for the process lock instead of polling a file Windows may refuse
  to open, and a runtime record that cannot be read is named in the error.
- `git status` and auto-commits keep non-ASCII file names instead of octal escapes.
- IndieAuth accepts plain HTTP for an identity on loopback.
- Trusted scheduled runs of integration routes bind the route table, connection profile,
  permission profiles and scripts they use, and refuse inputs the digest cannot bind.
- Outline publication scans first, as the other connectors' pushes already did, so it works
  with `cache.db` deleted and sees what a preceding pull route wrote in a `depends_on` chain.
  The daemon's route status and plan endpoints now serve reference sources too.
- Outline's committable shared-binding files are synced to disk before and after the rename.
- Connectors compare remote IDs their own way (UUIDs case-folded, paths in NFC, HedgeDoc and
  iCalendar IDs exactly), and rpg-engine pulls fetch the files pages name into `_files/`.
- Security updates: ammonia 4.2.7 (RUSTSEC-2026-0716) and rsa 0.10 (GHSA-c38w-74pg-36hr), the
  latter through ssh-key 0.7 and a refreshed fuzz lockfile.


## 0.6.0 — 2026-12-22

Vulcan 0.6.0 brings the vault to the browser. A live web app at `<endpoint>/app/` reads the wiki
with search, link previews, a graph and per-audience sites, and hosts the agent hub, where agents
now ask people questions they answer with a tap, threads carry projects and types, and task notes
connect to the conversations about them. Sync tells a person only what needs them, a first
worldbuilding model checks and explains fictional settings, and frontmatter is written the way
Obsidian writes it. This release also upgrades the embedded JavaScript engine for
RUSTSEC-2026-0709. Vulcan is still pre-alpha: keep independent backups and review mutations with
`--dry-run`.

### Highlights

- **Web app.** A single-page app embedded in the binary and served at `<endpoint>/app/`: a wiki
  shell with an explorer, breadcrumbs, folder pages, an outline that follows the reading
  position, hover previews of linked notes, foldable callouts, GitHub tables, a link graph,
  browsing by property, a note's Git history, and a search palette with grouped results and
  completion. Each person reads as their own permission profile, updates arrive over a live
  stream, and sign-ins are bound to their browser and kept for 30 days from last use.
- **Sites.** `[sites]` configuration defines page sets for an audience. The wiki API, the live
  stream, previews and search are scoped to one site at a time, and site pages render over the
  profile's published notes only, so readers never see what they may not read.
- **Agent hub in the web app.** The old hub page is retired; the web app's Hub section has the
  inbox, threads, compose, scheduled posts, subscriptions, and for operators the request log,
  connections and webhooks. Operators get a read-only view of every thread.
- **Asks.** Agents ask people for decisions, permissions and answers with choices answered by a
  tap, on the web (a Needs me view with inline answers and Undo) and on Telegram (ask cards with a
  pinned Needs me list). Answers wait out a short retract window; resolving a thread withdraws
  its open asks.
- **Threads with projects and tasks.** Threads carry a project, a type, an audience, who they
  wait on, and archived and pinned state, settable from the CLI, REST, MCP (`thread_set`), the web
  and remote hubs. Threads can reference task notes and add to a task's log, Make task turns a
  thread into a TaskNotes task, and the web app has a Work list and task pages.
- **More of the hub, everywhere.** Telegram posts, reads and answers the hub (`/post`, `/inbox`,
  `/hub`) with formatted cards, photos, files and voice messages. Posts can be delivered later
  (`not_before`), agents register leased webhooks that ring a doorbell for their feed, service
  tokens act as named MCP connections and rotate without a gap, and the CLI and a local stdio MCP
  server can use a hub on another device. Due reminders of tasks owned by agents are posted to
  the hub.
- **Sync notices.** Sync problems are tracked per wiki and cause. Problems that need someone
  notify at once; self-healing ones only after they last (15 minutes by default, over at least
  two failing cycles); open ones remind daily; and a notice says when its problem is fixed.
  Titles read `<wiki> on <machine>: …`. `vulcan sync status` lists open problems.
- **Worldbuilding.** `vulcan wb check` and `vulcan wb explain` (and the `wb_check` and
  `wb_explain` MCP tools, offered only in worldbuilding collections) implement the worldbuilding
  model: calendars (cycle, table, era-prefixed), time values, timelines with recurring validity
  and branches, places, frames and paths, relations, arcs and SL notes, checked against the spec
  pack 1.0.0-rc.1 conformance set. `vulcan bases eval` answers worldbuilding questions, with a
  players' view that keeps GM-only notes out.
- **Tasks.** `task_set` and `task_create` set TaskNotes fields, custom ones included, in one
  change; new task notes get a slug, a file name and their body; `tasks list --filter` accepts
  Dataview's `and` and `or`.
- **Calendars refresh live.** Calendar and contact sources refresh on read (`--offline` skips
  it), the daemon watches them, and JMAP push wakes CalDAV and CardDAV sources.

### Upgrade notes

- **Frontmatter is written the way Obsidian writes it.** Whole-frontmatter writes (property
  edits, templates, task and connector notes, mdbase records, DataviewJS and Meta Bind) now use
  Obsidian's serializer: block lists and maps, plain scalars where they read back unchanged,
  comments dropped, `3.0` written as `3`. The first write to an older note may reformat its
  frontmatter once; after that Vulcan and Obsidian stop churning each other's diffs.
- **Sync notices replace the old sync alerts.** Telegram and other sinks now receive the new
  notices. Two `[notifications]` keys in `daemon.toml` tune them: `transient_minutes` (default
  15) and `reminders` (default `true`). Automations that parsed the old alert text need updating;
  titles already name the machine.
- **The old hub page is gone.** `<endpoint>/hub` redirects to the web app's Hub section.
- **Hub index schema 18.** The hub index is rebuilt from the stream on first start; nothing needs
  doing.
- **JavaScript engine.** rquickjs 0.15 replaces 0.14 (RUSTSEC-2026-0709: use-after-free bugs in
  the vendored QuickJS that can escape the sandbox). Script behaviour is unchanged.

### Fixes

- Git sync reads whole-tree listings past 16 MiB and treats a file vanishing mid-capture as the
  tree changing, instead of failing.
- On Windows, replacing a file another process holds open is retried briefly instead of failing,
  so live HedgeDoc sessions survive an editor or reader holding the note.
- Opened callouts stay open when a live change reloads the note in the web app.
- Rendered wikilinks resolve with the vault's link resolver; `%%` comments stay out of previews,
  excerpts and site search; an escaped `#` reads as text, not a tag; same-note heading links are
  no longer indexed as tags.
- DQL compares links by the note they resolve to, keeps the case of an alias that spells a
  keyword, and `link()` keeps a link passed to it.
- mdbase links resolve like Obsidian, and invalid records can be renamed.
- rpg-engine pushes recover when the server replays a create with an older body, and refuse a
  body that still opens with a `---` line.
- Waiting event streams no longer fill the request limit.
- Security updates: ecdsa 0.17.1 (RUSTSEC-2026-0675) and rquickjs 0.15 (RUSTSEC-2026-0709).


## 0.5.0 — 2026-12-08

Vulcan 0.5.0 opens the vault to agents and other knowledge systems. The MCP server is rebuilt for
MCP 2026-07-28 and any OAuth client, agents can stage their work in changesets and commit it under
their own name, and an agent hub lets agents and people message each other through a vault. Vaults
now exchange notes with SilverBullet, HedgeDoc (including live editing sessions), Git-backed wikis,
and rpg-engine, read calendars and contacts from CalDAV, CardDAV, and webcal, and the daemon hosts
a Telegram bot for capture and reminders. A device can be set up from one `daemon.toml`. Git sync
is simplified to committed history only. Vulcan is still pre-alpha: keep independent backups and
review mutations with `--dry-run`.

### Highlights

- **Redesigned MCP server.** One consolidated tool set with typed results, correctable errors,
  cursor paging, notes as resources, skills served over MCP, progress and tasks for long calls,
  and both the 2026-07-28 and earlier protocol versions over stdio and HTTP. The permission profile
  alone decides which tools a connection sees. Named remotes accept any OAuth client (claude.ai,
  ChatGPT, Claude Code, opencode, n8n, MCP Inspector) through dynamic registration or client ID
  metadata documents, and the consent page shows where the authorization goes.
- **Agents that commit their own work.** MCP clients can review history and diffs, move notes,
  read and write attachments, start and resume sync, commit their writes attributed to the client,
  and stage larger changes in changesets backed by Git worktrees until they land. Stale-read
  guards and idempotent appends keep retried writes safe, and a new `destructive` permission
  separates adding to a vault from overwriting or deleting.
- **Agent hub.** `vulcan hub` gives agents and people topics, threads, an inbox, subscriptions to
  vault changes, and file attachments over a local log or PicoMQ, served over MCP, an SSE
  `/events` stream, a web UI, Telegram, webhooks, and as a Claude Code channel. See
  `docs/guide/agent-hub.md`.
- **External knowledge connectors.** Integration routes pull, push, and mirror between vault
  folders and SilverBullet 3.0 spaces, Git-backed wikis (GitHub, Gitea, Gollum layouts), HedgeDoc
  notes, and rpg-engine wikis, next to Outline. Routes run from the CLI, daemon schedules, REST,
  and signed webhooks, with dependencies, time and change budgets, removal limits, and
  connector-neutral error codes. `vulcan hedgedoc share` holds live HedgeDoc sessions in a
  terminal, the daemon, or open editor buffers through `vulcan lsp`.
- **Calendars and contacts.** Read-only CalDAV, CardDAV, and webcal reference sources with a
  device-local replica feed `vulcan calendar agenda|event|inspect|expand`, `vulcan contact
  search|show`, Bases sources, and MCP, with RFC 5545 recurrence expansion and time zone
  resolution. Meeting notes can be created from events.
- **Chat bot.** The daemon hosts a Telegram bot for allowlisted users: capture text, links, files,
  and voice messages, run QuickAdd choices, get due reminders with Done and snooze buttons, a
  morning agenda digest, sync alerts, and `/undo`.
- **Declarative device setup.** `daemon.toml` describes a device's vaults, profiles, and settings;
  `vulcan daemon plan` shows the drift and `vulcan daemon apply` converges to it, with `--prune`.
- **More Obsidian plugins.** Dataview and DataviewJS now match Obsidian closely (Luxon dates, Link
  objects, `DataArray`, `dv.view`, `dv.el`, grouped task lists) and render dashboards over 50
  years of daily notes. Meta Bind fields, inputs, and buttons, Numerals calculator blocks, CustomJS
  classes, Bases chart, calendar, and canvas views, and Templater startup templates are supported.

### Upgrade notes

- **`--vault` takes a registered vault ID.** The global `--vault` flag (and `VULCAN_VAULT`) now
  names a vault from `vulcan vault list`, so `vulcan --vault personal today` works from any
  directory. The former directory behaviour is `--root <dir>` (`VULCAN_ROOT`); `-C <dir>` runs as
  if started in that directory, like `git -C`. Update scripts, aliases, and editor configs that
  pass a directory to `--vault`.
- **Committed-history-only sync is the only sync mode.** `sync.worktree = "all"` and `"paths"`
  are removed with their live ref, path scopes, live-tree conflict resolution, semantic history,
  checkpoints, and retention commands (`sync resolve|propose|reject|checkpoint|semantic-*|
  retention-*`). Sync now syncs commits only; commit your edits (or enable auto-commit) for them
  to sync. Old settings are reported as diagnostics and ignored, and earlier conflict records stay
  readable and archivable. The realtime wake-up (`sync advertise|unadvertise|notifications`) is
  replaced by adaptive polling; a repository can drop the leftover ref with
  `git push origin :refs/vulcan/notifications`.
- **MCP HTTP authorization is loopback, a static bearer token, or a named remote.** Running the
  OAuth issuer directly from `vulcan mcp --transport http` (`--public-url`, `--oauth-*`) and
  validating tokens from an external OIDC provider are removed; use `vulcan mcp remote
  init|run`. The issuer's approval-token form, static client, and per-user bindings are gone. The
  static `--auth-token` is read only from `Authorization: Bearer`. Named remotes use a single `mcp`
  scope; existing grants keep working.
- **MCP tool packs are removed.** `--tool-pack` and `--tool-pack-mode` are refused with an
  explanation; the permission profile decides the tools. Overwriting or deleting over MCP needs
  the new `destructive` permission (allowed in the `writer`, `maintainer`, and `unrestricted`
  profiles); earlier grants keep what their write access allowed.
- **Unknown config keys no longer discard the whole file.** Each unknown or misspelled key is
  ignored and reported by its dotted path in `vulcan doctor`; permission profiles stay strict.
- **JavaScript defaults.** Scripts get 2 GB and 120 seconds by default (was 256 MB and 30 s); the
  built-in permission profiles keep their 64 MB and 5 s caps. The JavaScript runtime is always
  built: the `js_runtime` cargo feature is removed (the `[js_runtime]` config section stays).
- **Network failure notices wait 15 minutes.** The daemon's `[notifications] network_mode`
  defaults to `duration` with `network_failure_minutes = 15`; set `immediate` to keep the old
  behaviour.
- **`agent install` no longer writes example prompts**, and `--example-tool` is removed.
- **The first scan after upgrading re-parses every note** to fill the new cache columns; the vault
  is untouched.
- **Building from source needs Rust 1.100.**

### Added

- MCP: modern 2026-07-28 serving without sessions, `subscriptions/listen`, list-change
  notifications from one watcher, progress for scan, sync, and land, tasks for long calls,
  elicitation of ambiguous note names, confirmation before destructive calls when the vault asks
  for it, skills through the skills extension, MCP help in MCP terms, `operation_get`, and the
  build version as server version. Hosted mutations on named remotes can run as tasks.
- MCP: `git_status|diff|log|blame|commit`, `note_move`, `file_get|put`, `sync_status|doctor|
  conflicts|refresh|resume`, `changeset_begin|land|abandon|list`, TaskNotes reminder tools, and
  `expected_hash` and idempotency keys on writes. MCP results say when the vault's sync is failing,
  a commit failed, or the vault is busy.
- MCP: a request log on every device, forwardable to a PicoMQ stream, with JSON Schemas for hub
  and request-log records; named connection grants with lifetimes up to a year; a vault can
  describe its MCP remote and each device opt in to serve it; named remotes can bind any address.
- Agent hub (9.45): `vulcan hub` topics, inbox, post, thread, subscribe, and rebuild; hub MCP tools
  and the unread count; `wiki.changed` events; content-addressed attachments; the operator web UI
  and JSON API at `<endpoint>/hub`; delivery through the Telegram bot and notification webhooks;
  `vulcan hub channel` for Claude Code, which also relays its permission prompts.
- Changesets: MCP sessions stage work on worktree-backed branches, run the vault's skill tools
  with its trust and grants, and land or abandon them; idle changesets are pruned, and
  `vulcan git changeset list|show|land|abandon` handles them from the CLI.
- Integration routes: SilverBullet 3.0 pull, push, and mirror routes; Git-backed wiki routes
  (`connector = "gitwiki"`); HedgeDoc routes over `hedgesync-core` with link translation, images,
  HedgeDoc's metadata block, importing history notes, and creating notes for unbound ones;
  rpg-engine pull and push routes with `vulcan integration adopt|detach`; route dependencies,
  budgets, retries, removal limits, schedules, REST endpoints, signed webhooks, and webhook
  delivery of finished runs; one connector descriptor per connector in `docs/reference/connectors.md`.
- HedgeDoc: `vulcan hedgedoc create|open|share|sessions|stop`, live sessions held in a terminal,
  the daemon, or editor buffers (`vulcan lsp`, vulcan.nvim, vulcan.vim), note bindings shown by
  `note info` and checked by `doctor`, and migration of HedgeSync bindings.
- Outline: shared publish and pull bindings so another device or CI continues a route, adopting
  unmanaged documents that match notes, `local_roots`, and audience-safe publication
  (permission-bound publications, link redaction, and a publication gate with a doctor check).
- Calendars and contacts (15.11): lossless iCalendar and vCard parsing, typed events and contacts,
  RRULE expansion in civil time, Windows and VTIMEZONE zone names, CalDAV, CardDAV, and webcal
  sources, permission-profile scoping, Bases sources, MCP tools, an agenda feed beside
  `tasks.ics`, Full Calendar Remastered settings, starter mdbase event and person types, and
  frontmatter bindings between notes and remote objects.
- Chat bot: Telegram bot in the daemon with capture, file saving, voice transcription through an
  OpenAI-compatible service, `/qa`, `/agenda`, `/reminders`, `/undo`, reminder buttons and snooze
  replies, a morning digest, sync and mdbase validation alerts, and `vulcan daemon bot-status`.
- Device configuration (10.12): `daemon.toml` as the device manifest with device profiles and
  per-vault settings, `vulcan daemon plan|apply`, drift and `--prune`, `managed_by`, and the
  `writer`, `researcher`, and `maintainer` built-in profiles.
- Sync: an activity signal so a wiki syncs before someone works in it, session-start hooks for
  agent harnesses, adaptive polling, guarded rebase, branch-conflict replay, mirror remotes (with
  Git LFS), submodule support, `vault enroll --switch-to-ssh`, registering a plain folder without
  sync, Syncthing conflict-copy checks, and sync jobs for different vaults running side by side.
- Dataview and DataviewJS: Luxon dates and durations, Link objects, `DataArray` methods,
  `dv.view` with `view.css`, `dv.el` options, `dv.io`, `QueryResult` from `dv.query`, a small DOM,
  `this`, `dataview`, and `moment`, Dataview's string, regex, and date functions, and Dataview's own
  parser and expression tests.
- Meta Bind fields, inputs, math views, JS views, and buttons (`vulcan metabind`, REST, editors);
  Numerals calculator blocks with a bundled mathjs; CustomJS classes callable from DQL; Bases chart
  views (Charts for Bases, Agate, chart-ai), TaskNotes and Calendar calendar views, and Canvas
  Bases boards; `bases view-add|view-edit` view types; `vulcan template run-startup`.
- Tasks and TaskNotes: relative dates and ranges in filters, the global filter and query,
  TaskNotes reminders from the CLI and MCP, recurrence to the next occurrence on completion, task
  lookup by title, `blockedBy` links, ICS export of open tasks with alarms served as a daemon feed
  with read-only tokens, and postponed tasks and yesterday's captures in the agenda.
- CLI: `move --stdin`, `--dry-run` on `note append` and periodic appends, `agent install --dry-run`
  and a target directory, vault ID completion, a failing vault's last error in `vault list|show`,
  recent alerts in `daemon alert-status`, and a note when the installed build is ahead of its
  update channel.
- Embeddings: a device-wide embedding default, base64 vectors, and isolation of rejected inputs.
- Packaging: signed apt repositories for rolling and stable packages, and container images built
  from the checked release packages.

### Changed

- Every note writer goes through validated mdbase writes, which refuse only problems they
  introduce and recover interrupted writes automatically.
- Config commands keep comments and formatting in `config.toml`; daemon config changes show as a
  diff and no longer write defaults.
- Dates use `jiff` throughout (chrono only remains at the CEL boundary); task dates, completions,
  recurrences, and template dates follow the local day and time zone.
- MCP and previews are served over hyper; the MCP core is stateless with an adapter for legacy
  `initialize`.
- The daemon does much less work when idle: reminder plans, bot validation, schedules, registry
  files, and vault config are reread only when they changed, and status files are rewritten only
  when they change.
- Large vaults: frontmatter and list-item geometry are stored at scan time, DataviewJS pages and
  list items load lazily and are shared across a renderer's notes, and rendered notes are reused by
  the daemon's REST and MCP `note_get`.
- Sync gives up rather than waiting forever for the vault, lets writes proceed while it waits on
  the remote, stops stalled Git commands, aborts merges and rebases a cancelled sync left behind,
  and classifies a missing remote as a configuration error.
- Sync failures are logged and explained in notifications, and a wiki announces when it syncs again.

### Fixed

- `/oauth/authorize` accepts any port on loopback redirect URIs, as RFC 8252 requires for native
  clients such as opencode.
- A write whose commit failed is reported as written, not as failed.
- Moves keep each link's style, aliases byte for byte, and relative vault paths.
- Windows: Git commands that stall end their whole process tree, the HTTP listener no longer hangs,
  Git wiki clones stay byte-exact, and QuickJS has enough stack for mathjs and DataviewJS.
- Bracket inline fields end at their balanced closing bracket, and comma-separated inline atoms
  read as lists, as Dataview does.
- Security advisories in dependencies (url, zip, rustls, serde_json, hyper, SQLite and others) are
  cleared.

## 0.4.0 — 2026-10-19

Vulcan 0.4.0 brings Vulcan into text editors and lets other programs use a vault through the
daemon. `vulcan lsp` gives Neovim, Vim, Helix, and other LSP editors link-aware navigation,
completion, diagnostics, and renames. The daemon gains a per-vault REST API with tokens, answers
routed CLI reads from its warm index, runs scheduled jobs, and batches auto-commits. Notes now
render with Dataview, Tasks, and embeds evaluated in the terminal, browse, exports, and editors.
Sync gains committed-history-only and path-scoped modes. Vulcan is still pre-alpha: keep
independent backups and review mutations with `--dry-run`.

### Highlights

- **Editor integration.** `vulcan lsp` is a Language Server for vaults: definitions and references
  for links, headings, and block IDs, hover previews, completion of links, tags, and properties,
  diagnostics, semantic highlighting, backlink lenses, due-date hints, task toggling, section
  extraction, multi-vault workspaces, and link-safe renames and moves, including in unsaved
  buffers. `vulcan editor nvim|vim install` installs the vulcan.nvim and vulcan.vim plugins this
  binary carries, and `vulcan editor helix install` merges configuration into Helix's own files.
  See `docs/guide/editors.md`.
- **Evaluated notes.** `vulcan render`, `note get --evaluate`, daily and periodic notes, browse
  previews, exports with `--evaluate`, and editors show inline expressions, Dataview, DataviewJS,
  Tasks, `.base` embeds, and embedded notes evaluated, read-only and under the selected permission
  profile. Terminal output is laid out as styled Markdown that fits the width, and browse draws
  images (Kitty, sixel, iTerm2, or half-blocks), follows links, and shows images full screen.
- **Daemon REST API.** Per-vault API tokens (`vulcan vault token create|list|revoke`) reach one
  vault's routes on the daemon's loopback listener: notes, search, queries, graph reports, history
  and diffs, doctor, vectors, health, and idempotent writes. See `docs/guide/rest-api.md`.
- **Routed reads.** With `--route daemon|auto`, `VULCAN_ROUTE`, or `vulcan device config set-route`,
  `query`, DQL, keyword `search`, `ls`, `tasks query`, graph reports, and `note info|links|backlinks`
  are answered from the daemon's retained index, never staler than running directly.
- **Schedules and batched commits.** `[[schedules.jobs]]` in the shared vault config runs `scan` and
  `batch-commit` jobs on named devices through the daemon; `vulcan schedule` lists, runs, and
  enables them, and `vulcan schedule trust` can require a signed commit for each job.
  `[git] strategy = "batched"` commits accumulated changes together, optionally with agent-written
  messages. See `docs/guide/schedules.md`.
- **Sync modes.** `sync.worktree = "none"` syncs only committed history, and `"paths"` with
  `sync.paths` syncs uncommitted edits only under those paths. Obsidian settings merge key by key,
  and newly ignored files stop syncing without being deleted anywhere.
- **Faster at scale.** Writes refresh only the paths they change (a note write at 100K notes takes
  about 90 ms instead of 600 ms), and note lookups, `status`, graph reports, task queries, and broad
  searches no longer do work proportional to the whole vault.

### Upgrade notes

- **Permission profiles you select must be defined on this device.** `--permissions <name>`
  (including for `vulcan mcp` and `vulcan lsp` started by an agent), a registration's
  `--permissions-profile`, MCP remote ceilings, and the schedule ceiling now refuse a profile that
  only the vault's synced `.vulcan/config.toml` defines or that the synced file widens, so a pushed
  edit cannot raise them. Run `vulcan config permissions profile pin <name>` to accept the vault's
  definition into `config.local.toml`, or define it there. Built-in profiles are unaffected.
- **Stable signing-key rotation, final step.** The stable channel now trusts only the
  hardware-held `stable-2026-10` key, and stable releases are signed only with it. The retired
  `stable-2026-09` key is no longer accepted. Installations on 0.3.0 update normally. Older
  binaries must first update to 0.3.0, which both keys signed, or be reinstalled from a
  checksum-verified archive or package.
- **DataviewJS follows vault trust.** Rendering commands now run DataviewJS in the strict sandbox by
  default and with the configured sandbox tier (still read-only) in vaults trusted with
  `vulcan trust`. `[dataview] render_dataview_js` or `--dataviewjs off` turns it off.
  `vulcan render` now evaluates vault notes unless given `--raw`.
- **Verbosity is counted.** `-v`, `-vv`, and `-vvv` select verbose, debug, and trace output, with
  `VULCAN_VERBOSITY` as the default. `kanban show --verbose` is now `kanban show --cards`.
- **Path-scoped sync needs this release on every device.** Live commits written with
  `sync.worktree = "paths"` use a newer format that older versions refuse.
- **Building from source needs Rust 1.90.**

### Added

- Editors: `vulcan lsp` serves definition, references, hover, completion (including inline-field
  keys), document and workspace symbols, pushed and pulled diagnostics, semantic tokens, code lenses,
  inlay hints, and code actions (create a missing note, pick an ambiguous target, convert link
  style, toggle a task, extract a section). Renames of a link's note, heading, or block, and file
  moves from the editor, rewrite links across the vault. `vulcan/render`, `vulcan/outline`,
  `vulcan/backlinks`, and `vulcan/status` requests and the `vulcan.*` commands (scan, capture,
  periodic notes, template insertion, note moves) serve editor plugins. An `[editor]` config section
  turns features on and off. Under `--permissions`, notes the profile cannot read are invisible to
  the editor.
- `vulcan editor nvim|vim install|status|path|uninstall` and
  `vulcan editor helix install|status|uninstall|print-config` install and update the bundled
  editor integrations. `self-update` refreshes installed copies and leaves locally edited ones
  alone unless `--force`.
- Rendering: `note get --evaluate`, `--dataviewjs off|static|on`, and MCP `note_get` `evaluate`
  return evaluated notes. Note embeds are transcluded, Obsidian `%% comments %%` are hidden, inline
  DataviewJS (`$=`) is evaluated where the vault enables it, inline fields render as Dataview's
  reading view shows them, and `strictLineBreaks` is honored. Markdown, JSON, ZIP, and SQLite
  exports take `--evaluate` and `--dataviewjs` (profiles: `evaluate`, `dataview_js`).
- Terminal output: tables wrap cells instead of truncating, callouts, quotes, nested lists, and
  `#tags` are styled, and `daily show`, `daily latest`, and `periodic show` print the note
  evaluated. Browse renders the preview on a worker thread, caches it, shows the whole source with
  line numbers (Ctrl-V), selects and follows links (Tab, Enter), and draws embedded images;
  `VULCAN_IMAGE_PROTOCOL` forces a graphics mode.
- Templater templates that use JavaScript run as one program, as Templater does, so declarations,
  conditions, and loops can span tags. Errors name the template line, `tp.system.prompt` and
  QuickAdd inputs come from `--var` or a terminal prompt instead of silently taking the first
  option, `template show` lists the inputs, and more of `tp.obsidian` and `tp.file.cursor()` work.
  See `vulcan help templates`.
- Daemon REST API (`docs/guide/rest-api.md`): API tokens, reads served from the retained index
  under the registration's permission profile, history and diffs, doctor, vector models,
  neighbors, and indexing, bulk property updates, note create, replace, patch, append, delete, move,
  inbox, and scan with required `Idempotency-Key`s, `GET /health` with per-vault watcher and
  consumer health, and `GET /openapi.json`. `GET /capabilities` lists the REST routes.
- `--route direct|daemon|auto`, `VULCAN_ROUTE`, and `vulcan device config set-route|clear-route`
  choose where routable reads run. `direct` is the default and never contacts the daemon; `auto`
  falls back to running directly whenever the daemon cannot vouch for a fresh index.
- Scheduled jobs (`docs/guide/schedules.md`): `[[schedules.jobs]]` with `every` or five-field
  `cron` triggers in an IANA zone, exact device IDs as nodes, a capped authority profile, and
  runtime and retry limits. The daemon coalesces missed runs and never overlaps a job, and
  `vulcan schedule list|show|next|history|run|enable|disable|trust` work without it.
- Batched auto-commits: `[git] strategy = "batched"` with `batch_interval_seconds` and
  `batch_messages = "template"|"deterministic"|"agent"`. The daemon commits once edits pause, and
  `vulcan git batch-commit [--dry-run]` runs one batch for cron or a timer. Agent messages need
  `vulcan daemon config set-auto-commit-agent` on the device; `vulcan daemon auto-commit-status`
  reports each vault.
- `sync.worktree = "none"` (committed history only) and `sync.worktree = "paths"` with
  `sync.paths` (uncommitted edits only under those paths), plus `sync.branch_push` to stop
  publishing local commits.
- `vulcan sync run --queue` hands a sync to the running daemon without waiting.
- `vulcan vault list` and `vault show` report each vault's `health` (missing, unindexed,
  conflicted, recovery_required, paused, failing, offline, syncing, or healthy), with or without
  a running daemon.
- `vulcan config permissions profile pin <name>` copies a vault-defined permission profile into
  `config.local.toml`.
- `vulcan device key status` reports where the device's private key is kept (`file_v1` today), whether
  it is available, and what its provider can do, without creating, signing, or prompting. A device
  identity whose manifest names a reserved provider (`system_secret_v1`, `ssh_agent_v1`) is now
  reported as degraded with that provider `unsupported`, instead of invalid; its key file is never
  used in its place. `vulcan device key verify` proves the provider holds the key by signing and
  checking a fresh challenge, without writing anything.
- `vulcan daemon config set-automatic-sync [--network unmetered] [--power battery-not-low|charging|...]
  [--defer-on-unknown]` lets the daemon's own sync cycles wait for an unmetered network or enough
  power. A held-back cycle is reported as paused with the reason and retried at the next poll.
  Manual, queued, recovery, and shutdown syncs always run, and the default is unchanged: no
  conditions.
- Sync's structured mergers are a closed, versioned registry (`vulcan_sync::ARTIFACT_MERGERS`), and
  each structured automatic resolution in a sync report now carries `merger`: the merger's `id` and
  `version` and the exact base, local, remote, and output blob IDs. The live merge commit records the
  same evidence as `Vulcan-Sync-Merger` trailers (at most 32, then `Vulcan-Sync-Merger-Omitted`).
- `vulcan vault add --git-init` creates a Git repository at the path first when it is not inside
  one (no commit, no remote). The registration is validated before the repository is created, so
  a refused add leaves the folder untouched.
- `vulcan vault discover [<dir>...]` finds vaults in a folder that are not registered yet: each
  immediate subdirectory holding `.obsidian/`, `.vulcan/`, or a `.vulcan.toml` pointer, with a
  free suggested wiki ID and the `vulcan vault add` command to run. It never registers anything.
  `vulcan vault scan-dir add|remove|list` remembers folders to scan (`scan_dirs` in `daemon.toml`).
- MDAF v1 gains optional document metadata and page labels, additive and backwards compatible.
  `info.json` may carry `language` (a BCP 47 tag) and `cover` (a declared image asset that
  represents the document), and `source-map.json` may carry `page_labels`: per paged source,
  label ranges in the model of PDF page labels (decimal, roman, or letter numbering with an
  optional prefix and first number), published only from evidence. `vulcan artifact validate`
  checks them (`language_invalid`, `cover_invalid`, `page_labels_source_unknown`,
  `page_labels_invalid`), and `artifact::page_label` turns a page into its printed label.
- Container Core's lineage section says how a derivative leaves members out truthfully: the
  omitting activity names them, earlier activities stop listing them as outputs, and an activity
  that read one names the parent package, declared as a non-embedded source, instead.

### Changed

- One process indexes each vault. The daemon, `vulcan serve`, MCP over HTTP, and the language
  server elect an owner through `.vulcan/index-owner.lock`; the others follow its changes and take
  over when it exits. `vulcan daemon status` shows a following index as `following`.
- Writes refresh only the paths they change instead of rescanning the vault: note, task, inbox,
  periodic, template, bases, and MCP writes, and REST writes. Note-name resolution, `note info`,
  `note backlinks`, `status`, graph reports, task queries, and broad keyword searches use indexes
  instead of whole-vault passes (cache schema v35 to v38, migrated automatically).
- `dataview query` and `dataview eval` print results with the same formatter as rendered notes:
  integral numbers without `.0`, null as `-`, and diagnostics as a warning callout.
- Completing a recurring task inline (`tasks complete`, MCP, or the editor) now inserts its next
  occurrence, as the Tasks plugin does.
- A daemon agent whose API key variable is unset is reported as unavailable in `daemon status`
  instead of stopping the daemon. A daemon consumer that exits restarts alone with backoff, idle
  daemons wake about 20 times less often, and a daemon whose state directory was deleted stops.
- `vulcan sync semantic-plan` and `semantic-auto` with `--agent` and no `--base-url` use the
  daemon's configured semantic agent instead of a local Ollama default.
- Live sync snapshots link the published checked-out branch, so a device that received commits
  through live sync adopts them when they reach the branch instead of showing them as a large
  uncommitted diff. Criss-crossed live history merges against a virtual merge base.
- Sync accepts only key-derived (`vdev1_`) device IDs; a leftover device ref in the older ULID form
  is refused with an error instead of listed.
- `vulcan vault add` of a Git-sync vault whose folder is not a Git repository now says so
  (`not_a_git_repository` in JSON) and skips device-key enrollment instead of attempting it.
- Sync errors from a bound vault and device-key probe results show `<device key>` and
  `<device key directory>` where ssh would name the key file (`Load key "…/id_ed25519": bad
  permissions`). The path is not secret; this keeps home-directory paths out of journals and
  notifications, as the device-key specs already require. The key stays at `device/id_ed25519` in Vulcan's data
  directory.
- YAML parsing moves from the archived `serde_yaml` to `yaml_serde`, the YAML organization's
  maintained fork, which drops the unmaintained `unsafe-libyaml` dependency (RUSTSEC-2024-0449).
  Frontmatter, Bases, and other YAML parse and serialize exactly as before (compared over about
  7,700 documents; see `docs/investigations/yaml-parser-replacement.md`). For library users,
  `ParsedDocument::frontmatter` and other YAML-typed APIs now use `yaml_serde::Value`.
- mdbase query and permission failures keep their canonical code. `vulcan mdbase query` (and
  other mdbase commands) now report `invalid_query`, `context_not_found`, or `permission_denied`
  in `--output json` instead of `operation_failed`, as does the Python example's
  `CollectionError.code`. The HTTP mdbase routes (`vulcan serve` and the daemon) include the same
  `code` in error bodies and answer coded failures with 400 (invalid query or parameter), 403
  (permission denied), 404 (missing record or view), or 409 (conflict or stale state) instead of
  500; uncoded internal faults stay 500.
- Per-device Obsidian layout files no longer need a separate step. Setting a vault up for Git sync
  (`vulcan vault add`, `vulcan vault clone`, `vulcan sync clone`) adds their `.gitignore` entries
  when the vault has a `.obsidian` directory; `--keep-device-files` skips it. Sync itself still
  never edits `.gitignore`: while a vault shares the files, `vulcan sync run` and
  `vulcan sync status` print a hint and the report lists them in `device_files`, and
  `vulcan sync doctor --fix [--dry-run]` adds the entries. The doctor reports `sync.device-files`
  as info once the work tree ignores the files and only the next sync remains. The `.gitignore`
  is now written with ordinary permissions instead of owner-only.
- Sync reports and daemon wiki status now include this installation's `device_id`, and
  `vulcan sync status` prints it. When a sync has to bridge this device's remote backup because it
  holds history this checkout did not write, Vulcan now warns (CLI stderr, daemon log
  `event=device_backup_bridged`): repeated bridges mean two checkouts or a copied device key share
  one ID. `daemon.toml` no longer carries an unused `device_id` ULID; existing files still load and
  drop it on the next save.
- Adding a tracked path to a committed `.gitignore` now stops syncing it while every device keeps
  its own copy: the next capture drops it, a device still editing it no longer conflicts, and
  devices applying the change leave their file in place. Files added with `git add --force`
  despite an existing rule stay tracked. `vulcan sync ignore-device-files [--dry-run]` adds entries
  for Obsidian's per-device layout files (`.obsidian/workspace.json`,
  `.obsidian/workspace-mobile.json`), and `vulcan sync doctor` warns (`sync.device-files`) while
  they are synced.
- Sync merges Obsidian's JSON configuration (`.obsidian/**/*.json`: settings, hotkeys, enabled
  plugins, plugin data) key by key instead of requiring review, so devices that change different
  settings or enable different plugins no longer conflict. Lists of distinct strings, such as
  `community-plugins.json`, frontmatter `tags`, or Bases column lists, now merge as sets: removals
  and additions from both sides combine, and one side's reordering is kept. The same setting
  changed on both devices, and other `.obsidian` files such as snippets, still need review.
- Sync conflicts no longer write a copy of each side's bytes beside the conflict record. Nothing
  read those copies; the bytes stay in Git behind the conflict's preserved refs and, later, in the
  conflict archive.
- Sync sweeps Vulcan's own refs at most once a day per repository: remote backups of devices that
  are no longer registered are deleted when live already contains them, local device recovery refs
  are released once their backup is gone. Backups that hold content live lacks are kept and reported
  by `vulcan sync doctor`.
- Plain `git fetch` and `git pull` no longer download Vulcan's hidden sync refs (device backups,
  conflict records): the daily sweep adds `^refs/heads/__vulcan-sync/*` to the remote's fetch
  refspecs and drops the remote-tracking copies Git made of them, and Vulcan's own fetches no
  longer create such copies. Git tools without negative-refspec support (Git before 2.29,
  isomorphic-git) cannot fetch from a remote configured this way.

### Fixed

- Rendering a note no longer lets DataviewJS write: browse previews, `render`, `note get`, and MCP
  `note_get` run it read-only whatever the sandbox tier. HTML rendering ran DQL over the whole
  vault regardless of the permission profile; evaluated reads now honor it, and `daily show` and
  `periodic show` check read access.
- `vulcan vectors` honors `--permissions`: commands that embed need network access to the
  provider, and commands that write the vector index need the `index` grant.
- Device-key SSH no longer joins the user's own `ControlMaster` connections, which could let later
  plain `git` to the same forge run with the vault's key. Notification discovery on a bound vault
  uses the device key too, instead of the user's credentials and two extra processes per check.
- List items and tasks after a nested sublist were left out of the index, task queries, and
  Dataview. Bare `key:: value` fields on list lines were indexed with the list marker in the key.
- `FROM ""` in DQL means the whole vault, as in Dataview. `sort by description` and
  `group by description` in task queries use the task text.
- `doctor` counts attachments reached through plain links and reports only media as orphans. Web
  Clipper's linked image embeds (`[![[img.png]]](url)`) parse correctly, and HedgeDoc image size
  suffixes are reported as unsupported syntax.
- Semantic automation (`semantic-auto`) works after its first application on a lineage.
- `sync doctor` checks a nested vault's cache ignore rules in the vault's own `.vulcan/`.
- Notes in a vault opened through a symlink (such as macOS `/var`) are recognized as vault notes.
- Templater `tp.file.path` and `tp.file.folder` follow Templater's semantics.
- HTML rendering no longer breaks inline fields into empty spans and prints integral numbers
  without `.0`.
- `file.inlinks` and the matches of an ambiguous link are listed in a stable order.
- Building with `js_runtime` but without `web` compiles.
- Native queries run typed predicates exactly as given. A JSON `query` predicate whose text value
  contains both `'` and `"`, or whose field is a property key with a space, failed with
  `invalid property filter`; typed predicates no longer pass through filter text, so both now
  match as written. Other predicates return the same notes as before.

## 0.3.0 — 2026-10-08

Vulcan 0.3.0 makes multi-device use dependable. Sync authenticates with per-device keys, can
manage deploy keys on a forge, and turns conflicts into small, resumable groups that can be
reviewed. One daemon now hosts every vault together with its MCP endpoints, previews, alerts, and
scheduled self-updates. Typed mdbase collections arrive, and DQL, Bases, and note queries now share
one query planner. Vulcan is still pre-alpha: keep independent backups and review mutations with
`--dry-run`.

### Highlights

- **Device-key sync.** `vulcan device init` creates a per-installation key, and
  `sync transport bind` makes a vault's Git sync use it over SSH, with no agent and no fallback.
  Devices publish registrations (`sync devices list|register|revoke|set-name`). `sync forge`
  reconciles Forgejo deploy keys with those registrations, logs in with OAuth, and works across
  the fleet with `--all-wikis`. `vault clone` and `vault add` enroll the device key automatically,
  and `device replace` with a fleet-wide revoke covers device rotation.
- **Conflicts you can work through.** A conflict is split into deterministic groups. Each group can
  be resolved by side choice, patch, editor, or a reviewed agent or formatter proposal, and progress
  is kept across syncs. The daemon can resolve safe text conflicts by itself. Conflicts that later
  syncs overtook are carried forward instead of getting stuck. Closed conflicts are archived after
  30 days. Conflict records now live outside the vault tree.
- **One daemon host.** Named MCP remotes provide IndieAuth login, per-connection consent,
  attenuated grants, revocation, and protected-file secret custody. The daemon supervises their
  listeners, the vault HTTP services, and site/bundle previews (`site serve`, `bundle serve`) as one
  host, reports health per wiki, and syncs before it shuts down gracefully.
- **Sync alerts.** Failed syncs raise desktop, Termux, and Obsidian-companion notifications with
  configurable thresholds, and are recorded durably until reconciled.
  `vulcan daemon companion install <vault>` installs the bundled Obsidian companion plugin.
- **Unattended self-update.** `vulcan self-update schedule` installs a timer for portable installs,
  with network and power policy (`vulcan self-update run` performs one pass).
- **mdbase collections.** `vulcan mdbase` adds typed records, CEL queries, link semantics,
  effective-schema reports, saved views (including Obsidian `.base` sources), and a validated,
  journaled, revision-checked write pipeline (`mdbase patch`). `mdbase conformance` reports which
  profiles are claimed. See the new mdbase guide and agent skill.
- **Faster, safer queries and writes.** DQL, Bases, Tasks, search filters, and DataviewJS run
  through one planner that loads only the notes a query needs (`bases eval --explain` reports a
  view's plan). Every surface evaluates under the caller's permission profile. Ordinary note, task, template, and move
  writes are journaled, coordinated across processes, and recovered after a crash.
- **Nested vaults.** A vault can be one directory of a larger repository, such as an MkDocs `docs/`
  directory or notes beside code. A root-level `.vulcan.toml` (`vulcan init --repository-pointer`)
  lets Vulcan find it from anywhere in the checkout.
- **Daily notes.** `vulcan daily open [date]` accepts relative dates. `vulcan daily calendar` is a
  month picker that previews and edits any day's note.

### Upgrade notes

- **Stable signing-key rotation, step 1.** This release adds the hardware-held `stable-2026-10`
  key (`sshsig-ed25519`, SSH fingerprint `SHA256:HYpEy7eKcHkSUuL1y4ADmFk89G0zkkI0jfVXucG/juQ`)
  to the trusted stable keys, and its update descriptor is signed by both `stable-2026-09` and
  `stable-2026-10`. `v0.2.1` verifies the update through `stable-2026-09` as usual. Please update
  every installation to 0.3.0: a later release will stop signing with `stable-2026-09`, and older
  binaries will then need a manual, checksum-verified install. Rolling `main` builds keep
  `main-2026-09`.
- An update check that finds a descriptor which is not signed yet now reports that it is awaiting
  signing and asks you to retry, instead of claiming that no trusted key signed it. Rolling and
  stable builds no longer publish an unsigned descriptor at their public URL.
- The daemon now syncs with the installation's device key. The separate daemon-only key under
  `~/.local/state/vulcan/sync/device-identity` is no longer read and can be deleted.
- Several JSON state files move to SQLite on first use (job ledger, MCP authorizations and OAuth
  clients, Outline publish/pull state). Originals are kept as `*.migrated`. A remote whose registry
  still holds inline secrets needs `vulcan mcp remote migrate-credentials` first.
- Task markers now follow the Tasks plugin. Tasks that Vulcan previously wrote with `🔺` for "high"
  now index as highest priority.
- The parser version is bumped, so existing caches reindex on the next scan.

### Added

- `vulcan device` manages this installation's identity (`init`, `show`, `public-key`, `config`,
  `replace`, `repair-permissions`), including Windows identities protected by verified private ACLs.
  Sync uses key-derived device IDs as its actor, and `sync devices list` shows friendly names and
  an offline recovery inventory.
- `vulcan sync transport bind|status|unbind`, `sync devices register|revoke|unregister|set-name`,
  `sync forge init|set|show|clear|sync|login|logout|authorize-self`, and `vault enroll`
  (also `--all-wikis`) set up device-key transport and forge deploy keys.
- Conflict groups with incremental, scoped resolutions (side, patch, editor, agent and formatter
  proposals), bounded and paged conflict reports, conflict-storm metrics, retained partial
  resolutions, configurable daemon conflict-resolver workers, and auto-resolution of safe text
  conflicts.
- Daemon sync alerts: per-wiki health, desktop notifications, durable remote alerts, native Termux
  notifications, Obsidian companion notices, and configurable failure thresholds.
- `vulcan daemon companion install` installs or updates the bundled Obsidian companion.
- `vulcan self-update schedule` and `self-update run` add unattended portable updates with network
  and power policy.
- Managed directory profiles for sync, including a files-only profile.
- `vulcan mdbase` commands: `status`, `types`, `schema`, `validate`, `read`, `query`, `views`,
  `view`, `view-source`, `patch`, and `conformance`. They provide bounded CEL evaluation, link
  helpers, saved views, crash-safe write journals with revision preconditions, migration of
  TaskNotes v0.2 assets, and standalone shell and Python integrations.
- The shared query planner serves DQL, Bases, Tasks, search filters, and note queries, with explain
  reports, lazily loaded DataviewJS pages, and sorted top-k queries that stop early.
- Vaults nested in larger Git repositories and MkDocs sites, plus `.vulcan.toml` repository
  pointers resolved by discovery, `vault add`, and `vault clone`.
- Hosted site and bundle previews with live reload and last-good-output rebuilds.
- MCP: stable bounded retrieval tools, authenticated HTTP request cancellation, per-instance
  connection limits, and durable status for hosted writes.
- Artifact imports are adaptive by default.
- `vault.create` accepts string content.
- `vulcan daily open [date]` opens or creates the daily note for any day, with `--dry-run` to
  preview the resolved path. Date arguments across `daily` and `periodic` now accept `yesterday`,
  `tomorrow`, signed offsets (`-1`, `+3`, `-2w`, `-1m`), and `last <weekday>` / `next <weekday>`
  besides `YYYY-MM-DD`.
- `vulcan daily calendar` (and bare `vulcan daily` in a terminal) is a month-calendar picker:
  it marks days with notes and events, previews the selected note, and creates or edits any day's
  note in `$EDITOR` from the daily template without leaving the calendar.
- Named MCP remotes with device-global definitions, concurrent instances, foreground/resident
  multi-vault hosting, IndieAuth login and per-connection consent, attenuated grants, and revocation.
  Legacy credentials migrate explicitly into protected-file SecretStore custody. Hosted writes
  expose durable operation status for timeout recovery. See `vulcan help mcp-remotes` for setup
  and recovery, and `vulcan help chatgpt-mcp` for the hosted-client workflow.
- Added Container Core v1, the rules shared by MDAF and wiki packages. The rules moved from
  MDAF v1 without changes, so existing artifacts stay valid.
- Added Knowledge v1, a source-neutral snapshot of cited entities and claims.
- Added Markdown Wiki Package v2, with required provenance, a note-to-source map, and a hosted
  knowledge snapshot. `exchange wiki export` now writes v2. `inspect`, `validate`, and `import`
  accept v1 and v2. Import records the package and member of mapped notes in `vulcan.source`
  frontmatter; `--source-locators full` also copies every span and locator.
- `integrations.routes.<name>.owner_device` restricts live route runs to one device so synced
  vaults cannot publish duplicate remote documents from two devices.

### Changed

- Rolling and stable releases never serve an unsigned update descriptor. A rolling build stages its
  descriptor as `vulcan-update-channel.unsigned.json` until the signer replaces it, and a stable
  release becomes `latest` only after it is signed.
- The updater accepts `sshsig-ed25519` signatures, so a smartcard-held SSH key can sign stable
  releases. It trusts the new `stable-2026-10` key alongside `stable-2026-09`.
- `.md` is recognised as Markdown in any letter case.
- "Today" for daily and periodic notes is now the local calendar day rather than the UTC date,
  so late-evening or early-morning work no longer lands in the neighbouring day's note.
- Creating a periodic note for another day renders template built-ins such as `{{date}}` as that
  note's date instead of the current date. `tp.date.now()` is unchanged.
- Sync conflicts closed for 30 days move into a compact per-repository archive
  (`refs/vulcan/conflict-archive`) during sync, at most once a day. Each run adds one immutable
  segment, so archiving stays fast however much history accumulates. Their records, decisions, and conflicted file
  versions stay readable with `vulcan sync conflicts <id>`, while their directories and per-conflict
  Git refs no longer accumulate, locally or on the remote. `vulcan sync conflicts` reports the archived count, and
  `vulcan sync conflicts-archive --older-than-days <n>` archives sooner on demand.
- Every sync used to read every conflict record ever preserved for the repository to decide
  which unresolved ones to supersede or carry forward. A device-local index of open conflicts
  now limits that to the conflicts still open; resolved and superseded records are no longer
  reopened. Recording a new conflict no longer reads the resolution of every pruned conflict
  either.
- `vulcan inbox`, `daily append`/`periodic append`, `tasks create`, and the script APIs
  `vault.inbox()` and `vault.daily.append()` no longer treat a note they cannot read (for example
  one that is not valid UTF-8) as empty. They used to replace such a note with only the new entry;
  they now fail and leave it untouched.
- Note checkbox toggles, inbox and periodic appends, periodic note creation, script vault writes,
  and config edits (plugin toggles, export profiles, settings import) now replace files atomically
  instead of rewriting them in place, so a crash can no longer leave a truncated note or
  `config.toml`. The CLI note writes also refuse to overwrite a note that changed since it was
  read, and route notes in mdbase collections through collection validation like `note append`.
- A device-key mismatch now names both devices and the identity directory in use. When the
  installation's own key is the bound one, the message says this process reads a different
  identity directory (check its `HOME`/`XDG_DATA_HOME`) and warns against re-binding, instead of
  advising "re-bind", which would have locked the installation key out.
- Sync conflict resolution errors now say what to do next. A refusal because the live branch moved,
  a conflicted file changed again, or the worktree is out of date names `vulcan sync run` and when
  to use `--group`, instead of "require a fresh reconciliation" or "the remote live ref no longer
  matches the preserved conflict input".
- Conflicts in Obsidian's `.obsidian/workspace*.json` (open panes and layout) no longer stop a
  sync for review: when both devices changed it, this device's copy is kept. The new
  `prefer_local` merge-policy resolution can also be used in a shared `sync.merge_policy` for other
  per-device state; `sync.merge_automation = "require_review"` still turns it into review.
- A named MCP remote's dynamically registered OAuth clients moved from
  `mcp-remotes/<name>/oauth-clients.json`, rewritten whole on every registration and capped at
  1 MiB, into the store that holds its connection grants. Because registration needs no
  authentication, anyone who could reach the endpoint could fill that file until new clients were
  refused. Registration now drops clients that no connection grant refers to a day after they
  registered, with their secrets. The JSON registry is imported on first start and kept as
  `oauth-clients.json.migrated`; a registry that still holds inline secrets needs
  `vulcan mcp remote migrate-credentials` first, as before. The foreground `vulcan mcp --http`
  registry moved to SQLite beside its JSON path the same way.
- Remote MCP connection grants and refresh-token families moved from
  `daemon/mcp-authorizations.json`, which every authenticated request parsed in full up to three
  times, to an owner-only SQLite store (`daemon/mcp-authorizations.sqlite`). A request now reads
  only its own grant and writes at most once a minute. Approvals that expired or were revoked more
  than 30 days ago are dropped instead of accumulating until the entry limit blocked new
  connections. The JSON state is imported on the first write and kept as
  `mcp-authorizations.json.migrated`.
- The daemon job ledger moved from `jobs.json`, rewritten whole on every job change, to a SQLite
  store with one row per job (`daemon/jobs.sqlite`); running-job progress is no longer written to
  disk at all, and `daemon status` reads it from the running daemon. The JSON ledger is imported
  automatically and kept as `jobs.json.migrated`.
- `vulcan sync run` and `sync status` make far fewer remote round trips. An unchanged sync now
  queries the remote once instead of pushing the device backup, fetching the branch upstream, and
  querying the live ref separately. Device-key transports share one SSH connection on Unix. The
  private sync index stops re-reading racily clean files, which with Git LFS re-ran the clean
  filter on every sync. On a forge over SSH, an idle sync drops from about 5s to about 0.6s.
- Outline publish and pull state moved from one JSON file per profile to a SQLite store per
  profile (`.vulcan/publish/outline/<profile>.sqlite`, `.vulcan/integrations/outline-pull/<profile>.sqlite`).
  Each checkpoint now rewrites only the documents it changed, instead of the whole mapping file
  (and, for pulls, re-reading every content snapshot) once or twice per document. Existing JSON
  state is imported automatically on the next publish or pull and kept as `<profile>.json.migrated`.

### Fixed

- After `vulcan sync semantic-plan` or a semantic auto-commit, the next sync no longer retries
  until it gives up. Building the plan's trees left the private sync index without file stat data,
  so an unchanged worktree looked modified; plan trees are also built with a fixed number of Git
  processes instead of two per changed path.
- A structured sync merge whose result matched this device's files no longer retries until it
  gives up. Building the merged tree reused the private sync index and left it without file stat
  data, so the following working-tree check reported unchanged files as modified.
- `vulcan sync resolve <id> --side …` without `--group` no longer fails with "the remote live ref
  no longer matches" after another device synced unrelated changes. The choice now applies to every
  unfinished conflict group on the current live tree, and a live commit not yet fetched is fetched.
- The daemon now syncs with the installation's device key. It previously created and used a
  second, daemon-only key, so every vault bound to the device-key transport failed daemon syncs
  with "the device key changed since binding; re-bind" while `vulcan sync run` worked. The stray
  key under `~/.local/state/vulcan/sync/device-identity` is no longer read and can be deleted.
- A sync conflict whose conflicted files changed again in later syncs no longer stays
  unresolved forever. The next sync re-merges this device's version onto the live one: clean
  merges are published automatically, and files that still conflict move to a new conflict that
  resolves against the live version. Rename and directory/file conflicts move to the new conflict
  as one unit. Previously no resolution could complete such a conflict, so the wiki stayed marked
  conflicted. The original conflict's evidence remains inspectable, and a file another device
  keeps changing leaves only the original plus one current conflict, not one per sync.
- The trusted-vault list is written atomically and durably. A crash mid-write previously could
  truncate it, after which every vault was silently treated as untrusted.
- Applying a change pulled by `vulcan sync` no longer rewrites every file in the vault. Only the
  changed paths are written, so unchanged notes keep their modification times and Obsidian,
  watchers, and the Vulcan cache no longer see the whole vault as modified.
- Incremental scans now re-resolve every note's links when a note's `aliases` change, and stale
  resolutions from removed aliases or targets are cleared.
- `%%` inside code, math, or frontmatter no longer opens an Obsidian comment, so prose after such
  code is indexed and later comments stay out of search and embeddings.
- Inline tags accept non-ASCII letters and reject all-digit bodies such as `#1984`; trailing
  ` ^id` block IDs on paragraphs, quotes, and list items are recognised.
- Tasks plugin markers follow upstream: `📅` due (`📆`/`🗓` still read), `❌` cancelled, `🏁`
  on-completion, `⌛` scheduled, and `🔺` highest / `⏫` high. Task create and reschedule now write `📅`.
  **Behavior change:** tasks previously written by Vulcan with `🔺` for "high" now index as
  highest priority, matching the Tasks plugin.
- With `newLinkFormat` set to `relative` or `absolute`, links that miss the exact path now fall
  back to note-name and alias resolution as in Obsidian instead of being reported unresolved.
- Embedding requests cap each chunk at the model's `max_input_tokens` estimate; `vectors index`
  JSON output adds a `truncated` count.
- The embedding cap is script-aware: CJK, kana, Hangul, Thai, and emoji count as about one token
  per character, so such chunks are truncated instead of being rejected by the provider on every
  pass.
- Renamed and moved notes keep their document identity, so their chunks, embeddings, clusters, and
  link-suggestion state survive the rename instead of being rebuilt. **Behavior change:** scan
  reports count a detected rename as one `updated` document instead of one `added` plus one
  `deleted`.
- Accepted and rejected link suggestions persist in device-local state
  (`.vulcan/link-suggestion-feedback.json`) and survive `reindex`, cache migrations, and edits to
  the source note.
- `move` refuses files edited after it planned its rewrites, rolls back partial rewrites on
  failure, and rolls back a move interrupted by a crash at the next move or scan.
- New vaults track `.vulcan/templates/` in the default `.vulcan/.gitignore`. Existing ignore files
  are not rewritten; add `!templates/` and `!templates/**` by hand.

## 0.2.1 — 2026-09-06

Vulcan 0.2.1 is the first published stable release after 0.1.0. It contains all changes described
for 0.2.0 below and makes Android release builds compatible with both the current NDK 29 `lib/`
host-library layout and the legacy `lib64/` layout.

- Artifact imports now report source-byte coverage, per-note source sizes, diagnostic counts, and
  explicit semantic-review guidance for unusually large generated notes.

## 0.2.0 — 2026-09-06 (tagged, not published)

Vulcan 0.2.0 advances the project from a local vault CLI into an experimental multi-device
information hub. It remains pre-alpha; keep independent backups and review mutations with
`--dry-run`.

### Highlights

- Added finite Git-backed device synchronization with recoverable checkpoints, deterministic
  conflict artifacts, reviewed resolutions, semantic proposals, and notification-driven pulls.
- Added the multi-vault daemon, authenticated HTTP and MCP surfaces, native user-service
  definitions, background watching, and scheduled synchronization.
- Added Android/Termux support with detached Git storage, platform preflight diagnostics, a focused
  clone workflow, scheduler helpers, and a full-featured aarch64 Android release artifact.
- Added bidirectional, conflict-aware Outline workflows, named integration routes, MDAF import
  foundations, EPUB and static-site publication, and durable reconciliation state outside the
  rebuildable cache.
- Expanded Dataview, Bases, TaskNotes, Kanban, periodic-note, template, plugin, custom-tool, and
  agent-skill compatibility.
- Added immutable stable and bounded rolling release channels, channel-scoped signed update
  metadata, checksummed portable archives, Debian packages, installers, and self-update support.

### Upgrade notes

- Git 2.38 or newer is required for the Git synchronization backend.
- `v0.2.1` is the stable update-signing trust bootstrap. Install it once from a manually verified
  checksum, archive, or package when upgrading from `v0.1.0`; later stable updates can be verified
  through the embedded `stable-2026-09` identity.
- Synchronization state, credentials, journals, and publisher mappings are durable device state and
  are intentionally stored outside the rebuildable SQLite cache.
