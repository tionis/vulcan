# JS Plugins

Vulcan plugins are plain JavaScript files, typically stored in `.vulcan/plugins/`, and
registered in `.vulcan/config.toml` under `[plugins.<name>]`.

Example registration:

```toml
[plugins.lint]
enabled = true
events = ["on_note_write", "on_pre_commit"]
sandbox = "strict"
permission_profile = "readonly"
```

Default file resolution:

- `plugins.lint` without an explicit `path` resolves to `.vulcan/plugins/lint.js`
- `vulcan plugin list` also discovers unregistered `*.js` files in `.vulcan/plugins/`

## When a plugin is the right tool

Plugins are not the same thing as skills or exposed skill command tools.

- A **plugin** reacts to a Vulcan lifecycle event such as note write, pre-commit, scan completion,
  or refactor.
- A **skill command tool** is a directly callable request/response function declared in `SKILL.md`
  that a human, LLM, CLI command, MCP client, or JS script invokes by name.
- A **skill** is Markdown guidance that teaches a workflow and can optionally declare commands; it is
  not an event hook.

Use a plugin when the behavior should happen because an event occurred. Use a skill command tool
when the behavior should happen because someone explicitly asked for it. Use skill Markdown when the
asset is guidance rather than code.

Examples:

- "Reject writes that do not end in a newline" is a plugin.
- "Summarize a meeting note into structured JSON" is a skill command tool.
- "Teach the agent how to do a daily review" is a skill.

See also: [automation-surfaces.md](../../guide/automation-surfaces.md)

## Entrypoints

Plugins expose global functions. Vulcan looks up handlers by name:

- `on_note_write(event, ctx)`
- `on_note_create(event, ctx)`
- `on_note_delete(event, ctx)`
- `on_pre_commit(event, ctx)`
- `on_post_commit(event, ctx)`
- `on_scan_complete(event, ctx)`
- `on_refactor(event, ctx)`
- `on_pre_publish(event, ctx)`
- `on_source_change(event, ctx)`
- `main(event, ctx)` for `vulcan plugin run <name>`

## Blocking vs post hooks

Blocking hooks:

- `on_note_write`
- `on_pre_commit`
- `on_pre_publish`

These run before the action completes. Throw an error to abort the operation. They do not hold
the vault write lock, so a hook may itself write through `vault.*`. If a hook changes a note the
operation is about to write, the operation fails as stale instead of overwriting that change. A
retried mdbase write that Vulcan replays from its idempotency record does not run the hook again.

Post hooks:

- `on_note_create`
- `on_note_delete`
- `on_post_commit`
- `on_scan_complete`
- `on_refactor`
- `on_source_change`

These run after the action succeeds. Errors are reported as warnings and do not roll back the
underlying operation, and the hook is not retried. Each plugin's last post-hook error is kept on the
device and shown by `vulcan plugin list` (`last_failure` in `--output json`).

## Event payloads

Every handler receives:

- `event`: the event payload for the current invocation
- `ctx.plugin`: metadata about the running plugin (name, path, events, sandbox, permission profile)

Current payload shapes:

- `on_note_write`: `{ kind, path, operation, existed_before, previous_content, content }`; writes
  to mdbase collection records add `plan_id` and `changes` (every planned change), and carry the
  single-note fields only when the write changes exactly one note
- `on_note_create`: `{ kind, path, content }`
- `on_note_delete`: `{ kind, path }`
- `on_pre_commit`: `{ kind, action, files }`
- `on_post_commit`: `{ kind, action, files, sha, message }`
- `on_scan_complete`: `{ kind, mode, summary, paths? }`
- `on_refactor`: `{ kind, action, paths }`
- `on_pre_publish`: `{ kind, target, profile, permissions, dry_run, notes }`, before a publication
  bound to (or run as) a permission profile plans anything; `target` is `outline` or `export`,
  `permissions` the profile it runs as, and `notes` the selected paths. It runs in dry runs too, and
  a thrown error refuses the publication as a gate violation of every selected note
- `on_source_change`: `{ kind: "source_change", source, connector, generation, baseline, added,
  changed, removed }`, each list holding `{ uid, recurrence_id? }`, after a refresh changed a
  calendar or contact source (see below)
- `main`: `{ kind: "manual", plugin }`

## Source changes

`on_source_change` runs when a refresh of a calendar or contact source (`webcal`, `caldav`,
`carddav` routes) changed its replica: from the daemon's source watcher, a refresh on read, or
`vulcan calendar refresh`. It runs only on the route's `owner_device` (or anywhere when the route
names none), right after the replica is committed, so two devices never both react to one change.

- The payload carries item keys only. Read the items with `vault.calendar.event(source, uid)` or
  `vault.contacts.get(source, uid)`, and create an event's note once with
  `vault.calendar.materialize(source, uid, recurrenceId?)` (needs `sandbox = "fs"`; a second call
  returns the existing note). See `help js.vault`.
- Only plugins whose permission profile may read the source (`sources.read`) run; others are
  skipped. A plugin without `permission_profile` reads every source.
- Baseline deltas (a first load, a full resync, a replaced replica) are not news and skip the hook
  unless the registration opts in with `source_change_baseline = true`; `event.baseline` tells them
  apart.
- A trusted scheduled run (trusted-commit execution) never runs plugin hooks, since its approved
  digest does not bind plugin scripts.

```toml
[plugins.meetings]
enabled = true
events = ["on_source_change"]
permission_profile = "calendar-reader"
source_change_baseline = false
```

## Trust and permissions

- Plugin execution requires a trusted vault: `vulcan trust add`
- `sandbox` uses the same `strict|fs|net|none` levels as `vulcan run`
- `permission_profile` reuses `[permissions.profiles.*]`
- If the CLI is already running under `--permissions <profile>`, plugins inherit that profile
  unless they request a narrower profile; broader plugin profiles are rejected

## Example

```js
function on_note_write(event) {
  if (!event.content.endsWith("\n")) {
    throw new Error(`note ${event.path} must end with a newline`);
  }
}

function main(event, ctx) {
  return { plugin: ctx.plugin.name, kind: event.kind };
}
```
