---
name: daily-notes
description: Work with daily and periodic notes, including event extraction.
version: 8
tools:
  - daily
  - daily_latest
  - daily_today
  - daily_open
  - daily_append
  - daily_export_ics
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Daily Notes

## When to Use This Skill

Use this skill for daily note creation, review, journaling, and event-oriented workflows.

## Recommended Flow

<!-- vulcan:cli -->
- For “latest daily note,” use MCP `daily` with `operation: latest` or CLI `daily latest`. This means the newest existing configured daily note, not today.
- For a read of today, use MCP `daily` with `operation: today`; `exists: false` means today is absent and never falls back to latest.
- Use CLI `today`/`daily today` only when the intent is to open or create today’s note. Use `daily show` for a read-only known-date lookup.
- For any other day, use `daily open <date> --no-edit` (or `--dry-run` to learn the resolved path without creating it). New notes render the configured daily template with `{{date}}` set to that day.
- CLI date arguments (`open`, `show`, `append --date`, `list --from/--to`) accept `YYYY-MM-DD`, `today`, `yesterday`, `tomorrow`, signed offsets such as `-1`, `+3`, `-2w`, `-1m`, and `last <weekday>` / `next <weekday>`, resolved against the local calendar day. Prefer an explicit `YYYY-MM-DD` when the user named a specific date.
- Prefer `daily append` when adding log lines, follow-ups, or structured event entries. With `--heading`, entries land at the end of that section in order, and list items stay one tight list; text may start with `-` without a `--` separator. `--dry-run` reports the resulting note as `content` without writing it, and previews a missing note from its template without creating it; `periodic append --type <type>` accepts the same flag.
- Use `daily list` when reviewing several days at once: `--from` and `--to` bound the window, an omitted end leaves it open (no dates list every daily note, oldest first), and `--week`/`--month` take the current period. `daily export-ics` without dates still covers today, and `--from` alone that one day.
- MCP `daily` list/range defaults to 20 newest-first items, omits full event objects, and returns `page.next_cursor` for the next page; set `include_events: true` only when event details are needed.
- Use `daily export-ics` only when the events need to leave the vault.
<!-- /vulcan:cli -->
<!-- vulcan:mcp -->
- For "the latest daily note", call `daily` with `operation: "latest"`: the newest existing daily note, not necessarily today. Add `include_content: false` when you only need its path.
- For today, call `daily` with `operation: "today"`; `exists: false` means there is no note for today yet, and it never falls back to the latest one.
- For a known date, call `daily` with `operation: "show"` and `date` (`YYYY-MM-DD`, `today`, `yesterday`, or an offset such as `-1`). Prefer an explicit `YYYY-MM-DD` when the user named a date.
- To review several days, call `daily` with `operation: "list"` (with `from`/`to`, or `week`/`month`) or `"range"`. Without dates the list covers every daily note and returns the newest first; with only `from` it runs from that date onward, with only `to` up to it. Lists are newest first, 20 per page, without event objects unless you pass `include_events: true`; follow `page.next_cursor`.
- To add to a day's note, use `note_append` with `periodic: "daily"` (and `date` for another day) and, for a section, `heading`. A missing note is created from the configured daily template. `dry_run: true` shows the result first.
<!-- /vulcan:mcp -->

## Guardrails

- Do not create a second note for a date that already has a tracked daily note.
- `daily calendar` and bare `daily` are an interactive picker for humans. Without a terminal they only list one month's notes; use `daily open`, `daily show`, or `daily list` instead.
- Do not use search or a vault-wide query to locate daily notes; the daily API uses the configured folder and filename/date semantics directly.
- Under scoped permissions, “latest” means the newest daily note the caller may read.
- If a daily or periodic read reports a pending ordinary-write journal, stop reading that vault and inspect it with `vulcan repair ordinary-write status`. Direct CLI and MCP daily list, show, and latest reads refuse a partially published multi-note change until recovery or explicit reconciliation.
- Keep event syntax consistent so later extraction and export remain reliable.
- If the workflow spans weeks or months, switch to the `periodic` command group instead of forcing everything through daily notes.

## Example Moves

- Open today’s note, then append a meeting summary under the right heading.
- Review the last week’s daily notes before preparing a weekly summary.
- Export structured daily-note events to ICS when a calendar handoff is needed.
