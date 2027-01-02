# rpg-engine connector

**Status:** Pull routes implemented 2026-12-03; push routes, adopting, and detaching
implemented 2026-12-04 against rpg-engine's step 13d (protocol 18). `/v2/sync` (RFC 0003,
rpg-engine's step 17) implemented 2026-12-26 for the same pulls and pushes, with typed props
on push (see [API version 2](#api-version-2)); pulled props are not built yet. A two-way mirror is not built. Roadmap 15.8
(rpg-engine wikis).

rpg-engine is Eric's tabletop app. Its written wikis (a campaign wiki now, a world wiki later)
are exposed to integrations over a sync API, `/v1/sync`, agreed with rpg-engine as its step 13
(`~/rpg-engine/docs/design/step-13-plan.md` §3.9 and §4). This document is Vulcan's side of
that contract: how a route reads a wiki, what it writes into the vault, and what it keeps outside
the vault.

## Configuration

```toml
[integrations.rpgengine.profiles.campaign]
base_url = "https://rpg.example"      # the API is at <base_url>/v1/sync
wiki = "01JF…"                         # the wiki id rpg-engine shows with the token
token_env = "RPG_ENGINE_TOKEN"         # an integration token a GM minted for this wiki
# timeout_seconds = 30
# max_retries = 3

[integrations.routes.campaign-review]
connector = "rpgengine"
profile = "campaign"
direction = "pull"
authority = "review"                   # or "remote"
local_root = "Inbox/Campaign"          # a review folder, not the vault's canon
missing_policy = "retain"              # or "archive" with missing_archive
# excluded_documents = ["<page id>"]   # each with the pages below it

[integrations.rpgengine.profiles.lore]
base_url = "https://rpg.example"
wiki = "01JF…"
token_env = "RPG_LORE_TOKEN"           # a token whose integration may write
shelf = "people"                       # the shelf top-level notes go under: its id, or a campaign role
# query = "from notes where …"         # the notes pushed; default: all under local_root
# permissions = "players"              # the 9.41 audience the push publishes as

[integrations.routes.lore-push]
connector = "rpgengine"
profile = "lore"
direction = "push"
authority = "review"                   # the only authority: app edits are never overwritten
local_root = "Lore"                    # its notes are pushed; its folder notes become parents
# remote_roots = ["people"]            # overrides the profile's shelf
missing_policy = "retain"              # or "archive": trash the pages of removed notes
```

The token never enters the vault or config; `token_env` names the variable holding it. The
token's audiences decide what the route sees: a players' token (`all`) reads player pages, a GM
token (`all` and `restricted`) also reads GM pages. Push routes need `local_root`, one shelf
(`remote_roots` or the profile's `shelf`), and `authority = "review"`; a world's shelves have no
role except its locked `gm` shelf (rpg-engine's shelf redesign, RFC 0003 §6.7), so a world route
names its shelf by id; `"mirror"` routes are
refused at validation. A pull route and a push route over different folders give both
directions.

## API version 2

`api_version = 2` in the profile speaks `/v2/sync` (rpg-engine's reference:
`docs/design/sync-api-v2.md` in its repository). A v2 token is minted for one reader class,
`gm` (GM and player pages) or `readers` (player pages only, never writing), over one or more
wikis; the profile's `wiki` must be one of them. The route works as over v1. The client reads
v2 into v1's model, so the engines do not tell the versions apart:

- **Capabilities:** version 2 with `classes`, `canonical`, `links:id`, `anchors`,
  `strict-codes`, and `feed`; for push also `write`, `modes`, `idempotency`, `dry-run`,
  `preconditions`, `replace`, `redirects`, `conflicts`, and `files:wiki`, and a token that
  may write. The wiki's status for the token must be `ok`, or `archived` for pulls (an
  archived campaign's wiki is read only); `minterGone`, `trashed`, and `detached` are refused
  with the reason. The budgets are `read_units_per_minute`, and the lower of
  `write_units_per_minute` and `home_write_units_per_minute` in a bucket of `write_burst`.
- **Cursors:** the wiki document and the listing carry none. The client takes one from
  `GET /cursor` before reading the wiki document or the listing's first page, so it predates
  what they show.
- **The feed:** `GET /changes` covers every wiki of the token. The client keeps the route's
  wiki's events. A `tombstone` (a page a vault deleted over v2: narrowed to its GMs and frozen)
  reads as a `delete`, and tombstones are left out of listings and read as missing pages.
  `replaced_by` names `{wiki, page}` and is read as the page.
- **Writes:** the same bodies. An update that writes the body names, beside `If-Match`, the
  body last agreed as `base.hash`. A body edited in the app since is then refused with
  `moved: ["body"]`, and rpg-engine records the conflict its GM settles; with `If-Match` alone
  v2 reports only that the revision moved and records none. A `settled` event's `hash` is
  agreed with its revision, so the push after "Use the vault's" goes through. A DELETE leaves
  a tombstone, which the GM can restore in the app.
- **Files:** bytes go up per wiki (`PUT …/wikis/{wiki}/files/blake3:<hex>`), and before the
  page that names them, the order RFC 0003 recommends (rpg-engine 17p's `files/missing` also
  missed bytes a page named before they arrived). A failed upload is retried next run by
  uploading every file the page names; bytes already up are answered as a replay. Pulls fetch
  a page's files from `GET …/wikis/{wiki}/pages/{id}/files/blake3:<hex>`, which rpg-engine
  serves over v2 since 17q part 2 (`files`), so a route needs one token.

**Moving a route from v1 to v2.** Mint the v2 token as the successor of the route's v1
integration (`integration.mint2` with `succeeds`), so it acts as that integration: the pages
the route leads stay bound to it, and its own writes are still recognised as echoes. Then set
`api_version = 2` and run the route. Route state records the version it was synced over. A
cursor or revision of v1 means nothing to v2, so the first v2 run lists the wiki again:

- A pull compares bodies by hash, which both versions share. It rewrites nothing.
- A push takes each page's v2 revision where its body hash still equals the one agreed, and
  treats a page whose body differs as edited in the app (a conflict on its next write, never
  an overwrite).

A push route whose state names another integration than the v2 token acts as is refused
before anything is read, naming the integration to succeed.

### Props on push

Where the capability document announces `properties`, every Vault-leads page carries `props`
(RFC 0003 §7.1), because rpg-engine judges a page's audience by the `audience/*` tag there
(`audience/players` is `inherit`, `audience/gm` is `restricted`; anything else, or no tag, is
refused as `props.audienceMismatch` or `props.audienceMissing`):

- **An untyped note** sends its frontmatter verbatim and unvalidated (worldbuilding RFC 0001
  §3.2, decision Q-D2), converted as below, with only the public tags on a page every reader
  opens. Its audience tag is added to `tags` when the note wrote it in its body. A typed note
  where typed props cannot go (the vault is not a worldbuilding collection, or the wiki has no
  world) sends only its audience tag. Its file name is sent as `note_name` too, so a GM's
  pull names the note as the vault does (rpg-engine serves it on the GMs' route only); a page
  pushed before that gets it by `PUT …/note_name` on its next push.
- **A typed note** (frontmatter `type`) sends its whole frontmatter when the vault is a
  worldbuilding collection and the wiki document says `typed: true` (its home has a world).
  The props are built from the raw YAML by `vulcan_core::interchange_props`
  (worldbuilding RFC 0001 §4.3): key order kept, references to typed notes as `{"$id"}`, to the
  route's untyped pages as `{"$page"}`, others as `{"$note"}`, and the structural refusals
  (`props.tooDeep`, `props.protoKey`, `props.integerKey`, `props.mixedReference`) checked
  before anything is sent (`props-refused`). On a page every reader opens only the pack's
  public tag prefixes (`audience/`) travel. The note's file name is sent as `note_name`, and
  its `name`, if any, as the title, which rpg-engine derives from it (`props.titleDerived`).
  Attachment references travel as `{"$note"}` until pushes name frontmatter files.
- **Unchanged props are not sent.** Route state keeps the hash of the props last sent and the
  `props_hash` the server answered; a props write names the latter as `base.props_hash`
  (`null` for a page that had none), so props edited in the app since are a conflict, never an
  overwrite. A page made before `properties` gets its props on the next push.
- **Entity ids:** a typed note without `id` is skipped (`entity-id-missing`); the push never
  mints one. A token that is not a domain reader (RFC 0003 §9.4) has its ids taken as
  provisional: the server mints new ones and answers `minted`, and the push writes the minted
  id into the note's `id` (`entity-id-minted`). References in the vault go by name, so nothing
  else changes. A note whose `id` changed during the run is left alone and reported
  (`entity-id-not-adopted`), and the next run adopts the id the route state holds.
- **Renames** move the note name with `PUT …/note_name` against the name last agreed
  (`base.note_name`).
- **Tightening** a child to GMs-only for its parent's replace replaces its audience tag with
  `audience/gm` in the same write, since its audience and tag must agree.

### Props on pull

Where `properties` is announced, a pulled page's `props` (from its single read, refetched when
the listing's short `props_hash` moves, so a props-only change reaches the note) become the
note's frontmatter in canonical layout (`vulcan_core::interchange_props`, RFC 0001 §4.3), in
place of the pull's own `kind` and tag. References resolve against the route's own pages
(`{"$id"}` by the page's entity id, `{"$page"}` by page id) and, in a worldbuilding collection,
its typed notes; an untyped page's props come back as it pushed them, so an unchanged note
round-trips byte for byte (IX-7). A page without props keeps the pull's frontmatter.

- **References the vault cannot name** (RFC 0001 §4.4, worldbuilding-model b2c9176): a `$id`
  or `$page` with no note in the vault is left out (the item, or the key when nothing else was
  in it), reported as `pull.referenceElsewhere` by key and item key (never its shown text), and
  kept in route state by path (`hub`, `cites[1]`, `placements[p2].within`) with its stored
  value. A readers projection's `{"$unresolved": true}` is dropped with no diagnostic: only the
  run's `hidden_references` counts it.
- **Held-back references go back:** `integration adopt` carries them, with the props hash the
  server holds, into the push route, and every props write puts them back where they were,
  unless the note sets that key itself (the user changed it) or no longer has the keyed item.
- **Tags** (§4.5): tags a push kept back (anything not public on a page players read) are
  merged back from the note as it is, untyped pages included. An audience tag the note's body
  writes is not written into frontmatter. Props that name no audience get the readers' tag. When
  the page's audience in props disagrees with the body's tag (an audience change in the app),
  the pull reports `props.audienceMismatch` and keeps an `audience/gm` from the app, so a
  disagreement never widens the note.
- A title the file name cannot carry is kept as `title` when props have no `name`.
- **Note names** (RFC 0001 §4.3): a page's file name, and its folder name for its children, is
  its `note_name` where the entry has one (the GMs' route only; the readers' route is never
  served it), made a single path segment as titles are; else its title. A rename in the app
  changes the title, not `note_name`, so the file stays where links find it. rpg-engine
  checks nothing about the name: it is not unique and may hold any character, so names that
  collide under the file system's case and normalization rules get the collision suffix. A
  writing GM token then reports back, with `PUT …/note_name` against the name served
  (`base.note_name`, else the page's revision), the file name of every pulled page with props
  that the app leads and whose served name is not its note's: pages made in the app (which
  have none until a vault names them) and names the vault had to change. The run counts them
  in `note_names` and keeps the revision the report made; a refusal or failure is reported
  (`note-name-not-reported`) and the next pull tries again. Vault-led pages are never reported,
  since their push names them, and a dry run reports nothing.
- Props that are not an object are reported (`props-unreadable`) and the pull's own
  frontmatter is written.

**Body tags** stay in the body as literal text, so the page's body is the note's (RFC 0001
§4.5, worldbuilding-model 24d7030): writes allow `literal.tag` on a GMs' page and on a players'
page whose body tags are all public (`audience/*` or a pack-public prefix). A players' page whose
body carries any other tag is not pushed (`private-body-tag`): the user moves the tag into
frontmatter, where the push keeps it back [SEC-12]. A body's audience tag also goes into
`props.tags`.
rpg-engine keeps an allowed body tag escaped (`\#audience/gm`, its canonical form). The body
round-trips by canonical form and hash (IX-7 covers frontmatter). A body pulled with the tag
escaped no longer carries it, so the audience tag goes into frontmatter from `props.tags` and
the note keeps its audience. The pull never un-escapes `\#`, since a user may have written it.

## Fail closed

Every run starts with `GET /v1/sync` (v2: see above) and refuses to go on unless:

- `api` is `rpg-engine/wiki-sync` and `version` is 1;
- `features` include `canonical`, `links:id`, `anchors`, `strict-codes`, and `feed`;
- the token is bound to the configured wiki and can read;
- for push, adopt, and detach also: `features` include `write`, `modes`, `idempotency`,
  `dry-run`, `replace`, `redirects`, `conflicts`, and `files`, and the token can write.

The base URL is normalized (scheme and host lowercased, no trailing slash) and must not carry
credentials, a query, or a fragment. The client sends the bearer token, follows no redirects,
and bounds response bodies.

It keeps to the capability document's `reads_per_minute` (600 by default) in a sliding window,
and to the lower of `writes_per_minute` and `campaign_writes_per_minute` (120 by default; the
campaign budget is shared by all of its integrations) in a bucket of `write_burst` writes (10 by
default) refilled at that rate, as the server keeps it. Dry runs and `/canonical` count as reads.

It retries 429 and 5xx (honoring `Retry-After`) and connection failures with backoff. That
includes 503 `sync.busy`, which the server answers when its one-at-a-time sync writes are queued
too long. Every write carries an `Idempotency-Key` derived from the method, URL, `If-Match`, and
body, so a retry sends the same key and the original `If-Match` and replays instead of applying
twice; a split update whose narrowing already landed runs only its remaining step. A 503 still
carrying `partial` after the retries is a refusal with the page as it now is, which the route
takes.

## Reading the wiki

The route state holds a feed cursor and the wiki's pages as the route last saw them (parent,
shelf, title, type, audience, readers, revision, canonical hash, file count).

- **First run, or 410 `sync.resync`:** list the wiki with `GET …/pages`, following `next` until
  it ends, and keep the **first** listing page's cursor, which predates everything listed, so
  changes made while listing are replayed from the feed.
- **Later runs:** follow `GET …/changes?cursor=` until `more` is false. `create`, `restore`,
  `added`, and entry-carrying `update`/`audience` events replace the page; `update` and `mode`
  without an entry update revision and hash; `move` updates parent and shelf; `delete` and
  players' `removed` drop the page; `detach` marks the page detached from the route's
  integration; a `delete` with `replaced_by` moves the page's note to the replacing page, whose
  new body is merged as any update is. `conflict` and `settled` concern pushes and are ignored
  by pulls. Events whose `by.integration` is the token's own integration are counted as
  echoes, and updates with a `cause` (the server re-rendered with no one editing) as `caused`.
- **Bodies:** a page is fetched (`GET …/pages/{id}`) only when its canonical hash differs from
  the one last pulled. A title, type, audience, or parent change re-renders from the stored
  canonical Markdown. A 404 or 410 `sync.replaced` on fetch is reported (`page-unavailable`)
  and the page is left as it is; the next run's feed says what happened.

The cursor is saved only when a run applies. A dry run or a run stopped at conflicts saves
nothing, so the next run sees the same events.

## Writing notes

Each page becomes `<local_root>/<shelf title>/<ancestor titles…>/<title>.md`, so a page with
children sits beside the folder holding them. Titles become path segments with the characters
file systems or wikilinks reject (`/ \ < > : " | ? * # ^ [ ]`, controls) replaced by `_`.
Mapped pages keep their path first; a new page whose path collides (case-insensitively, after
NFC) with another gets `-<8 hex of its id's BLAKE3>`. A page whose chain does not reach a shelf
gets a `parent-unknown` diagnostic. A page's folder follows its shelf's id, and every pull names it
from the wiki document's current title, so a shelf renamed in the app moves its folder on the next
pull. A world's wiki document lists every shelf with `role` (`gm` or `null`) and its settings
(`type`, `entity`, `start`); Vulcan reads a `null` role as none.

The note is frontmatter plus the page's canonical Markdown:

- `title` when the title differs from the file name; `kind` from the page type;
- `tags: [audience/players]` when the page's computed `readers` is `all`, otherwise
  `audience/gm`. The computed readers, not the `audience` field, decide: an `inherit` page on a
  GM shelf reads as restricted. A pulled GM page therefore never matches a players' publication
  selector (9.41). Pages with named readers also get a `restricted-readers` diagnostic.
- Links `[text](rpg:page:<id>#slug)` to pulled pages become wikilinks
  (`[[path#Heading|text]]`, with the heading resolved from the target's slugs and the alias
  dropped when it equals the note name); text or headings that cannot sit in a wikilink become
  `[text](<path.md#slug>)`. Links to pages the route does not pull stay as `rpg:page:` links,
  reported as `link-kept`. Code is left alone.
- **Files** a page names are pulled into `<local_root>/_files/<name>`, each once by its BLAKE3
  hash (`GET …/pages/{id}/files/{hash}`, checked against the hash), and the page's embeds
  `![[<name>|<size>]]` point at that vault path. A name another file holds (case-insensitively,
  after NFC), or an unmanaged file with other bytes, gets `-<8 hex of the hash>` before the
  extension; when that is taken too the file is not pulled (`file-conflict`). A file already in
  place with the right bytes is only recorded. Live runs fetch bytes, dry runs list them as
  `file` actions. A file rpg-engine has no bytes for yet (`file-missing`) is fetched by a later
  run, one larger than `max_content_bytes` is skipped (`file-too-large`), and a pulled file
  changed in the vault is left alone (`file-edited`). Files are never rewritten or deleted:
  they are content-addressed, so a page that drops one leaves it in place. State from before
  file pulls fetches a page with files once to learn their list.

**No rpg-engine id is written into a note.** Identity lives in the route state.

## Pushing notes

A push route makes the vault lead the pages it creates (`mode = "vault"`, bound to the token's
integration). It never edits a page the app leads.

**Selection, failing closed.** The route selects the notes under `local_root` (or the profile's
`query`, restricted to `local_root`), through the 9.41 publication gate when a permission
profile is bound, which refuses the run on any violation. Then every selected note must say who
reads it, or the whole run is refused before anything is read or written remotely:

| Note tags                    | Page `audience`                                          |
| ---------------------------- | -------------------------------------------------------- |
| `audience/gm` (wins)         | `restricted`; refused outright on a players' token       |
| `audience/players`           | `inherit`                                                |
| neither                      | refused                                                  |
| `rating/explicit`            | refused, whatever else it carries                        |

Notes a pull route of the vault maps are skipped (`pulled-note`): handing an app-led page to the
vault takes `integration adopt`. Notes whose pages were detached are skipped (`detached`).

**Pages.** The title is the `title` property or the file name; the type comes from `kind`
(`article`, `recap`, `notes`, `links`; `log` maps to `recap`). A replacing page takes the type
rpg-engine holds for the page it replaces, unless the note's `kind` changed since the last push. A
write refused for its type alone (`sync.invalid` naming `type`) is sent again without it, with a
`type-refused` diagnostic. A note's parent is the nearest folder note
above it that the route pushes (the `local_root` folder note included); notes with none go under
the shelf. Parents are written before children. Each new page gets a UUIDv7 chosen by the route
and saved in the route state **before** the create is sent, so a run cut short replays the same
create (`replayed`) instead of making a duplicate. `audience` is sent on every create. rpg-engine
answers a replayed create with the page it holds without comparing bodies, so the route compares
the returned body with the one it sent: when they differ and the page was last written by the
route's own integration (an older body from the run cut short), the note is pushed again as an
update (`create-replayed`); when someone else wrote it since, that is a `conflict` and the app's
version stands, as for any app edit.

**Body.** Frontmatter and a leading `# <title>` are dropped. A body that still opens with a
`---` line after that (a second YAML-looking block, or a thematic break written as `---`) is not
pushed (`frontmatter-in-body`, the note skipped): rpg-engine's v1 would turn it into visible text
around thematic breaks without a diagnostic. Links become id links
`[text](rpg:page:<id>#slug)` when the target note is pushed by the route and its readers can
open it; otherwise they become their text (`link-redacted` for the audience's redaction or a GM
target from a players' page, `link-dropped` for notes the route does not push, detached ones
included, `link-unresolved`). Embedded attachments become `![[<name>|<size>]]` with the file
named in the page's `files` (BLAKE3 hash, name, MIME type, size); embedded notes become links
(`embed-linked`).

**Writes.** Creates and updates are strict, allowing `link.forward` and `file.missing` only:
any other diagnostic refuses the page, with the server's diagnostics listed. A link to a page
made later in the same run is cut by the server (`link.forward`); the route sends that body
again once the run's creates are done (the second pass, `link`). Updates send only what changed
and name the revision last agreed with `If-Match`:

- **412** carrying the agreed hash (only metadata moved) or the route's own integration (a run
  cut short before saving): retried once from the current revision. Otherwise a `conflict`:
  nothing is overwritten, and the conflict waits, without further writes, until a GM settles it
  in the app.
- **`sync.widen`**, or a note now readable by more people than its page: the page is
  **replaced** by a create with a new id and `replaces`, after which the server redirects the
  old id, moves its children, trashes it, and re-renders the pages linking to it. When children
  would widen (`sync.widen.children`), the route first narrows each child it pushes
  (`tighten`), retries, and replaces those children in turn. A `sync.replaced` answer naming
  the route's own new id takes that page (the replace landed before a crash).
- **`sync.declined`** ("Keep mine"): skipped until the note changes. **`sync.appLeads`**: the
  page is the app's now, skipped. **`sync.detached`** / **`sync.otherIntegration`**: the mapping
  is dropped and the note is never pushed again by this route. **410 `sync.replaced`**: the
  mapping follows `replaced_by` and the write is retried.
- A **partial** answer (a narrowing landed, the rest was refused) re-baselines revision, hash,
  parent, audience, and readers from the returned page.

After a page names files, `files/missing` says which bytes the server lacks, and each is
uploaded by BLAKE3; a failed upload is retried next run.

**Feed.** Before deciding, the route follows the feed from its cursor (the wiki's cursor on a
first run; a relisting after 410). Updates with a `cause` are agreed (revision and hash taken)
unless an app edit is pending; an update of the page's `type` alone only moves the revision;
the route's own echoes are skipped; other updates mark the page edited in the app; `mode = "app"` stops pushing and clears the page's conflict (rpg-engine clears it without a
`settled` event, so a later return to Vault leads sends the note again and a still-differing app
edit is a fresh conflict); `detach` drops the mapping; `delete` with
`replaced_by` rebinds; `settled` clears the conflict (`app` declines the vault's version until
the note changes, `vault` takes the event's revision). The event's `declined` is rpg-engine's
sha256 of the refused push; the route compares its own record of what the 412 refused instead.

**Removed notes.** A note that leaves the selection keeps its page, which is forgotten
(`retain`), unless `missing_policy = "archive"`: then its page goes to rpg-engine's trash
(deepest first, with `If-Match`; an edited page is a conflict and stays).

**Renames.** A note whose body equals what an unselected mapping last sent takes that mapping,
so a note moved or renamed in the vault keeps its page.

Push routes write no vault files, so nothing is committed. Budgets apply to the planned writes
(`max_changes`) and deletes (`max_removals`).

## Adopting and detaching

`vulcan integration adopt <push-route> <note> --from <pull-route> [--page <id>]` hands a page a
pull route maps to the push route: `PUT …/mode {"mode":"vault"}` against the revision last
pulled (a 412 means "pull first"), then the pull route forgets the page (as detached) and the
push route maps the note, whose body is sent on its next run.

`vulcan integration detach <push-route> <note>` gives a pushed page to the app for good
(`DELETE …/binding`): the page keeps its text, and the route never pushes the note again.

Both take `--dry-run`.

## Reconciliation

rpg-engine is the authority over pulled pages; the vault keeps a review copy. Per page the state
holds the note path, the revision and hash last pulled, and two content-addressed texts: the
canonical Markdown (for re-rendering) and the rendered note (the diff3 base), plus the hash of
the bytes last written. A note is unedited only while it equals that rendering: one last written by
a merge still holds local edits, so the next remote change merges again.

| Vault note                            | Action                                                       |
| ------------------------------------- | ------------------------------------------------------------ |
| absent, never pulled                  | `create`                                                     |
| already equal to the rendering        | `adopt` (first time) or record the mapping                   |
| equal to the last rendering           | `update`                                                     |
| edited, edits do not overlap          | `merge` (diff3 against the base)                             |
| edited, edits overlap                 | `conflict`; under `authority = "remote"` `overwrite`         |
| deleted locally, changed remotely     | `conflict` (or `overwrite`)                                  |
| unmanaged file at the target path     | `conflict` (or `overwrite`)                                  |
| page renamed or moved                 | `move` with link rewriting; `conflict` if the target exists  |

A new page type is taken apart from the text, whoever set it (RFC 0003 addendum A2 retypes pages on
the server): before a merge, `kind` is set in both the local note and the base, so it never overlaps
local edits beside it. It is a conflict only when the note's own `kind` changed or was dropped. A
note deleted locally stays deleted, without a conflict, when the page's type is all that changed.
Notes written from `props` are merged as they are, because `kind` is their own there.

Under review authority any conflict stops the run before anything is written. Remote deletes,
`removed` events, exclusions, and loss of access follow `missing_policy`: `retain` keeps the
note and forgets the mapping, `archive` moves an **unedited** note under `missing_archive` and
retains an edited one. `detach` keeps the note, forgets the mapping, and never pulls the page
again. Nothing is ever deleted.

Every write happens under the vault write lock after rechecking that each note is still what the
plan saw (`local_changed` otherwise), through the route's permission profile, followed by an
incremental scan and an opt-in auto-commit (`pull-rpgengine`). Route budgets
(`max_documents`, `max_content_bytes`, `max_changes`, `max_removals`) apply as for other routes.

## State

`integrations/rpgengine/<route>.json` in the device-local state directory, with texts in
`<route>.bases/`, bound to base URL and wiki. Pull routes keep each page's entry (with the files
it names), the mapping to its note, and the vault path of every file pulled, by hash. Push routes keep, per note, the page id (and the
id a pending replace retires), the revision and hash last agreed, what was sent (BLAKE3 of the
body), title, type, parent, audience, readers, file hashes, and the conflict, declined, and
App-leads marks; a route pointed at another wiki is refused until its
state is removed. `vulcan integration status` reports the mapped page count.

## Tests

Unit tests run the engines against `MemoryRpgEngine` (listing pages, feed cursors, 410 floors,
read counters, and writes with revisions, readers, strict diagnostics, replaces, redirects,
conflicts, modes, and files) and the HTTP client against a canned TCP server. An env-gated
conformance test runs against rpg-engine's `sync:seed` (`VULCAN_RPGENGINE_SEED` holding the
seed's JSON line): it pulls, then creates, updates, provokes a 412, replaces, and uploads a
file. With `VULCAN_RPGENGINE_API=2` the same tests run over `/v2/sync` with the seed's v2
tokens (`v2_token`, the GM route's successor, and `v2_readers_token`).

The conformance tests stay opt-in rather than running in CI: rpg-engine lives in Eric's private
repository on forge.tionis.dev, which GitHub Actions cannot check out without a deploy credential,
and its `sync:seed` needs the server's Node.js toolchain and database. Running them in CI would
take a read-only deploy token for that repository as an Actions secret, or a published
rpg-engine server image.
