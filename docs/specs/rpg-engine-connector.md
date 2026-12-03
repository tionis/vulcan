# rpg-engine connector

**Status:** Read half implemented 2026-12-03 (pull routes). Push and mirror wait for
rpg-engine's sync writes (its step 13d). Roadmap 15.8 (rpg-engine wikis).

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
```

The token never enters the vault or config; `token_env` names the variable holding it. The
token's audiences decide what the route sees: a players' token (`all`) reads player pages, a GM
token (`all` and `restricted`) also reads GM pages. A route with `direction = "push"` or
`"mirror"` is refused at validation with a message naming rpg-engine's step 13d.

## Fail closed

Every run starts with `GET /v1/sync` and refuses to go on unless:

- `api` is `rpg-engine/wiki-sync` and `version` is 1;
- `features` include `canonical`, `links:id`, `anchors`, `strict-codes`, and `feed`;
- the token is bound to the configured wiki and can read.

The base URL is normalized (scheme and host lowercased, no trailing slash) and must not carry
credentials, a query, or a fragment. The client sends the bearer token, follows no redirects,
retries 429 and 5xx (honoring `Retry-After`) and connection failures with backoff, keeps to the
capability document's `reads_per_minute` (600 by default) with a sliding window, and bounds
response bodies.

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
  integration. `conflict` and `settled` concern pushes and are ignored by pulls. Events whose
  `by.integration` is the token's own integration are counted as echoes.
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
gets a `parent-unknown` diagnostic.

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
- Pages that name files get `files-not-pulled`: files wait for 13d.

**No rpg-engine id is written into a note.** Identity lives in the route state.

## Reconciliation

rpg-engine is the authority over pulled pages; the vault keeps a review copy. Per page the state
holds the note path, the revision and hash last pulled, and two content-addressed texts: the
canonical Markdown (for re-rendering) and the rendered note (the diff3 base), plus the hash of
the bytes last written.

| Vault note                            | Action                                                       |
| ------------------------------------- | ------------------------------------------------------------ |
| absent, never pulled                  | `create`                                                     |
| already equal to the rendering        | `adopt` (first time) or record the mapping                   |
| unedited since the last pull          | `update`                                                     |
| edited, edits do not overlap          | `merge` (diff3 against the base)                             |
| edited, edits overlap                 | `conflict`; under `authority = "remote"` `overwrite`         |
| deleted locally, changed remotely     | `conflict` (or `overwrite`)                                  |
| unmanaged file at the target path     | `conflict` (or `overwrite`)                                  |
| page renamed or moved                 | `move` with link rewriting; `conflict` if the target exists  |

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
`<route>.bases/`, bound to base URL and wiki; a route pointed at another wiki is refused until its
state is removed. `vulcan integration status` reports the mapped page count.

## Tests

Unit tests run the engine against `MemoryRpgEngine` (listing pages, feed cursors, 410 floors, read
counters) and the HTTP client against a canned TCP server. An env-gated conformance test runs
against rpg-engine's `sync:seed` (`VULCAN_RPGENGINE_SEED` holding the seed's JSON line).

## Waiting for 13d

Push and mirror routes (vault-led pages with UUIDv7 ids, `audience` on every create, If-Match,
`replaced_by` re-baselining, two-pass forward links), adopting app-led pages, and files by
BLAKE3.
