# Web archival

Links rot. `vulcan web archive` records a web archive snapshot next to each external URL a note
links to, so a reader can still see the page after it moves or disappears. The note stays
ordinary Markdown: by default each snapshot is an annotation link after the original, in the form
the Wayback Archiver Obsidian plugin writes, and the original URL is kept.

```bash
vulcan web archive --dry-run                     # plan from the notes alone: no network, no writes
vulcan web archive --note Reading/Article.md     # one note
vulcan web archive 'from notes where file.tags contains "sources"' --profile research
vulcan --output json web archive --no-commit
```

```markdown
See [the spec](https://example.com/spec) [(Archived on 2026-12-27)](https://web.archive.org/web/20261227101500/https://example.com/spec).
```

## What is archived

- Markdown links, reference links (`[text][ref]`), autolinks (`<https://...>`), and HTML
  `<a href="...">` elements.
- Bare `http(s)://` URLs in text (turn off with `bare_urls = false`).
- Images and `<img src="...">`, with `images = true`.
- URLs in frontmatter properties, with `properties = true`: a plain URL value, a Markdown link
  destination, or a list of them. Their snapshots go in `archive_<key>` (for `source:` that is
  `archive_source:`), a list when the value is a list or holds several URLs. Keys starting with
  `archive_` are never archived themselves.

Code, math, `%%` comments, reference definitions, Dataview inline field values (`source:: url`),
and URLs that already point into an archive (the Wayback Machine, archive.today under any of its
domains, Web Gyotaku) are left alone. `exclude_domains`, `domains`, `exclude`, `include`, and
`exclude_paths` narrow the selection; excluded URLs are reported under `skipped`.

## How snapshots are recorded

`record` chooses the policy:

- `append` (the default) adds an annotation link right after the original link, on the same line.
  An HTML link gets an `<a>` element instead.
- `replace` points the link at the snapshot. The original URL then survives only inside the
  snapshot URL; reference links and HTML attributes with entities are reported as conflicts,
  since their destination cannot be swapped in place. An existing annotation of the same page
  is used, without asking a provider, and removed.
- `frontmatter` keeps the note body as written and lists snapshot URLs in a frontmatter key
  (`frontmatter_key`, default `archives`). Each snapshot URL carries the page it captured, so
  the list maps back to the links.

`link_text` is the annotation text: `{date}` is the snapshot's date in `date_format` (a
`strftime` format, default `%Y-%m-%d`), `{provider}` the provider's name.

### Repeats, drift, and ambiguity

A URL already followed by a snapshot of it (compared without scheme, `www.`, default port, or
trailing slash, and after substitution rules) is `current`: running the command again changes
nothing and contacts no provider. With `freshness_days` set, an older snapshot is `stale`;
`--recapture` replaces it with a new one in place. Vulcan never duplicates or silently replaces an
annotation it is unsure about. These are reported for review and left alone:

- `mismatched`: the annotation after a link archived another URL, usually because the link was
  edited after it was archived.
- `ambiguous`: several matching snapshots follow a link during `--recapture` or in replace mode.
- `conflict`: the frontmatter key holds something other than snapshot URLs, or the link's form
  cannot be recorded with the chosen policy.

## Providers

`providers` lists the adapters a profile tries, in order; a later one is the fallback when an
earlier one fails or has nothing.

| Provider | Lookup | Capture | API |
|---|---|---|---|
| `wayback` | yes | yes, with keys | CDX server (`/cdx/search/cdx`) for the newest successful snapshot; Save Page Now 2 (`POST /save`, then `/save/status/<job>`) for captures |
| `archive_today` | yes | no | Memento `TimeMap` (`/timemap/<url>`). Its submit page is a browser flow behind a CAPTCHA, which Vulcan does not imitate. |

Web Gyotaku snapshots are recognized in notes, but there is no adapter for requesting them.

In `capture` mode (the default) the Wayback Machine captures each URL anew, unless
`freshness_days` is set, in which case a snapshot younger than that is reused (Save Page Now also
gets `if_not_archived_within`). In `lookup` mode no provider is asked to capture; only snapshots
they already have are recorded. A lookup-only provider such as archive.today acts as a lookup in
either mode.

Captures need Save Page Now keys from <https://archive.org/account/s3.php>, read from the
environment: `VULCAN_WAYBACK_ACCESS_KEY` and `VULCAN_WAYBACK_SECRET_KEY` unless the device names
other variables. Without them, or when they are rejected, the URL fails with `auth`, the provider
is not asked to capture again in that run, and the next provider is tried.

## Configuration

Profiles hold no secrets and live in the shared config:

```toml
[web.archive]
default_profile = "research"

[web.archive.profiles.research]
providers = ["wayback", "archive_today"]
mode = "capture"                 # capture | lookup
record = "append"                # append | replace | frontmatter
link_text = "(Archived on {date})"
properties = true
exclude_domains = ["intranet.example"]
exclude_paths = ["Private"]
substitutions = [{ find = "://m.", replace = "://" }]
freshness_days = 30
max_urls = 50
concurrency = 2
```

Without any profile, `default` is built in: Wayback only, capture, append. Substitution rules
(`find`, `replace`, and `regex = true` for a regular expression with `$1` references) rewrite a
URL before it is looked up or captured, for example a mobile host to the desktop one; the note
keeps the URL as written.

Provider endpoints, credential variable names, timeouts, and retries are each device's own. They
belong in `.vulcan/config.local.toml` (or the device's `daemon.toml`), and are ignored with a
diagnostic in the shared config:

```toml
[web.archive.providers.wayback]
access_key_env = "SPN_ACCESS"
secret_key_env = "SPN_SECRET"
timeout_seconds = 30
retries = 2
poll_interval_seconds = 5
max_wait_seconds = 120

[web.archive.providers.archive_today]
endpoint = "https://archive.ph"
```

`vulcan help config` lists every key.

## Limits and failures

A run sends at most `max_urls` distinct URLs to providers (`--max-urls` overrides it), with
`concurrency` in flight. The rest are reported as `deferred`; the next run picks them up. Each
request has the device's timeout; timeouts, connection errors, HTTP 429, and server errors are
retried with backoff, and a provider still rate-limiting after its retries is not asked again in
that run. Responses are read up to 1 MiB, and a provider that answers with a snapshot of another
page is treated as malformed. The JSON report lists every attempt per URL with its provider,
operation, outcome, and error kind (`auth`, `rate_limited`, `unavailable`, `timeout`,
`malformed`, `rejected`, `denied`), and the providers' state for the run.

Errors name endpoints without their query, and credentials never appear in reports or logs.
Every request is checked against the permission profile's network rules, and every note written
against its write rules.

## Safety

- `--dry-run` reads the notes and reports the plan. It contacts no provider, submits no capture,
  and writes nothing; the same notes give the same plan.
- Each note is written as soon as its URLs are resolved, in one journaled change whose preimage is
  the text that was scanned. A note edited in the meantime is reported and left as it is. An
  interrupted run keeps every note it finished, and the next run reads the annotations back from
  the notes and continues.
- Written notes are rescanned, trigger plugin `on_refactor` hooks (action `web-archive`), and are
  committed when auto-commit is on (`--no-commit` suppresses it).
- Scanning, `doctor`, export, and ordinary note reads never contact an archive.

## Coming from Wayback Archiver

Notes written by the plugin need no conversion: its annotation links, replaced links, and
`archive_<key>` properties are what Vulcan reads and writes. `vulcan config import
wayback-archiver` (preview with `--dry-run`) turns each of its profiles into a
`[web.archive.profiles.<id>]` and its active profile into `default_profile`, mapping the settings
as follows and reporting the rest as skipped:

| Wayback Archiver | Vulcan |
|---|---|
| `archiveLinkMode` | `record` (`append`, `replace`) |
| `archiveLinkText`, `dateFormat` | `link_text`, `date_format` (`strftime` instead of date-fns) |
| `ignoredDomains`, `ignorePatterns` | `exclude_domains`, `exclude` |
| `urlPatterns` | `include` |
| `pathPatterns` (only notes in these folders) | not imported: select notes with a query, or list other folders in `exclude_paths` |
| `substitutionRules` | `substitutions` |
| `archiveBareUrls`, `archiveProperties` | `bare_urls`, `properties` |
| `archiveFreshnessDays` | `freshness_days` |
| `defaultArchiveProviders` | `providers` (`wayback`, `archive_today`; `megalodon` is dropped) |
| `maxRetries`, `maxFreshCaptureWaitSeconds` | not imported: device-local `retries` and `max_wait_seconds` in `[web.archive.providers.wayback]` |
| `spnAccessKey`, `spnSecretKey` | never imported: environment variables (`VULCAN_WAYBACK_ACCESS_KEY`, `VULCAN_WAYBACK_SECRET_KEY`) |

A pattern or substitution rule Vulcan's regular expressions do not accept (lookbehind, `$&` in a
replacement) and a date-fns token without a `strftime` equivalent are reported rather than
imported.

Editor commands, context menus, the progress modal, the failed-archive log, and archive.today's
experimental browser submission are plugin UI and are not reproduced.
