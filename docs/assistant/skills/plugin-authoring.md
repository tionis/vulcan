---
name: plugin-authoring
description: Create, inspect, and troubleshoot Vulcan JavaScript lifecycle plugins. Use when the user asks about plugins, event hooks, on_note_write, on_pre_commit, plugin permissions, plugin trust, on_source_change (calendar or contact source changes), or when to use a plugin instead of a skill command.
version: 3
tools:
  - plugin
  - trust
  - config_get
  - help
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Plugin Authoring

## When to Use This Skill

Use this skill when behavior should run because a Vulcan lifecycle event happened, not because a
human or LLM explicitly invoked a request/response command.

## Recommended Flow

- Use `vulcan plugin list` to inspect registered and discovered plugins.
- Use `vulcan plugin enable`, `set`, or `disable` to manage registrations.
- Use `vulcan plugin run <name>` to test a plugin manually.
- Keep plugin code in `.vulcan/plugins/` unless the config points elsewhere.
- Use `help js.plugins`, `help js.host`, and `help sandbox` for runtime boundaries.
- For a vault that uses the Obsidian CustomJS plugin, `vulcan plugin customjs list` shows its
  classes, `vulcan plugin customjs invoke <Class>` runs a class's `invoke()` (trusted vault,
  may write; `--dry-run` refuses writes), and `vulcan plugin customjs startup` runs the
  configured startup scripts. Shared helpers for DataviewJS belong in CustomJS classes rather than
  in plugins.

## Guardrails

- Use a skill command, not a plugin, for directly callable automation.
- Plugins require vault trust before execution.
- Blocking hooks such as pre-commit/write hooks should fail with clear, actionable messages.
- A write hook may write other notes through `vault.*`, but must not edit the note being written:
  that write then fails as stale. Guard against re-triggering itself (check `event.path`), and
  for multi-note mdbase writes read `event.changes`, since `event.path` is absent there.
- `on_source_change` runs only on the route's owner device, gets item keys (never item content;
  read the item with `vault.calendar.event(source, uid)` or `vault.contacts.get(source, uid)`, and
  create an event's note once with `vault.calendar.materialize(source, uid, recurrenceId?)` from
  `sandbox = "fs"`),
  skips baseline deltas unless the registration sets `source_change_baseline = true`, and needs a
  `permission_profile` that reads the source. It is a post hook: a thrown error shows as the
  plugin's `last_failure` in `vulcan plugin list` and is not retried.
- Prefer `host.exec(argv)` over `host.shell(command)` when host execution is genuinely needed.
- Keep permissions narrow; plugins should not run with broad shell/network access by default.

## Example Moves

- Add a pre-commit plugin that rejects malformed generated notes.
- Debug why an `on_note_write` hook did not run.
- React to a changed calendar source with `on_source_change`; check `vulcan plugin list` for its
  last failure and `calendar refresh --output json` (`fan_out.hooks`) for skipped hooks.
- Convert a manually-invoked plugin idea into a skill command when direct invocation is the better model.
