# JavaScript Sandbox and Permissions

Vulcan runs JavaScript in an embedded QuickJS runtime. A sandbox level controls which runtime
capabilities are exposed, while the active permission profile controls which resources those
capabilities may access. Trust checks provide a separate execution gate for vault-owned code such
as plugins and skill commands.

All applicable boundaries must allow an operation. Selecting a broader sandbox never widens the
active permission profile or bypasses trust.

## Sandbox levels

| Level | Read vault | Write vault | Network | Host processes | Runtime limits |
| --- | --- | --- | --- | --- | --- |
| `strict` (default) | Yes | No | No | No | Enforced |
| `fs` | Yes | Yes | No | No | Enforced |
| `net` | Yes | Yes | Yes | No | Enforced |
| `none` | Yes | Yes | Yes | Permission-gated | Disabled |

The levels are cumulative for vault and network capabilities:

- `strict` supports pure computation and read helpers backed by indexed vault data. Vault
  JavaScript that scripts load as code, CustomJS classes and `dv.view()` views (`.js` files only, plus a view's `view.css`),
  loads at every level, within the permission profile's readable paths.
- `fs` adds write APIs such as `vault.create()`, `vault.patch()`, and `vault.transaction()`.
- `net` adds `web.search()` and `web.fetch()`.
- `none` exposes the full runtime surface, including `host`, and removes the QuickJS memory,
  stack, and execution-time limits.

Use the narrowest level that satisfies the workflow. `none` is not merely another convenience
tier: code can execute local programs and is no longer protected by the normal runtime limits.

The `execute` permission covers host processes, so only `none` needs it to start. JavaScript in
`strict`, `fs`, or `net` runs under any profile, which bounds what it reads, writes, and fetches
and caps it with the profile's JavaScript limits; this is how a `writer` agent over MCP can call a
vault's sandboxed skill commands. A skill command may also run exact host commands that the
device granted it with `vulcan tool grant` (see "Host commands" in the skill command guide).

## Permissions still apply

Sandbox selection and permission profiles answer different questions:

- The sandbox decides whether an API namespace or operation can be used at all.
- The permission profile restricts readable and writable paths, network origins, process
  execution, shell execution, and other application capabilities.
- Trust decides whether vault-owned executable code may start.

For example, `--sandbox net` exposes `web.fetch()`, but the request still needs a network rule that
allows its origin. Likewise, `--sandbox fs` exposes write helpers, but the target must be writable
under the effective profile.

Inspect the active runtime permissions from JavaScript with `vulcan.permissions()`. Inspect CLI
configuration with `vulcan config show` and use `--permissions <profile>` when selecting an
explicit profile.

### Built-in profiles

| Profile | Reads | Writes | Destructive | Refactor | Git | Index | Config | Network | Host execution |
|---|---|---|---|---|---|---|---|---|---|
| `readonly` | all | none | deny | none | deny | deny | read | deny | deny |
| `researcher` | all | none | deny | none | deny | deny | read | allow | deny |
| `daily-wiki-agent` | all | all | deny | none | deny | allow | read | deny | deny |
| `writer` | all | all | allow | all | allow | allow | read | deny | deny |
| `maintainer` | all | all | allow | all | allow | allow | write | allow | deny |
| `unrestricted` | all | all | allow | all | allow | allow | write | allow | allow |

`destructive` (`"allow"` or `"deny"`, denied when unset) governs overwriting or deleting existing
content: replacing a whole note (`note set`), deleting a note, overwriting a file, abandoning a
changeset, and over MCP `config_set` and `task_reminder_remove`. It adds to `write`, which must
still allow the path. Creating, appending and patching notes need only `write`.

`browser_cookies` (`"allow"` or `"deny"`, denied when unset) governs reading cookies from a web
browser's own cookie store, which `vulcan assets localize --credentials <name>` does for a
credential profile with a `browser` source (see [asset localization](assets.md#browser-cookies)).
It is separate from `network`: a profile that may fetch the web may not read browser cookies unless
it says so, and the requests still need `network` for every host. Only `unrestricted` allows it.
A connection approval that allows `execute` covers it, because running host programs already
reaches the cookie store: connections approved before the capability existed keep working under a
profile that adds it. An approval without `execute` is voided until it is re-approved.

`sources` names the calendar and contact sources (`[integrations.routes]` with a `webcal`, `caldav`
or `carddav` connector) a profile may read or write: `sources = { read = ["team", "family"] }`,
`"all"`, or `"none"`. Only `unrestricted` allows every source; every other built-in profile, and
any profile that does not set `sources`, sees none. A remote client (an MCP remote, a REST token,
the chat bot's digest) therefore gets no calendar or contact data unless its profile names the
source. Grants issued before `sources` existed deny every source.

`admin_tools = true` lists the MCP admin tool pack: `index_scan`, `config_get`, `config_set`,
`graph_communities`, `graph_bindings`, `graph_relationships`, `link_suggestions`, `link_suggestion_resolve`, the `changeset_*` tools (and
the `changeset` argument of other tools) and the `sync_*` tools. Each still needs its own
permission (`index`, `config`, `git` and so on), but without the pack an MCP connection does not see
them, so everyday agents get a shorter tool list. Only `maintainer` and `unrestricted` have it; a
custom profile that should keep these tools sets it. The CLI is not affected.

`agent = true` grants nothing: it marks writes through the profile as an agent's. MCP commits
already name their profile in a `Vulcan-MCP-Profile` trailer, and `vulcan wb check --since <rev>`
reads it to warn when an agent raised a worldbuilding note's `canon` or added items without
`cites` (worldbuilding spec 8.4).

All but `readonly` and `unrestricted` cap JavaScript at 5 s CPU, 64 MB memory and a 256 KB stack.
`vulcan config permissions profile show <name>` prints one in full. A profile with a built-in's name
in a vault or device file changes only the fields it sets; the rest keep the built-in's values, so
give a tailored profile its own name.

### Path rules

`read`, `write` and `refactor` are each either `"all"`, `"none"`, or a table of `allow` and
`deny` lists. A path is allowed when an `allow` entry matches it and no `deny` entry does:

```toml
[permissions.profiles.worldbuilder]
read = { allow = ["folder:Worlds/**"], deny = ["tag:rating/explicit"] }
write = { allow = ["folder:Worlds/**"], deny = ["tag:rating/explicit"] }
```

- `folder:<glob>` matches paths under the glob (`folder:Worlds/**`, `folder:Journal/2026-*/**`);
  `folder:**` matches every path.
- `note:<path>` matches one file, such as `note:Inbox.md`.
- `tag:<tag>` matches notes carrying the tag or one nested under it (`tag:rating/explicit` also
  matches `rating/explicit/gore`), from frontmatter or inline `#tags`.

`"all"` and `"none"` are only keywords as the whole value. Inside a list, write `folder:**`: a bare
`all` there names a note called `all`.

Tag rules apply everywhere a profile is checked: listings, search and queries, and direct reads,
writes and refactors of a path. Direct checks read the note's tags from the file as it is now, not
from the index, so an unscanned or stale index never lifts a tag deny. A new note has no tags until
it is written, so a tag deny does not stop creating one in an allowed folder.

A profile that may write anywhere also reads the mdbase control files (`mdbase.yaml`, its lock
file, and the types, contracts and schemas they name) whatever its read rules say, because Vulcan
must know which schema a write has to satisfy. That reading serves validation only: the profile
still cannot `note get` or list those files unless its read rules allow them, though a validation
error can quote a schema rule. A read-only profile gets no such exception.

### Whose profile it is

A profile you select on this device is your limit, so it must be one this device defines: a
built-in (below), a profile in this device's `daemon.toml` (see `vulcan help device-config`), or one
in the vault's `.vulcan/config.local.toml`. Neither file is synced. That covers `--permissions`, a registered
vault's `--permissions-profile`, an MCP remote's ceiling, and the scheduled-job ceiling. Anyone who
can push to the vault can edit its shared `config.toml`, so a profile defined only there is
refused, and so is a shared definition that widens this device's (local fields win; widening one
the local definition leaves unset refuses the profile). A shared edit may still narrow it.

To use a profile the vault defines, review it and accept it for this device:

```bash
vulcan config permissions profile pin agent --dry-run   # shows the definition it would copy
vulcan config permissions profile pin agent
```

Pinning copies the shared definition into `config.local.toml`; `--target device` copies it into
the device-wide `[permissions]` of `daemon.toml` instead, where every vault on the device can use it.
A vault can therefore suggest a profile in its shared config and leave the decision to each device. Profiles a vault definition names
for its own use, such as a scheduled job's `authority` or a plugin's profile, still come from the
shared config, within your limit.

## Host execution

Host process APIs are deliberately more restrictive:

- `host.exec(argv, opts?)` requires `--sandbox none` and explicit `execute` permission.
- `host.shell(command, opts?)` requires `--sandbox none` plus explicit `execute` and `shell`
  permission.

Prefer `host.exec()` because its argument vector avoids shell parsing. Use `host.shell()` only when
shell syntax is essential. Both APIs return bounded process reports, but the surrounding `none`
sandbox does not enforce the usual QuickJS runtime limits.

Projected skill command tools may declare only `strict`, `fs`, or `net`; `sandbox = none` is
invalid for that surface. Prefer built-in APIs or compose another permissioned tool instead of
giving an exposed skill command unrestricted runtime access.

## Resource limits

For `strict`, `fs`, and `net`, QuickJS enforces configured memory, stack, and execution-time
limits. The defaults live in `.vulcan/config.toml`:

```toml
[js_runtime]
memory_limit_mb = 2048
stack_limit_kb = 1024
default_timeout_seconds = 120
default_sandbox = "strict"
scripts_folder = ".vulcan/scripts"
```

`vulcan run --timeout <duration>` may set a per-run timeout. Selecting `none` disables the runtime
memory, stack, and execution-time limits rather than granting an infinite safe budget.

`eval` and `new Function` are available, as in Obsidian: they run code with the same tier and
permissions as the script that calls them, so removing them would not contain anything. Isolation
comes from the tier and permission profile, and nothing makes untrusted `none` code safe.

## Runtime surfaces

The sandbox model is shared by:

- `vulcan run` scripts and the interactive REPL
- DataviewJS evaluation
- Templater-compatible JavaScript
- JavaScript plugins and lifecycle hooks
- skill command scripts, subject to their stricter declaration rules

Rendering a note (`browse` previews, `render`, `note get --evaluate` or `--mode html`, and MCP
`note_get`) runs `dataviewjs` blocks read-only: even under `fs` or higher, filesystem writes,
refactors, and host or shell execution fail with an error shown in place of the block. Network
reads still follow the sandbox tier. Use `vulcan dataview eval` to run a block with its full
authority.

These surfaces may inherit sandbox, permission, and trust settings from their command or
configuration. Do not assume that a script which works under an interactive `vulcan run` invocation
has the same authority when projected as a tool.

JavaScript support is always compiled in. The JS web APIs also need the default `web` feature;
builds created with `--no-default-features` report them as unavailable.

## Recommended escalation path

Start with `strict`, then move only as far as required:

```bash
vulcan run --sandbox strict inspect.js
vulcan run --sandbox fs update-summary.js
vulcan run --sandbox net import-release-notes.js
vulcan run --sandbox none local-process.js --permissions trusted-local
```

Before escalating, prefer a dedicated Vulcan command or namespace over generic network or process
access. Keep write operations transactional, restrict allowed paths and origins in the profile, and
avoid running vault-owned code until the vault is trusted.

See also `vulcan help scripting`, `vulcan help js.contract`, `vulcan help js.host`, and
`vulcan help permissions`.
