# Language diagnostics

`vulcan lint language` checks the prose of notes for spelling, grammar, and style issues with a
[LanguageTool](https://languagetool.org) server, and `vulcan lint apply` applies the suggestions
you accept. Checking is always an explicit command: scans, `doctor`, exports, saves, and the
daemon never send text anywhere, and nothing is ever corrected automatically.

```bash
vulcan lint language                                  # every note
vulcan lint language 'from notes where file.folder = "Drafts"' --profile german
vulcan --output json lint language Drafts/Post.md > report.json
vulcan lint apply report.json --accept 1f2e3d4c5b6a --dry-run
vulcan lint apply report.json --accept 1f2e3d4c5b6a --accept 0a9b8c7d6e5f=2
```

## Choosing a server

There is no default server. Set one explicitly, preferably a self-hosted one, since checking
sends the prose of the selected notes to it:

```toml
[language_check]
endpoint = "http://localhost:8081"       # e.g. the erikvl87/languagetool container
```

A remote service works the same way (`https://api.languagetool.org` for the free public API,
`https://api.languagetoolplus.com` for premium accounts). Premium accounts add a user name and
the name of the environment variable that holds the API key; the key itself never appears in
configuration or reports:

```toml
[language_check]
endpoint = "https://api.languagetoolplus.com"
username = "me@example.com"
api_key_env = "LANGUAGETOOL_API_KEY"
```

The permission profile must allow the endpoint's host (`network` in the profile); a denied host
fails the command before anything is sent.

## What is checked

Only prose is sent as text to check: paragraphs, headings, list items, block quotes, table
cells, link labels, wikilink aliases, and footnotes. Everything else stays in the request as
markup that LanguageTool reads only as context, so every reported position maps back to the
exact bytes of the note:

- frontmatter, code spans and blocks, inline and display math, HTML, images, `%%` comments;
- URLs, e-mail addresses, autolinks, tags, block ids (`^id`), Dataview inline field keys
  (`key::`), callout markers (`[!note]`), wikilinks without an alias;
- Templater `<% … %>` and `{{…}}` template expressions;
- generated Waypoint and Landmark regions.

Inline code, math, URLs, and similar inline content read as a placeholder word, so the sentence
around them still parses. More can be excluded:

```toml
[language_check]
ignore_paths = ["Templates/**", "Archive/**"]   # notes never checked
ignore_patterns = ['\b[A-Z]{2,}-\d+\b']           # e.g. ticket ids
ignore_syntax = ["tables", "blockquotes"]         # also: headings, link_text, footnotes
```

## Languages, rules, and dictionaries

`language = "auto"` (the default) lets the server detect the language of each request; long notes
are split at paragraph boundaries into requests of at most `max_request_chars`, so notes that
switch language between paragraphs are detected per part. `preferred_variants` picks the variant
used for a detected language (`["en-GB", "de-AT"]`). A note can fix its language with the `lang`
property (rename it with `language_property`).

```toml
[language_check]
language = "auto"
preferred_variants = ["en-GB"]
mother_tongue = "de"
picky = false
disabled_rules = ["WHITESPACE_RULE", "EN_QUOTES"]
disabled_categories = ["TYPOGRAPHY"]
dictionary = ["Vulcan", "Grimoire"]
dictionary_files = ["Meta/Dictionary.md"]   # one word per line, or `- word` list items
```

Dictionary words are never reported as misspelled. Rule and category ids are LanguageTool's; the
`rule_id` and `category_id` of each diagnostic tell you what to disable.

Named profiles replace any of these settings for one run with `--profile <name>`; their lists
replace the base lists rather than extending them:

```toml
[language_check.profiles.german]
language = "de-DE"
disabled_rules = ["GERMAN_SPELLER_RULE"]
```

`--language`, `--picky`/`--no-picky`, `--disable-rule`, and `--disable-category` adjust a single
run.

## The report

Each diagnostic has a stable `id`, the byte range (`start`, `end`) with `line` and `column`, the
`text` it covers, the message, the rule and category, a `class` (`spelling`, `grammar`, `style`,
or `other`), the language checked, up to `max_replacements` replacements, and `fixable`: whether
the range lies wholly in prose, so replacing it cannot damage Markdown syntax. Each note carries
the hash of the content that was checked.

Requests that fail after their retries are listed under `failures` with a kind
(`authentication`, `rate_limited`, `too_large`, `timeout`, `unavailable`, `rejected`,
`malformed`, `permission_denied`); the other notes are still checked, and the command exits 1.
Notes that were ignored, larger than `max_note_bytes`, without prose, or beyond the run's
`max_requests` are listed under `skipped`. With `--exit-code` the command exits 2 when it found
issues, for use in CI.

Requests run `concurrency` at a time with a `timeout_seconds` limit each; timeouts, unreachable
servers, server errors, and HTTP 429 are retried `retries` times, after the server's
`Retry-After` when it sends one.

LanguageTool's answers are not stored anywhere: the report is the only output, and the vault and
its cache never depend on it.

## Applying suggestions

`vulcan lint apply` takes a saved JSON report and the diagnostics you accept, and never asks the
server again:

```bash
vulcan --output json lint language Drafts/ > report.json
vulcan lint apply report.json --accept 1f2e3d4c5b6a --accept 0a9b8c7d6e5f=2 --dry-run
vulcan lint apply report.json --all      # every fixable diagnostic's first replacement
```

`--accept <id>` takes the first replacement, `--accept <id>=<n>` the nth. Every patch is shown
with its line before and after. A suggestion is refused, and reported, when the note changed since
the report was made, when its range no longer reads its text, when it overlaps another accepted
suggestion, when its range touches Markdown syntax, or when it has no such replacement. The
accepted suggestions of all notes are written together as one change that is refused as a whole
if a note changes while it is written, and committed when auto-commit is on (`--no-commit`
suppresses it).

## Agents and the daemon

Over MCP, `lint_language` runs a check with the same options (`query`, `profile`, `language`,
`picky`, `disabled_rules`, `disabled_categories`) and returns the report. It is listed only to
profiles with network access and refused, with the reason, when no endpoint is configured or the
profile's network rules do not allow it. `lint_apply` takes that result unchanged as `report`,
with `accept: [{"id": "...", "replacement": 2}]` or `all: true`; it previews unless called with
`dry_run: false`. The daemon serves the same pair as `GET /{id}/lint/language` and
`POST /{id}/lint/apply` (see the [REST API guide](rest-api.md)).

## Migrating from the LanguageTool plugin

Notes written for the Obsidian LanguageTool plugin keep working: with the default
`property_adapters = ["languagetool"]`, `lt-language` (and the legacy `lt_language`) sets the
note's language, `lt-picky` its level, and `lt-dictionary`, `lt-disabledRules`, and
`lt-disabledCategories` extend the configured lists for that note. `vulcan config import
languagetool` copies the plugin's server, account name, language, variants, mother tongue, picky
mode, rule, category, and dictionary settings into `[language_check]`; it never imports the API
key.

The plugin's underlines, hover explanations, accept and reject buttons, and checking as you type
are editor features; they are planned for the web editor, which will use the same checker and
apply workflow.
