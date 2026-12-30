# Daemon REST API

The daemon serves an HTTP API on its loopback listener, the same one the Obsidian companion uses.
It answers reads from the daemon's retained index, so a script, a dashboard, or another program can
query a vault without starting a CLI process per request. Responses are the same JSON the CLI prints
with `--output json`.

The API listens on loopback only (`127.0.0.1:3210` by default; see `vulcan daemon config show`).
It is not meant to be exposed to a network directly.

## Get a token

Register the vault, start the daemon, and create a token for the vault:

```bash
vulcan vault add notes ~/vaults/notes --no-sync   # or keep Git sync enabled
vulcan daemon start --detach
vulcan vault token create notes --label dashboard
```

The token (`vat_…`) is printed once. Store it where the client keeps secrets; Vulcan keeps only a
hash. `vulcan vault token list` shows token IDs and labels, and
`vulcan vault token revoke <token-id>` revokes one immediately.

A token reaches only its own vault. Every request runs under the vault's registered permission
profile (`vulcan vault set notes --permissions-profile <profile>`): reads return only notes the
profile may read, and operations it does not allow fail with 403. A token cannot reach Git sync
administration, the job and event streams, or other vaults; those answer 404.

`vulcan vault token create notes --read-only` creates a read-only token: it reaches the same reads
but every write route answers 403 `this API token is read-only`, whatever the profile allows. Give
one to a client that only reads, especially one outside this device, such as the Obsidian
companion's remote calendar views. `GET /capabilities` names the presenting credential's scope
(`credential.scope` is `vault`, `read`, or `device`) so such a client can check it.

That profile is this device's limit for the vault, so it must be a built-in profile or one defined
in this device's `daemon.toml` or the vault's `.vulcan/config.local.toml`, neither of which is synced
(`vulcan config permissions profile create <name> --target device`). A profile defined only in the
synced `.vulcan/config.toml` is refused, and so is a synced definition that widens the device's,
so nobody who can push to the vault can raise what its token or the daemon may do.

## Make a request

Every request carries the token and the protocol version header:

```bash
TOKEN=vat_...
curl -s -H "Authorization: Bearer $TOKEN" -H "Vulcan-Protocol-Version: 1" \
  "http://127.0.0.1:3210/notes/search?q=dashboard&limit=5"
```

## Routes

`{id}` is the registered wiki ID. Note paths are vault-relative and may contain `/`.

| Route | Answers like |
| --- | --- |
| `GET /{id}/search?q=...` | `vulcan search` (keyword) |
| `GET /{id}/notes?where=...&sort=...&limit=...` | `vulcan query` with property filters |
| `GET /{id}/query?dsl=...` | `vulcan query` with the query DSL |
| `GET /{id}/dataview/query?dql=...` | `vulcan dataview query` |
| `GET /{id}/bases/eval?file=...` | `vulcan bases eval`; in a worldbuilding collection rows carry their `wb` answers, with `at`, `timeline` and `players` as `--at`, `--timeline` and `--players` |
| `GET /{id}/notes/{path}` | `vulcan note get` (supports `heading`, `section_id`, `block_ref`, `lines`, `match`, `context`, `no_frontmatter`, `raw`) |
| `GET /{id}/info/{path}` | `vulcan note info` |
| `GET /{id}/metabind/fields/{path}` | `vulcan metabind list` |
| `GET /{id}/links/{path}`, `GET /{id}/backlinks/{path}` | `vulcan links`, `vulcan backlinks` |
| `GET /{id}/graph/stats`, `/graph/hubs`, `/graph/path?from=...&to=...` | `vulcan graph stats|hubs|path` |
| `GET /{id}/graph/dead-ends`, `/graph/components` | `vulcan graph dead-ends|components` |
| `GET /{id}/graph/bindings?route=&note=&edge=&origin=&issue=&issues=` | `vulcan graph bindings` |
| `GET /{id}/graph/relationships?type=&note=&target=&origin=&group_by=` | `vulcan graph relationships` |
| `GET /{id}/lint/language?query=&profile=&language=&picky=&disabled_rules=&disabled_categories=` | `vulcan lint language`; sends note text to `language_check.endpoint`, so the profile must allow it; rule and category lists are comma-separated |
| `GET /{id}/vectors/models` | `vulcan vectors models` |
| `GET /{id}/vectors/neighbors?q=...` or `?note=...` | `vulcan vectors neighbors`; embeds with the vault's provider from the daemon, so the profile must allow the provider's endpoint (the key comes from the daemon's environment) |
| `GET /{id}/doctor?group_by=...&code=...&path=...&target=...` | `vulcan doctor` (diagnostics only, never `--fix`), with its `--group-by`, `--code` (comma-separated), `--path`, and `--target`; needs a profile that reads every note |
| `GET /{id}/mdbase/...` | the `vulcan serve` mdbase routes |
| `GET /{id}/history?limit=...` | `vulcan git log` |
| `GET /{id}/history/{path}` | `vulcan note history`; with `?at=<commit>`, the file's content at that commit |
| `GET /{id}/diff?path=...` | `vulcan git diff` (uncommitted changes) |
| `GET /{id}/diff/{path}?from=<commit>&to=<commit>` | one file between two commits, or from a commit to the working tree when `to` is left out |
| `GET /{id}/tasks.ics?from=...&to=...&name=...` | `vulcan tasks export-ics`, as an iCalendar feed (see [Calendar feed](#calendar-feed)) |
| `GET /{id}/agenda.ics?from=...&to=...&name=...` | The task feed plus daily-note events, calendar sources, and birthdays (see [Calendar feed](#calendar-feed)) |
| `GET /health` | each visible vault: whether it is served, its cache state and last scan error, and each watcher component (`observer`, `index`, `sync`, `auto-commit`) with whether it runs, how often it restarted, and its last error; `healthy` summarizes; `notify` reports the notification outbox ([Notifications](notifications.md#monitoring-the-outbox)) |
| `GET /{id}/health` | the same for one vault |
| `GET /metrics` | vault health and the notification outbox as Prometheus gauges, with a bearer token but no protocol header, for a scraper on this host |
| `GET /vaults` | registered vaults visible to the token |
| `GET /openapi.json` | an OpenAPI 3.1 description of these routes |
| `GET /capabilities` | the protocol version and features, with `rest.vault_route_groups` listing the per-vault route groups this daemon serves |

Errors are JSON objects with `kind` and `detail`: 400 for an invalid request, 401 for a missing or
revoked token, 403 when the profile denies the operation, 404 for an unknown vault or note, and 503
when the daemon does not index the vault (a files-only directory, or while it is starting).

## Calendar feed

`GET /{id}/tasks.ics` serves the vault's open TaskNotes tasks as an iCalendar feed, the same one
`vulcan tasks export-ics` writes, so a calendar app can subscribe to it and deliver task reminders
as alarms. It covers today through 60 days ahead unless `from` and `to` say otherwise, and shows
only tasks the vault's permission profile may read.

Calendar apps cannot send headers, so create a feed token for the subscription:

```bash
vulcan vault token create notes --feed --label phone-calendar
```

Subscribe to `http://127.0.0.1:3210/notes/tasks.ics?token=vat_...`, or to the URL without the
token, giving the token as the password when the app asks (any user name). A feed token reads this
feed and nothing else, and only a feed token is accepted in the URL or as a password, so a leaked
subscription URL exposes your task list but cannot read notes or write. Revoke it with
`vulcan vault token revoke <token-id>`.

`GET /{id}/agenda.ics` takes the same token and window and adds the events written in daily notes, the events of the vault's calendar sources, and birthdays from its contact sources (yearly events), so one subscription shows the whole day. Calendar and contact sources appear only when the registration's permission profile names them in its `sources` scope; their data is as fresh as the last `vulcan calendar refresh` on the device that serves the feed.

The daemon listens on loopback only. For a calendar on another device, put an HTTPS reverse proxy
in front of the daemon that forwards only `/<id>/tasks.ics`; the token in the URL is then
protected by TLS in transit, though the proxy and calendar provider may still store the URL.

## Writes

Writes take a JSON body and an `Idempotency-Key` header. Pick a fresh key for each new write and
reuse it only to retry that same request: a retry returns the original response instead of writing
twice. If the daemon stopped before it recorded a write's outcome, the key is refused with 409;
check the vault before writing again with a new key.

```bash
curl -s -X POST -H "Authorization: Bearer $TOKEN" -H "Vulcan-Protocol-Version: 1" \
  -H "Idempotency-Key: $(uuidgen)" -H "Content-Type: application/json" \
  -d '{"path": "Inbox/Idea", "body": "A fresh idea."}' \
  http://127.0.0.1:3210/notes/notes
```

| Route | Answers like | Body |
| --- | --- | --- |
| `POST /{id}/notes` | `vulcan note create` | `path`, `body`, `template`, `frontmatter` |
| `PUT /{id}/notes/{path}` | `vulcan note set` | `content`, `preserve_frontmatter` |
| `PATCH /{id}/notes/{path}` | `vulcan note patch` | `find`, `replace`, `all`, and the `note get` selectors |
| `DELETE /{id}/notes/{path}` | `vulcan note delete` | optional `dry_run` |
| `POST /{id}/append/{path}` | `vulcan note append` | `text`, `mode`, `heading` |
| `POST /{id}/inbox` | `vulcan inbox` | `text` |
| `POST /{id}/move` | `vulcan refactor move` | `source`, `destination`, `dry_run` |
| `POST /{id}/lint/apply` | `vulcan lint apply` | `report` (a `lint/language` answer), `accept` (`[{id, replacement}]`), `all`, `dry_run` (default true), `no_commit` |
| `POST /{id}/refactor/link-titles` | `vulcan refactor link-titles` | `query`, `overwrite`, `bare_urls`, `autolinks`, `urls`, `dry_run` (default true), `no_commit`; fetches under the profile's network rules |
| `POST /{id}/refactor/relationships/reconcile` | `vulcan refactor relationships reconcile` | `query`, `direction`, `format`, `dry_run` (default true), `no_commit` |
| `POST /{id}/update` | `vulcan note update` and `note unset` | `where` (one or more filters), `set` (properties to write), `unset` (properties to remove), `dry_run` |
| `POST /{id}/scan` | `vulcan scan` | `full` |
| `POST /{id}/metabind/set/{path}` | `vulcan metabind set` | `target`, `value` (text, as the input takes it), `dry_run` |
| `POST /{id}/metabind/apply/{path}` | `vulcan metabind apply` | `dry_run` |
| `POST /{id}/metabind/press/{path}` | `vulcan metabind press` | `button` (an id) or `line`, `dry_run` |
| `POST /{id}/vectors/index` | `vulcan vectors index` | `dry_run`, `provider`; needs index permission and network access to the provider |

Every write body also accepts `no_commit`. Writes run under the profile like reads, so a read-only
profile cannot write, and a move needs permission to refactor the note and to write every file whose
links it rewrites. Writes wait their turn with the daemon's other writers to the same vault, then
refresh the index and auto-commit as the CLI would.

## History

History and diffs read Git directly, so they also work for vaults the daemon does not index. They
need a profile that allows Git. Whole-vault history and uncommitted diffs name every changed file,
so they also need a profile that reads every note; a restricted profile can still ask for one file
it may read. Commits are named by their hexadecimal ID only, not by branch names or `HEAD~1`.
Commit messages are shown as written and can mention other files.

Reads wait until the daemon has indexed every change made before the request, so a note written a
moment ago is found. `GET /{id}/related` and `search` with `mode=hybrid` use the vault's own
embedding configuration, as `vulcan serve` does.
