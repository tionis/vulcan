# SilverBullet 3.0: integration review

Date: 2026-11-25. Source reviewed: `silverbulletmd/silverbullet` tag `3.0.0`
(`0f9b90bb896ccb996208ebdfcfce004623f38a6f`) plus the few fixes up to `6da7f263` on `main`, the
in-repo docs (`docs/`), the bundled Space Lua library (`libraries/Library/Std/`), and the 3.0
release notes (https://no.silverbullet.md/3, dated 2026-11-26). The licence is MIT.

This note re-baselines the SB appendix in `docs/ROADMAP.md`, which was written against 2.x. That
appendix assumed a private, browser-defined `/.fs` protocol and a TypeScript runtime, and built its
plan on top of those assumptions. Several of those assumptions no longer hold.

## What changed upstream that matters to Vulcan

| Area | 3.0 state | Why it matters |
|---|---|---|
| Server | Rewritten in Rust (`server`, `server-common`, `server-merge`, `server-space-tools`, `server-mcp`, `server-search` crates). Always multi-space, with accounts and spaces managed in a Dashboard. Single-space mode is removed. | Each space has its own URL prefix (for example `https://host/notes/`). A connector addresses *space URL + path*, not a host. |
| HTTP file API | Documented in `docs/Integrations/HTTP API.md`: `GET /.fs` (listing: `name, created, lastModified, contentType, size, perm`), `GET/PUT/DELETE /.fs/<path>`, `X-Sync-Mode: true`, `X-Get-Meta`, and `/.ping` (with `X-Server-Version`). | The protocol is now a documented integration surface, not just client internals. SB.1's "private protocol" caveat weakens. |
| Concurrency | `ETag: "sha256:<hex>"` on GET/PUT. `If-Match` and `If-None-Match: *` on PUT/DELETE return `412` when the precondition fails. The server three-way merges concurrent edits and writes conflict markers it can later resolve (`server-merge`: diff3 plus markers). | A client connector gets real optimistic concurrency based on content hashes. It no longer needs to guess from timestamps. |
| Auth | Session cookie, or `Authorization: Bearer <API token>` (tokens are issued per account in the Dashboard). OAuth device flow at `/.auth/device/code` and `/.auth/device` (used by SB-to-SB sharing). OAuth 2.1 with PKCE and dynamic registration for MCP only. | Headless automation uses an API token. MCP **refuses API tokens**, so Vulcan's daemon should talk HTTP, not MCP. |
| Revisions | Each space can keep Git-backed history: Managed (SB commits about 30 s after edits go quiet, at least every 5 min), Unmanaged (reads an existing repo, never commits), or Disabled. Commits are attributed to the account, to "SilverBullet", or to "External" for edits SB detected but did not make. `/.revisions/` serves JSON log, per-file history, content at a revision, and diffs. | SB can version and see the same Git history Vulcan produces. Vulcan's direct edits show up as "External" commits. |
| Git sync | A Managed space can fetch, merge and push to one remote branch (deploy key or server credentials). No rebase or force-push. Conflicts are reviewed in SB; marker removal resolves text conflicts. SB documents this as "primarily a backup mechanism". | It opens a zero-protocol integration path: SB and Vulcan meet at the same Git remote (see option A). |
| Search | Server-side full-text and optional semantic search: `POST /.search/query`, `POST /.search/related`, `GET /.search/status`. | SB.7's read-only plug value (search, related notes) is now largely native to SB. |
| Agents | `GET /.help` returns skills (pages tagged `meta/skill`), a space outline, and runtime availability. `/.mcp` exposes `help, read, write, edit, search, lua, screenshot`. The `sb` CLI covers `fs read/write/edit/rm --revision`, `search`, `lua`, `query`, and `help`. | This mirrors Vulcan's own skills and MCP design, so the two systems can share agent conventions. |
| Sharing | The `share.uri`, `share.mode` (`push`, `pull`, `sync`) and `share.transform` frontmatter keys are written by `Library/Std/Infrastructure/Share`. Providers: https (pull), GitHub and Gist (device-code login), and another SB space via that space's `/.fs` with a device-flow token. | This is SB's own selective-route model, and it overlaps with Phase 15. See the `share.hash` discrepancy below. |
| Publishing | `silverbullet publish <folder>` serves any Markdown folder as a public read-only site with the full client, live queries, and full-text search, and picks up file changes live. A Docker `publish` image is available. Alternatively, a Dashboard space can be made public-read. | This is a ready-made target for Vulcan exports and for 9.41 audience-safe publication. |
| Markdown semantics | Space Lua and Space Style now run **only from pages under `Library/`**. `CONFIG` moved to `Library/Config`. Bundled code lives in `Library/Repository/Std`. `${name = expr}` page variables. Baked sections (`<!--#lua …-->` body `<!--/lua-->`). `@name` mentions with `recipients`. A one-root-tag object model. `pageDecoration.tree.priority` is removed. | These are the inputs to SB.2 and the doctor rules. Executable content is now confined to `Library/`, which makes inert-by-default policy simpler. |
| Plugs | Plugs can declare dockable panel views. New `object.update/delete/append` and `index.awaitPendingChanges()` APIs. | A first-party plug (SB.7) would have a proper side-panel host. |

**`share.hash` discrepancy.** The 3.0 changelog says sharing "no longer changes the source page or
stores `share.hash` in its frontmatter". However, `Features/Share.md` and the shipped
`Library/Std/Infrastructure/Share.md` at both reviewed commits still read and write `share.hash`
to decide which side of a sync share changed. Vulcan should treat all `share.*` keys as
SilverBullet-owned metadata it preserves byte-for-byte. Vulcan must not use these keys for its own
bindings, because the repository constraints forbid sync markers in frontmatter. This point needs
rechecking at the next pinned release.

## The pinned HTTP file API, as the connector uses it

Recorded 2026-11-30 against 3.0.0 (`0f9b90bb`, MIT); `vulcan-app/src/silverbullet/` implements exactly this and tests it against mock servers.

- **Space URL.** A space lives at a URL prefix such as `https://host/notes/`. The connector normalizes it (`http` or `https`; no query, fragment, or credentials; a trailing `/`) and binds route state to it. `/.ping` and `/.fs` join under that prefix. When `/.ping` answers `404`, the connector probes each shorter prefix, longest first, as `sbShare.findSpaceRoot` does, and names the root it finds in the error instead of switching to it. A `200` without `X-Server-Version` fails closed.
- **Auth.** `Authorization: Bearer <API token>` on every request, plus `X-Sync-Mode: true`. Tokens come from the environment variable a profile names and never appear in messages or debug output. Redirects are not followed.
- **Version.** `GET /.ping` returns `X-Server-Version`; only patch releases of a reviewed series (`3.0.x`) are accepted (`remote_incompatible` otherwise).
- **Listing.** `GET /.fs` returns a JSON array of `{name, created, lastModified, contentType, size, perm}`, with `lastModified` in milliseconds. The connector bounds the body and refuses names that are absolute, contain `..`, `.`, empty segments, backslashes, or control characters.
- **Paths.** Each path segment is percent-encoded with every non-alphanumeric byte escaped (so `.` becomes `%2E`); `/` separates segments.
- **Files.** `GET /.fs/<path>` returns the bytes with `X-SilverBullet-Revision` (`"sha256:<hex>"`), `X-Content-Type`, and `X-Last-Modified`; the connector verifies the body hashes to the revision. A 3.0.1 server's `ETag` is a different form, `"sha256-typed:<hex>"`, and `If-Match` accepts only the revision form (the typed one gets `412`), so the connector reads the revision header and treats the typed tag as no revision. `PUT` with `If-None-Match: *` creates only; `PUT` or `DELETE` with `If-Match: "sha256:<hex>"` replaces or removes only that revision.
- **Statuses.** `401` refused token, `403` no write permission, `404` no such file, `412` precondition failed (the current revision may be reported), `3xx` refused, and `429` or `5xx` retried with `Retry-After` or jittered backoff up to the profile's `max_retries`.
- **Observed on a real 3.0.1 server** (2026-11-30, `silverbullet 3.0.1-0-g1a4e3ad6-2026-11-26T10-51-36Z`). `X-Server-Version` carries that whole string, which the version gate reads as `3.0.1`. Revisions of binary files are the SHA-256 of their bytes; Unicode paths round-trip (`Caf%C3%A9%20Notes/%C3%9Cber%2Emd` lists as `Café Notes/Über.md`); `/.fs` without a token is `401`; a stale `If-Match` and `If-None-Match: *` on an existing file are `412`; a `DELETE` with the current revision is `200`. The server writes into `Library/` through the API like anywhere else, so keeping routes out of it is Vulcan's job. A space folder with `revisions = "managed"` holds a `.git` directory, which routes skip as a hidden path.
- **Conformance run.** `vulcan-cli/tests/silverbullet_conformance.rs` runs pull and mirror routes against a real server when `VULCAN_SILVERBULLET_CONFORMANCE` is `1` (the `silverbullet` on `PATH`) or a binary path; it needs `curl`. It provisions a data folder with `silverbullet setup --admin <user:pass> --space notes --at /notes/ --space-folder <dir> <data>`, starts `silverbullet -L 127.0.0.1 -p <port> <data>` with `SB_UPDATE_CHECK=0`, logs in with `POST /.dashboard/api/login` (JSON `{username, password}` and an `Origin` header) and issues a token with `POST /.dashboard/api/admin/users/<name>/tokens` (JSON `{name}`, answering `{"token":"sbt_…"}`). `SB_AUTH_TOKEN` only applies in the browser-driven migration mode, so it cannot provision a test token. The starter pages `setup` writes (an `index.md` full of `${query[[…]]}` widgets, `Library/Config.md`) serve as the upstream fixture. The fixture files the test adds are written between `setup` and the server's start: files written into the space folder afterwards are only listed once the server's file watcher reports them. The `silverbullet-conformance` CI job runs it through `scripts/silverbullet-conformance.sh` against the pinned 3.0.1 server binary (checksum-verified release download) on every push and pull request (2026-12-25).
- **Conflict copies.** The server writes `<page>.conflicted-<sha8>.md` when it merges with conflicts; routes never select them.
- **`Library/`.** `Library/Config`, `Library/Repository/Std`, `Library/Space Tree Outline`, and the rest of `Library/` hold configuration, bundled code, and scripts; routes leave the whole folder alone, as they do hidden files.
- **`share.*` frontmatter.** SilverBullet's sharing keys (`share.uri`, `share.mode`, `share.transform`, and `share.hash`, see above) pass through every Vulcan transform byte for byte and are never read as Vulcan bindings; route state lives in Vulcan's operational state instead. Recheck the `share.hash` discrepancy at every re-pin.

## Link resolution at 3.0.1

Recorded 2026-12-25 from `silverbulletmd/silverbullet` tag `3.0.1` (`1a4e3ad6`, MIT); `vulcan-core/src/silverbullet/` ports it.

- **Grammar** (`plug-api/lib/ref.ts`, `refRegex`). An optional `^` (a meta link), a path without `@#|<>$`, then nothing, `@<offset>`, `@L<line>[C<col>]` (case-insensitive letters, column 1 by default), `#<header>` (leading whitespace dropped), or `$<anchor>`. The path may not start with `.` or `^` (after an optional `/`), hold a `.` or `..` segment, `//`, `[[` or `]]`, or end in a double extension such as `.tar.md`. `normalizePath` drops a leading `/` and adds `.md` unless the path ends in an alphanumeric extension, so `foo.` becomes `foo..md`. A rejected reference leaves the wiki link as text.
- **Wiki links** (`plug-api/lib/resolve_path.ts`, `resolvePath`, mirrored by `server/src/link_resolve.rs`). The empty path is the current page. An exact, case-sensitive path from the space root wins and is never ambiguous. Otherwise every file whose `/`-prefixed path ends, case-insensitively, with `/` plus the reference matches; one match wins, and of several a single same-case match wins. Otherwise the same-case matches (or all of them) are ranked by the deepest folder prefix shared with the linking page, then the shallowest path, then JavaScript string order (UTF-16 code units), and the first is followed but flagged ambiguous; navigation asks which page was meant. Obsidian ranks the vault root above the linking page's folder; SilverBullet puts proximity first on purpose, and the root only wins ties, as the shallowest path. Upstream keeps the shared cases in `plug-api/lib/resolve_path_fixture.json`, which Vulcan vendors.
- **Markdown links** (`resolveMarkdownLink`, `client/codemirror/syntax/link.ts`, `plugs/editor/navigate.ts`). The destination is `decodeURI`-decoded, resolved against the page (a leading `/` is the space root; only leading `.` and `..` are resolved, and excess `..` stop at the root), parsed as a reference, and followed exactly, without the name lookup. A fragment-only destination such as `#Header` on a page in a folder resolves to `<folder>/.md`, a page that does not exist; Vulcan reproduces that.
- **Anchors** (`plugs/index/anchor.ts`, `NamedAnchor` in `client/markdown_parser/parser.ts`). `$` plus `[A-Za-z_][A-Za-z0-9_/:-]*` anywhere in inline text, with no guard on the preceding character, attaches to the enclosing paragraph, item, task, or header; `$ref:` names the page (frontmatter) or a data block object. Anchors should be unique per space; lint, not the indexer, enforces it. `[[$name]]` resolves space-wide, `[[Page$name]]` within the page.
- **Headers** (`getOffsetFromHeader`). Only ATX headers count, compared exactly with the trimmed reference after the opening `#` run.
- **Positions** (`getOffsetFromLineColumn`). Offsets and columns count UTF-16 code units; positions past the end are clamped, which Vulcan reports as `position-out-of-range` instead.

## Integration options, ranked by value per effort

### A. Shared Git remote (recommended first; nearly no new code)

Set up an SB Managed space with Git sync to a Forgejo repository. A Vulcan vault enrolled in Git
sync uses the same remote and branch. Both sides only ever add commits: SB merges, and Vulcan
rebases its own unpublished commits. Neither side force-pushes. This gives an Obsidian, Vulcan and
SilverBullet triangle without a SilverBullet protocol adapter.

Work needed:

- A **conflict-marker guard.** SB can leave committed or working-tree conflict markers while a
  conflict waits for review in its UI, and Vulcan has hit committed markers before. Vulcan's sync
  should detect diff3 or Git markers in tracked text, refuse to commit or push them, and report
  them in sync status. This guard benefits all users, not just SB users. It should be checked
  against `server-merge/src/markers.rs` so SB's marker dialect is recognised.
- **Layout policy for `Library/`.** Decide whether SB's `Library/` (Config, Repository/Std, Space
  Tree Outline) is synced, indexed, or excluded from Vulcan's scan, publication, and default
  queries. Vulcan should not index `Library/Repository/Std` as user notes.
- **Tests against an SB fixture tree.** Cover conflict copies (`<page>.conflicted-<sha8>`), SB
  commit authors, and `CONFIG.md` being renamed on first start.
- **User guide section.** Write a "Vulcan alongside SilverBullet over Git" page that is honest about
  SB calling its Git sync a backup mechanism and about commit latency (30 s to 5 min, plus remote
  check frequency).

The low-cost variant: when SB and Vulcan run on one host over the same directory, nothing is
needed beyond the layout policy. SB explicitly expects external editors, watches files, three-way
merges, and attributes such changes to "External". Vulcan's daemon watcher already handles the
other direction.

### B. HTTP client connector (Phase 15 SilverBullet routes; replaces most of SB.5)

The 3.0 file API is sufficient for selective pull and push routes with proper safety:

- Identity: the space URL from `/.ping` probing (as in `sbShare.findSpaceRoot`) plus the path.
  `X-Server-Version` gates the compatibility matrix.
- Reconciliation state: the last agreed ETag (`sha256:` of bytes) per binding, stored in Vulcan's
  durable route state outside `cache.db`. This is the same model as SB's share sync, but it keeps
  frontmatter clean.
- Push uses `If-Match` with the last ETag, or `If-None-Match: *` for creates. A `412` becomes a
  conflict with both versions preserved, never last-writer-wins.
- Pull uses the listing plus `X-Get-Meta` for cheap change detection. Bodies are fetched only when
  `lastModified` or `size` differ, and the hash is verified afterwards.
- Auth uses an API token from the environment or secret storage, never config. Device flow is
  optional later, for interactive enrolment.
- History: `/.revisions/` can supply the remote base version for a three-way merge proposal when
  both sides changed, without SB-specific merge logic in Vulcan.

This is also the cleanest **full-space mirror** (SB.5) if it is ever needed. The listing plus
conditional writes is what SB's own sync uses. Option A covers most mirror use cases more cheaply,
though.

### C. Publication target via `silverbullet publish`

Vulcan already plans SB.3 (`export silverbullet-space`) and has just added 9.41 audience-safe
publication. Combined: run an audience filter (for example player-safe pages of a GM vault), then
`vulcan export silverbullet-space --path site/`, then `silverbullet publish site/` or the `publish`
Docker image. That gives a navigable, searchable, read-only wiki with live SB queries. The SB
server reloads changed files live, so a scheduled daemon export keeps the site current. The export
must keep anything executable inside `Library/`, since 3.0 refuses to run scripts elsewhere, and
it must map Obsidian-only syntax using the SB.2 rules.

### D. Agent convergence

- Vulcan's daemon and agents should use SB's HTTP API with an API token. MCP needs per-client
  OAuth consent and rejects API tokens. Treat SB's MCP as something the user connects to their own
  assistants alongside Vulcan's MCP, not as a Vulcan dependency.
- Skills: SB's `meta/skill` pages and `/.help` closely match Vulcan's bundled skills. One option
  is to ship a Vulcan skill as an SB `meta/skill` page (installable as an SB library through
  `share.mode: pull`), so agents working in an SB space learn when to call Vulcan. A second option
  is a Vulcan skill describing how to work with an SB space (`sb fs edit --revision`, Library-only
  scripts, `system.reboot()` after external edits).

### E. First-party plug (SB.7): narrower scope

SB now has native full-text and semantic search and related pages, so a plug that only re-exposes
search adds little. The remaining distinct value is cross-vault graph and backlinks, Bases,
Dataview and TaskNotes results, doctor diagnostics, and Outline or other publication status. These
would appear in a dockable panel backed by Vulcan's REST API. This should stay low priority until
option A or B shows real demand.

### F. SB-compatible server peer (SB.4): deprioritise

With multi-space accounts, device-flow tokens, merging, revisions, and conflict review all
server-side in SB 3.0, reimplementing an SB-compatible server is a much larger target than it was
in 2.x. It also competes with running real SB over the same directory or a shared Git remote.
SB.4 should be moved to deferred work.

### G. Upstream Rust code reuse

`server-merge` (diff3 plus markers, depends only on `similar` and `sha2`) and `server-space-tools`
(page and path rules, skills) are pure Rust, MIT-licensed, and `publish = false`. They could only
be consumed as git dependencies pinned to a revision, which pulls in SB's workspace-inherited
dependency versions. Vendoring `server-merge`'s marker parser (with provenance) for the
conflict-marker guard is reasonable. Depending on SB's server crates is not, until upstream
publishes them.

## Effect on SB.2 (native Markdown semantics)

Add to the inventory:

- Treat `Library/` as SB's executable and config area. `space-lua` and `space-style` fences outside
  `Library/` are display-only in SB 3.0, and doctor should report them as SB lint does.
- Treat `${…}` expressions, including `${name = expr}` and `${local name = expr}` page variables,
  as inert source.
- Index baked sections (`<!--#lua …--> … <!--/lua-->`) as stale-able generated regions. Their body
  is ordinary Markdown that Vulcan indexes and publishes as is, and the expression is preserved.
  The same delimiters suit Vulcan's own export `evaluate` policy (SB.3) if Vulcan ever bakes DQL
  output.
- Recognise `@name` mentions (`recipients`) and data blocks; data blocks named after built-in
  tags are no longer indexed by SB.
- Preserve `share.*` frontmatter (see the discrepancy above).

## Decision and roadmap changes (2026-11-25)

Eric keeps Obsidian as the local editor, so options A (shared directory or Git remote) and E (plug)
are not planned workflows. Push and pull (option B) is the focus, with C (publication) as an
independent slice. The SB appendix in `docs/ROADMAP.md` was rewritten accordingly:

- SB.1 is re-pinned to 3.0.0 and builds a mock `/.fs` server plus an opt-in upstream conformance
  job.
- SB.2 models 3.0 link resolution, Library-only scripts, page variables, baked sections, mentions,
  and `share.*` preservation.
- SB.3 shares one Obsidian-to-SilverBullet transform set with push routes, and adds
  `silverbullet publish` as a target.
- SB.4 (server peer) is deferred.
- SB.5 is the 15.8 connector, built on the Outline route machinery:
  - SB.5.1 connector foundation (HTTP client, API token, version gate, durable ETag and
    base-snapshot state);
  - SB.5.2 pull routes;
  - SB.5.3 push routes with `If-Match` / `If-None-Match: *` and the 9.41 audience gate;
  - SB.5.4 reviewed two-way subtree routes (diff3 loses nothing between identical Markdown
    dialects);
  - SB.5.5 an optional full-space mirror for 12.10.
- SB.6 (runtime via the official `sb` CLI) and SB.7 (a narrowed plug) stay optional.
- The delivery-horizons list, 12.10, and 15.8 point at the new items.

## Open questions

- Is a SilverBullet player wiki an interim for, or an alternative to, the rpg-engine wiki route
  (15.8)? This decides whether 9.41's audience binding is exercised first on SilverBullet or on
  Outline.
- Should pull routes adopt `$anchor` to block-ref conversion, or keep anchors verbatim and only
  index them? SB.2 part 1 indexes them verbatim (`silverbullet_targets`) and checks `Page$name`
  references against them; the conversion decision still needs part 2's fixture vault.
