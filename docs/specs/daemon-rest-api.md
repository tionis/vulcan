# Daemon REST API

Status: accepted design for Roadmap 10.2 (tokens) and 10.3 (REST API), plus the 11.2 history
endpoints and the 11.3 Git snapshot that build on it.
Scope: per-vault API tokens, request principals, and the HTTP routes the daemon serves for
knowledge reads, history, and writes.
Non-goals: Phase 17 identities and delegable grants, non-loopback listeners and TLS, and a second
implementation of any CLI workflow.

## One listener, one namespace

The REST API extends the companion protocol on the daemon's existing loopback listener. The
companion protocol already defines `GET /capabilities`, `GET /vaults`, `/{id}/sync/...`, the routed
`/{id}/ops/...` reads, jobs, and events. The REST routes live in the same `/{id}/...` namespace
beside them, and they reuse the same transport policy:

- the listener refuses non-loopback addresses;
- every request except `GET /capabilities` and the event upgrade carries
  `Vulcan-Protocol-Version: 1`;
- an `Origin`, when present, must be one the companion credential allows;
- request bodies are limited to 1 MiB, and requests have a 30-second deadline.

Responses use the CLI's `--output json` shapes. Errors use the companion error object
(`{"version": 1, "kind": ..., "detail": ...}`) with an HTTP status: 400 invalid request, 401 missing or invalid
credential, 403 denied by the principal or its permission profile, 404 unknown vault or path, 409
conflict, 503 the vault is not served right now (for example, its index consumer is not running).

## Principals

A bearer credential resolves to exactly one principal:

| Credential | Principal | Reach | Permission profile |
| --- | --- | --- | --- |
| Companion credential (`vulcan daemon companion`) | Device | Every route and every registered vault | The registration's `permissions_profile` (default `unrestricted`) |
| API token (`vulcan vault token create`) | Vault | The REST routes of its own vault, `GET /capabilities`, `GET /health`, `GET /metrics`, and `GET /vaults` (listing only its vault) | The registration's `permissions_profile` |
| Read-only API token (`vulcan vault token create --read-only`) | Vault, read-only | As an API token, but only `GET` (and `HEAD`): any other method is refused with 403 before the route runs | The registration's `permissions_profile` |
| Feed token (`vulcan vault token create --feed`) | Feed | Only `GET /{id}/tasks.ics` and `GET /{id}/agenda.ics` of its own vault | The registration's `permissions_profile` |
| Notify token (`vulcan vault token create --notify --person <name> --label <source>`) | none here | No REST route: every request is refused with 401. It reaches only `POST <endpoint>/notify/<vault>` on the MCP listener (see `docs/guide/notifications.md`) | none: it only records notifications for its person |

The registration's `permissions_profile` is the device's limit for the vault, so it resolves from
built-in profiles and the vault's `config.local.toml` only (`resolve_device_permission_profile`).
A name only the synced `config.toml` defines is refused, as is a synced definition wider than the
device's or with a different policy hook; workflows that later resolve the same name with the full
configuration therefore never exceed the device's definition. The same rule applies to named MCP
remote ceilings and scheduled-job ceilings.

An API token never reaches sync administration (pause, resume, conflict resolution, semantic
plans), jobs, events, routed `ops`, or shutdown. Those stay device-only. A vault principal that
names another vault's ID gets 404, so a token cannot probe other registrations. A feed principal
gets 404 for every route but its vault's calendar feed.

Calendar applications cannot send headers, so the feeds `GET /{id}/tasks.ics` and `GET /{id}/agenda.ics` alone need no protocol header (as does `GET /metrics`, for scrapers, which still needs a bearer credential)
and also accepts a credential as `?token=` or as the HTTP Basic password (the user name is
ignored); a 401 there carries a `WWW-Authenticate: Basic` challenge. Only a feed token is accepted
in those two places. A vault token or the companion credential still works as a bearer header, but
never in a URL, so a subscription URL that leaks (into a calendar provider, a proxy log, or a
synced calendar account) can read the task feed and nothing else, until the token is revoked.
Request audit records log the path without the query string.

Authorization and result filtering reuse `PermissionGuard` and `PermissionFilter`. Reads apply the
profile's read filter, so a restricted caller only sees permitted notes. Writes, Git, and
configuration checks fail with 403 and the guard's message. The daemon adds no policy of its own.

## API tokens

- **Format.** `vat_<token-id>_<secret>`. The token ID is a ULID and is not secret; it names the
  token in listings and revocation. The secret is 32 bytes from the OS generator, base64url
  without padding.
- **Storage.** Tokens live outside vault content, in `daemon/api-tokens.json` under the
  device-local state directory, written atomically with the same file checks as the companion
  credential (no symlinks, bounded size, not group- or world-readable on Unix). Each record holds
  the token ID, the registration ID it belongs to, an optional label, its creation time, and the
  BLAKE3 hash of the secret. The secret itself is shown once, at creation.
- **Why BLAKE3 rather than argon2.** The roadmap sketch named argon2, which is a password hash:
  it slows guessing of low-entropy secrets. These secrets are 256 random bits, so guessing is
  already infeasible and a slow hash would only add per-request cost and a new dependency.
  Verification compares the hash in constant time. Phase 17 can replace the scheme without changing
  the token format.
- **Binding.** A token binds to the registration ID, not the wiki ID, so removing a registration
  and adding another with the same ID does not revive old tokens. Removing a registration makes
  its tokens fail; `vault token list` reports them as orphaned and `vault token revoke` deletes
  them.
- **Scope.** A token's `scope` is `vault` (the default), `read`, `feed`, or `notify`. The store keeps
  version 1 while every token has the `vault` scope and writes version 2 once another scope exists,
  so a daemon that predates scopes refuses the store instead of treating any as a vault token (a
  daemon that knows only some scopes fails to parse an unknown one and refuses the store the same
  way). A `notify` token also stores `notify`: the `person`, `may_alert`, and `per_hour` (30 by
  default); a record with one but not the other is refused.
- **Commands.** `vulcan vault token create <wiki> [--label <text>] [--feed | --read-only | --notify --person <name> [--may-alert] [--per-hour <n>]] [--dry-run]`
  (a notify token needs `--label`, and its person must be declared in the vault's
  `[notifications.people]`),
  `vulcan vault token list [<wiki>]`, and `vulcan vault token revoke <token-id> [--dry-run]`, all
  with JSON output. Listings never include secrets or hashes.

## Routes

`{id}` is a registered wiki ID. Paths after `notes/`, `links/`, `backlinks/`, `canvas/`, and
`history/` are vault-relative and may contain `/`.

### Daemon

- `GET /capabilities`: protocol version and feature flags, extended with `rest`: the daemon-level
  routes (`daemon_routes`), the first path segment of every per-vault route group
  (`vault_route_groups`, such as `doctor` or `graph`), and the `openapi` document's path. A client
  checks a group there before calling it. REST responses are the CLI's JSON reports; reports that
  carry their own `version` field keep it, and the protocol version covers the rest. `credential`
  says what the presenting credential is: `{"scope": "device"}` for the companion credential, or
  `{"scope": "vault" | "read", "wiki_id": ...}` for an API token, so a client that reaches the
  daemon from elsewhere (the companion's remote calendar views) can refuse a credential broader
  than it needs.
- `GET /health`: per visible vault, whether it is served, its cache freshness and last scan error,
  and each observer and consumer (`observer`, `index`, `sync`, `auto-commit`) with whether it runs,
  its restart count, and its last exit error. `healthy` is true when every wanted component runs and
  no cache error is recorded. `GET /{id}/health` reports one vault. The trigger runtime records
  exits when it reaps them and publishes which components run after each reconcile pass.
  `notify` reports this device's notification outbox: `present`, `pending` (deliveries waiting,
  retries included), `failed`, `oldest_pending_ms` and `oldest_pending_age_seconds`, and per
  channel `last_success_ms`, `last_error_ms`, `failing`, and `last_error` (the message, only for the
  companion credential).
- `GET /metrics`: the same as Prometheus text-format gauges (`vulcan_daemon_up`,
  `vulcan_daemon_vault_healthy{vault}`, `vulcan_notify_outbox_present`, `_pending`, `_failed`,
  `_oldest_pending_age_seconds`, `vulcan_notify_channel_last_success_timestamp_seconds{channel}`,
  `_last_error_timestamp_seconds{channel}`, `_failing{channel}`; the guide's table explains each).
  It needs a bearer credential but no protocol header, so a Prometheus scraper on this device can
  read it; vault gauges list only the vaults the principal sees.
- `GET /vaults`: registered vaults visible to the principal.
- `GET /openapi.json`: an OpenAPI 3.1 document for the REST routes, with an HTTP bearer security
  scheme and a note that each request is constrained by the principal's permission profile.

### Reads

Reads run on a blocking thread after an index barrier, so changes made before the request are
indexed, under the registration's profile. Their responses are the CLI's JSON reports.

- **Mounted `vulcan serve` routes.** The single-vault serve router answers these per vault, with its
  query parameters and the retained note-store session: `GET /{id}/search`, `/{id}/notes` (property
  query), `/{id}/query` (query DSL or `QueryAst` JSON), `/{id}/related`, `/{id}/bases/eval`,
  `/{id}/dataview/{inline|query|query-js|eval}`, and `/{id}/mdbase/{query|read|types|contracts|schema|views|view}`.
  The serve envelope's `result` is returned as the body; its failures become companion errors with
  the same status.
- `GET /{id}/notes/{path}`: one note, as `vulcan note get` reads it, with its section, heading,
  block, line, and match selectors.
- `GET /{id}/info/{path}`: a note's metadata, as `vulcan note info` reports it.
- `GET /{id}/metabind/fields/{path}`: a note's Meta Bind fields with their values, as
  `vulcan metabind list --output json` reports them (JS views under the vault's DataviewJS policy).
- `GET /{id}/links/{path}` and `GET /{id}/backlinks/{path}`: outgoing and incoming links, filtered
  by the profile.
- `GET /{id}/canvas`: the canvases and Excalidraw drawings the profile can read, as
  `vulcan canvas list --output json` reports them, as one array of its lines.
- `GET /{id}/canvas/{path}?view=summary|nodes|edges|refs|validate`: one canvas or drawing, as
  `vulcan canvas <view> <path> --output json` reports it (`summary`, the default, is
  `vulcan canvas show`); `path` may also be the path without its extension or a unique name. A
  canvas the profile hides is the same 404, with the same message, as a missing one, and is no
  candidate when a name is resolved; a file a node names that the profile hides reads as `missing`
  (no `resolved_path`) and counts among the missing and broken references, exactly like an absent
  one, so no answer reveals which hidden files exist. A drawing has no `edges` (400); an invalid
  canvas validates as a 200 report with `valid: false`. The CLI and these routes share
  `vulcan_app::canvas`.
- `GET /{id}/graph/stats`, `/{id}/graph/hubs`, and `/{id}/graph/path?from=...&to=...`: from the
  daemon's retained graph, the same one routed CLI graph reports use.
- `GET /{id}/graph/dead-ends` and `/{id}/graph/components`: from the cache, filtered by the profile.
- `GET /{id}/graph/bindings`: the binding projection (`docs/specs/binding-graph.md`) built for the request from the cached frontmatter and the routes' state, never stored, with `vulcan graph bindings`' filters as query parameters (`route`, `note` as a vault path, `edge`, `origin`, `issue`, `issues=true`). The body is `{summary, edges, route_errors}`; edges are limited to notes the profile reads, remote objects whose note is gone are left out under a restricted profile, and route errors then say only which route failed.
- `GET /{id}/graph/relationships`: typed relationships (`vulcan graph relationships`) from the cache, with its filters as query parameters (`type`, `note` and `target` as vault paths, `origin`, `group_by`). The body is `{types, edges, group_by?, groups?}`; an edge to or from a note the profile cannot read is left out, and an unknown type is a 400.
- `GET /{id}/lint/language`: `vulcan lint language` over the notes the profile reads (`query`, `profile`, `language`, `picky`, and comma-separated `disabled_rules` and `disabled_categories`). It sends note text to `language_check.endpoint`: without one it is a 400, and a profile whose network rules do not allow it gets a 403. Nothing is written; failed checker requests are reported in the body.
- `GET /{id}/vectors/models`: the embedding models in the vault's vector index.
- `GET /{id}/vectors/neighbors?q=...` or `?note=...` (`limit` up to 200, optional `provider`): the
  nearest chunks, filtered by the profile. Either form embeds text with the vault's provider, called
  from the daemon with the device-local provider configuration and the key from the daemon's
  environment, so the profile must allow the provider's endpoint; it is checked before any request.
  Related notes are `GET /{id}/related?note=...`, a mounted serve route.
- `POST /{id}/vectors/index` (body: optional `dry_run`, `provider`): embeds new and changed chunks
  behind the mutation gate with an `Idempotency-Key`; the profile must allow indexing and the
  provider's endpoint. A daemon built without the `vectors` feature answers these routes with 501.
- `GET /{id}/doctor`: the vault's diagnostics, as `vulcan doctor` reports them, never repairs. The
  report names every note it flags, so a profile that does not read every note, or that has a policy
  hook, is refused with 403. Optional `group_by=folder|file|target`, `code` (comma-separated link
  codes), `path`, and `target` filter and group link issues as `vulcan doctor`'s flags do; an
  unknown code is a 400.

- `GET /{id}/calendar/agenda?from=YYYY-MM-DD&to=YYYY-MM-DD`: the events of the calendar sources the profile may read, as `vulcan calendar agenda --output json` reports them (default: today plus 7 days in the vault's reminder timezone, at most 366 days), with the open tasks of task-list sources due in the window under `tasks`.
- `GET /{id}/calendar/generations`: `{ "sources": [{ source, refreshed_unix_seconds, last_error?, generation }] }` for every enabled calendar and contact source the profile may read, without reading items. A source's `generation` grows with every refresh that changed something, whichever process ran it (the daemon's source watcher, a CLI read, a webhook), so live views poll this and refetch the agenda or person panel when a generation moves. Sources the profile may not read are absent, like sources that do not exist.
- `GET /{id}/contacts/person?path=<note>&from=&to=`: for the companion's person panel, the contacts matching a readable note (by its `email`, `emails`, or `mail` property, else its name) and their events in the window (default 30 days).
- `GET /{id}/agenda.ics?from=...&to=...&name=...`: the task feed plus daily-note events, events of the calendar sources, and yearly birthday events from the contact sources, all as the profile may read them (sources need its `sources` scope). Read-only, with stable UIDs.
- `GET /{id}/tasks.ics?from=...&to=...&name=...`: the open TaskNotes tasks the profile can read, as
  `vulcan tasks export-ics` writes them (`text/calendar`, `Cache-Control: no-store`): one event per
  open occurrence from `from` (default today) to `to` (default 60 days later), reminders as alarms.
  The calendar name defaults to `<id> tasks`. See the principals section for its credentials.

A registered vault the daemon does not index (files-only, or while the daemon starts) answers 503.

### History (11.2)

History reads Git, not the cache, so it works for any registered vault with a repository. It needs
the profile's Git permission and applies the read filter to the path it names. Whole-vault history
and uncommitted whole-vault diffs need a profile that reads every note, because they name every
changed file. Commit messages are returned as written and may mention other files; a restricted
profile that must not learn other paths should not be given Git access. Revisions are hexadecimal
commit IDs only (4 to 64 digits), so no ref expression or option-like text reaches Git.

- `GET /{id}/history?limit=...`: recent commits (`vulcan git log`).
- `GET /{id}/history/{path}?limit=...`: commits that touched one file.
- `GET /{id}/history/{path}?at=<sha>`: the file's content at that commit.
- `GET /{id}/diff?path=...`: uncommitted changes (`vulcan git diff`).
- `GET /{id}/diff/{path}?from=<sha>&to=<sha>`: one file's diff between two commits.

### Writes

Writes run the shared workflows the CLI and MCP use (`vulcan_app::mcp_notes`, `inbox`, `browse`
moves, `mcp_scan`), so they check the profile, refresh the cache, and auto-commit like the CLI.
Each waits for the host's mutation permit for its vault and repository (`HostedWorkerGate`'s file
write gate, which unlike the Git workers' gate does not require Git permission), so REST writes
serialize with hosted MCP writes and daemon workers.

Every write needs an `Idempotency-Key` header (1 to 128 visible ASCII characters), scoped to the
principal and vault. The key's record is written as pending before the workflow runs and completed
with the response after; a replay of the same method, path, query, and body returns the stored
response, a different request under the same key is refused with 409, and so is a key whose
outcome was never recorded (the daemon stopped mid-write), so an ambiguous write is never run
twice. Records live under `daemon/rest-idempotency/` in the state directory, one file per key, and
are pruned after a day. A response timeout ends only the caller's wait; the write still records
its outcome for a later replay.

- `POST /{id}/notes`: create a note (`path`, `body`, `template`, `frontmatter`).
- `PUT /{id}/notes/{path}`: replace content (`content`, `preserve_frontmatter`). A PUT confirms
  the replacement by itself.
- `PATCH /{id}/notes/{path}`: find and replace (`find`, `replace`, `all`, selectors).
- `DELETE /{id}/notes/{path}`: delete a note; confirms by itself, `dry_run` previews.
- `POST /{id}/append/{path}`: append (`text`, `mode`, `heading`).
- `POST /{id}/inbox`: quick capture (`text`), checked against write access to the inbox note.
- `POST /{id}/move`: move or rename with link rewriting (`source`, `destination`, `dry_run`). The
  profile must allow refactoring the note and writing every file the move changes; a dry run
  plans the move first and its changed files are checked before anything is written.
- `POST /{id}/scan`: an incremental scan, or a full one with `full`.
- `POST /{id}/lint/apply`: `vulcan lint apply` with a `lint/language` answer as `report`, `accept` (`[{id, replacement}]`) or `all`, and `no_commit`. It previews unless `dry_run` is false and never asks the checker; the profile must read and write every note it edits.
- `POST /{id}/refactor/link-titles`: `vulcan refactor link-titles` over the notes the profile reads (`query`, `overwrite`, `bare_urls`, `autolinks`, `urls`, `no_commit`). It previews unless `dry_run` is false. Every note with links to title must be writable (403 otherwise); each URL is fetched under the profile's network rules, and one they refuse is reported as failed with its links left alone.
- `POST /{id}/refactor/relationships/reconcile`: `vulcan refactor relationships reconcile` over the notes the profile reads (`query`, `direction`, `format`, `no_commit`). It previews unless `dry_run` is false; with a `direction`, the profile must allow refactoring every note the change would touch, previews included. Without one it only reports the disagreements.
- `POST /{id}/update`: `where` filters (at least one), `set` properties, and `unset` properties,
  through `vulcan_app::properties::update_properties_where`. The notes are selected once, before
  any change, and the changes are applied in order and auto-committed together.
- `POST /{id}/metabind/set/{path}` (`target`, `value`), `/{id}/metabind/apply/{path}`, and
  `/{id}/metabind/press/{path}` (`button` or a one-based `line`), each with `dry_run`: the
  `vulcan_app::metabind` workflows behind `vulcan metabind set|apply|press`, answering with their
  JSON reports. Every written file is checked against the profile's write access. A press's
  JavaScript actions need a trusted vault and `metabind.enable_js` as on the CLI; edits written
  before a failing action stay written and are refreshed and committed. They give a web client
  everything Meta Bind's in-note editing needs; Vulcan has no web UI of its own yet.

- `POST /{id}/git/snapshot` (11.3): tag or branch the current commit as a named snapshot through
  `vulcan_app::git_ops::snapshot`, as `vulcan git snapshot` does. Body: `name` (required),
  `kind` (`tag`, the default, an annotated tag recording who took it and when, or `branch`),
  `message` (the tag message), `replace`, and `dry_run`. It needs the profile's Git permission
  (403 otherwise) but no note access, since it writes no file. The commit is the `[git] branch`
  tip when one is configured, otherwise `HEAD`; the response is the snapshot report (`name`,
  `kind`, `reference`, `commit`, `created`, `replaced`, `uncommitted`, `dry_run`), where
  `uncommitted` counts the changed paths a snapshot of commits does not hold. A name that already
  names the same commit answers `created: false`; one naming another commit answers 409 unless
  `replace` moves it, and an invalid name, a configured branch that does not exist, or a
  repository without a commit answers 400. Snapshots stay local: sync pushes the branch it syncs,
  never snapshot tags or branches (an open question for Eric is whether to offer pushing them).

Every body accepts `no_commit`. Route-given fields (`note`, `confirm`) are refused in the body.

### Integration routes (15.7)

`vulcan_daemon::rest_integrations` serves the routes of `[integrations.routes]` under the
registration's profile, which must read every note (route reports name the notes and documents a
route maps). Responses match `vulcan integration ... --output json`.

- `GET /{id}/integrations/routes`: the configured routes.
- `GET /{id}/integrations/routes/{name}`: status, run history (outcomes, counts, sanitized
  messages), binding count, and pull conflicts.
- `GET /{id}/integrations/routes/{name}/conflicts`: the conflicts a pull or mirror route marked for
  review, as `vulcan integration conflicts <name> --output json` reports them.
- `POST /{id}/integrations/routes/{name}/conflicts/continue|abort` (`?dry_run=true` to preview):
  accepts the resolved files or restores their local side, under the registration's profile (every
  file an abort rewrites is checked first) and the vault's mutation permit, without contacting the
  remote or auto-committing. Remaining markers (`continue`) or malformed ones answer `409`; a route
  of a connector without conflict markers answers `422`. No idempotency key: a repeated request
  finds nothing left to do.
- `POST /{id}/integrations/routes/{name}/plan`: a dry run, answered with the route run report. It
  reads the remote side within the 30-second request deadline.
- `POST /{id}/integrations/routes/{name}/run`: checks that the route exists, is enabled, and applies
  on this device, then starts a live run in the background and answers `202 {route, run}`. The run
  takes the vault's mutation permit, the route's lock, its budgets and dependencies, and records its
  outcome in route history, where the status route reports it. A trigger while the daemon runs the
  route asks for one follow-up run (`run: "queued"`), so a burst costs at most two runs. No
  idempotency key: repeating the request starts or queues the same run.
- `DELETE /{id}/integrations/routes/{name}/run`: cancels the daemon's run before its next change
  (`{route, cancelled}`); daemon shutdown cancels it the same way.
- `POST /{id}/integrations/routes/{name}/webhook`: starts the route like `run` for a request signed
  with the secret in the environment variable the route's `webhook_secret_env` names on the
  daemon's device. The `Outline-Signature` or `Vulcan-Signature` header carries
  `t=<unix seconds or milliseconds>,s=<hex HMAC-SHA256 of "<t>.<body>">`; a timestamp more than
  five minutes from the daemon's clock is refused. It needs no bearer credential or protocol
  header, and every refusal (no such vault, route, or secret; a missing, stale, or wrong
  signature) is the same `401`. A verified event that cannot need a run (an Outline event about
  something other than a document, about another collection, or reporting exactly the document
  state the route's publish mapping or pull bindings recorded) answers `200 {route, run:
  "ignored", reason}`. Other events start the run after `webhook_debounce_seconds` (10 by
  default) without further webhooks, at most five such periods after the first, and record
  `origin: "webhook"` in route history (REST runs record `rest`). The companion listener is loopback-only, so a remote sender
  reaches it through a reverse proxy that forwards only this path.

`vulcan_daemon::rest_hedgedoc` serves live HedgeDoc sessions (`vulcan hedgedoc share`) under the
registration's profile:

- `GET /{id}/integrations/hedgedoc/sessions`: the live sessions on the vault's notes, whoever holds
  them (the daemon, a terminal, or an editor), among the notes the profile reads: `[{path,
  connector, remote_url, holder, pid, started_unix_ms}]`, as `vulcan hedgedoc sessions --output
  json`.
- `POST /{id}/integrations/hedgedoc/sessions` with `{note, route?, profile?, duration_seconds?}`:
  starts a session on a bound note on a daemon thread and answers `201 {path, note_url, holder,
  revision}` once it is connected and reconciled, or the reason it could not start (`409` for a
  note another session holds or two texts never synced, `404` for a missing HedgeDoc note, `403`
  for one the session may not open, `422` otherwise, `504` when HedgeDoc does not answer within
  30 seconds). The session runs until stopped, until `duration_seconds`, until it fails (logged),
  or until the daemon shuts down, which stops every session after it sends its last edits and
  before the final synchronization. No idempotency key: repeating the request is refused with
  `409` while the session runs. `vulcan hedgedoc share --daemon` uses this endpoint.
- `POST /{id}/integrations/hedgedoc/sessions/stop` with `{note, wait_seconds?}`: asks the session on
  the note to stop, waiting up to `wait_seconds` (10 by default, at most 60) for it to let go:
  `{path, stopped}`, or `404` when no session holds the note.

## Delivery

1. Tokens and principals: the token store, `vault token` commands, and middleware that resolves
   either credential to a principal and enforces its reach.
2. Daemon and read routes, plus `openapi.json`.
3. History routes.
4. Write routes with idempotency.

Each slice ships with tests and its roadmap update.
