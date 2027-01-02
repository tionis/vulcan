# config

Inspect and import effective Vulcan configuration

Notes:
  `config show` merges built-in defaults with `.vulcan/config.toml` and `.vulcan/config.local.toml` when present.
  A key Vulcan does not know (one a newer Vulcan wrote, or a misspelling) is ignored and reported by `vulcan doctor`; the rest of the file still applies. Permission profiles stay strict: an unknown key there rejects the file. A known key with a value of another type (a table where an older Vulcan expects a list) is an error that stops the file from loading, so a vault synced to devices on older versions should only use new keys, not new forms of old ones (for example `[hub.role_descriptions]` rather than `[hub.roles.<role>]` tables).
  `config list` is derived from the schema registry used by config mutation commands and the settings TUI.
  `config edit` requires an interactive terminal, is schema-driven, and can edit shared or local overrides before saving.
  Templater creation-rule rows have structured editors; folder fields suggest vault directories and still accept manual paths.
  `config set` and `config unset` accept `--target <shared|local|device>`; `device` writes this device's `daemon.toml`. Quote strings when the shell would otherwise strip them.
  Use `config alias ...`, `config permissions profile ...`, `plugin set`, and `export profile ...` when a dedicated command is available.
  Import commands preserve unrelated config sections and overwrite the mapped target keys.
  Import flags: --preview/--dry-run, --apply, --target <shared|local>, --no-commit
  Use `config import --all` to apply every detected importer in registry order.
  Use `config import --list` to inspect detectable sources without writing.
  TaskNotes import migrates recognized generated mdbase 0.2 assets to 0.3 and disables the
  legacy generator so it cannot overwrite the migrated type; always preview this control-file change.
  When git auto-commit is enabled for mutations, config edits, config CRUD, plugin config changes, and config imports participate like other mutating commands.

Examples:
  vulcan config show
  vulcan config list web
  vulcan config show periodic.daily
  vulcan config get periodic.daily.template
  vulcan config edit
  vulcan config set periodic.daily.template "Templates/Daily"
  vulcan config set web.search.backend brave --target local
  vulcan config unset web.search.backend --target local
  vulcan config alias set ship "query --where 'status = shipped'"
  vulcan config permissions profile create agent --clone readonly
  vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'
  vulcan config import core --preview
  vulcan config import core --apply
  vulcan config import dataview
  vulcan config import kanban
  vulcan config import --all --preview
  vulcan config import --list
  vulcan config import periodic-notes
  vulcan config import quickadd
  vulcan config import tasknotes --preview
  vulcan config import tasks --preview
  vulcan config import templater --target local
  vulcan --output json config get web.search.backend
  vulcan --output json config list plugins
  vulcan --output json config show web.search
  vulcan --output json config import tasks

## Subcommands

    show             Show the effective merged Vulcan config
    list             List supported config keys from the schema registry
    get              Read a single effective config value
    edit             Open the interactive settings editor
    set              Write a single config value with schema validation
    unset            Remove one config override and prune empty tables
    alias            Manage command aliases under [aliases]
      list             List effective command aliases
      set              Create or update one command alias
      delete           Delete one command alias override
    permissions      Manage config-backed permission profiles
      profile          Run or manage named permission profiles
        list             List effective permission profiles
        show             Show one effective permission profile
        create           Create one permission profile
        set              Set one permission profile field
        pin              Accept the vault's synced definition of a permission profile for this device
        move             Move a local permission profile into this device's daemon.toml
        delete           Delete one permission profile override
    local            Manage the vault's device-local config.local.toml
      move             Move config.local.toml into this vault's entry in daemon.toml
    import           Import compatible Obsidian plugin settings
      core             Import Obsidian core settings
      customjs         Import Obsidian CustomJS plugin settings
      dataview         Import Obsidian Dataview plugin settings
      folder-notes     Import Obsidian Folder Notes plugin settings
      templater        Import Obsidian Templater plugin settings
      quickadd         Import Obsidian QuickAdd plugin settings
      kanban           Import Obsidian Kanban plugin settings
      metabind         Import Obsidian Meta Bind plugin settings
      numerals         Import Obsidian Numerals plugin settings
      periodic-notes   Import Obsidian Daily Notes and Periodic Notes settings
      tasknotes        Import Obsidian TaskNotes plugin settings
      tasks            Import Obsidian Tasks plugin settings
      vcf-contacts     Import Obsidian VCF Contacts plugin settings into contacts
      waypoint         Import Obsidian Waypoint plugin settings into generated navigation
      auto-link-title  Import Obsidian Auto Link Title plugin settings into link-title enrichment
      local-images-plus Import Obsidian Local Images Plus plugin settings into asset localization
      languagetool     Import Obsidian LanguageTool plugin settings into language diagnostics
      wikilink-types   Import Obsidian Wikilink Types plugin settings into the relationship registry
      wayback-archiver Import Obsidian Wayback Archiver plugin settings into web archive profiles

## Generated Config Reference

### Device-global named MCP configuration

Named remote MCP definitions are intentionally outside the vault config described below. Manage
them with `vulcan mcp remote init/list/show/set/run/remove`; Vulcan stores them alongside daemon
configuration in the user config directory. Each definition contains a stable instance ID, a
listener bind, exact public HTTPS resource URL, IndieAuth identity, and one or more registered wiki
references with per-vault permission ceiling/default profile names; the profile a connection
is granted alone decides which tools it sees. A
multi-vault consent selects exactly one wiki for each grant. `remote set --add-wiki <id>` adds a
registered wiki, `--wiki <id>` selects one for policy edits, and `--remove-wiki <id>` revokes that
wiki's grants before removal. Stop the instance before changing its definition. The definition
contains no token secret and is not copied when the vault is synchronized.

Connection grants and refresh-token-family records live in the user state directory outside the
rebuildable cache. Per-remote OAuth signing/client material is also device-local and owner-only.
Use `vulcan mcp connections list/show/revoke`, not manual JSON edits, to manage that state. Vault
permission profiles remain normal shared/local `.vulcan` configuration and are revalidated against
both the approved snapshot and current remote ceiling on every authenticated request.

The direct `--public-url` and `--oauth-*` flags of `vulcan mcp` were removed and are refused. To
move such a setup, register its vault, translate its `--permissions` value into the remote
ceiling/default, initialize the remote with the old exact `--public-url` and IndieAuth identity,
then run `vulcan mcp remote run <name>`.

For resident remotes, `vulcan daemon start --detach` loads all named definitions at
startup and supervises them under `listener.mcp-remotes`; restart the daemon after a remote
definition changes. A foreground `remote run` and the resident daemon cannot own the same remote
simultaneously. Both foreground and resident hosts support multiple vaults per remote; each grant selects one vault.

Issuer keys and confidential client secrets use device-local SecretStore references with protected-file custody. For legacy named remotes, stop the listener and preview `vulcan mcp remote migrate-credentials <name> --dry-run` before applying. See `vulcan help mcp-remotes` for setup, consent, credential recovery, and indeterminate write handling.

### Device-global sync notifications

Sync notices are device settings, kept under `[notifications]` in this device's `daemon.toml`
(also through declarative device configuration, `vulcan daemon plan|apply`). Set them with
`vulcan daemon config set-notifications`; restart the daemon afterwards, and see the policy in
effect with `vulcan daemon alert-status`. See `docs/guide/git-sync.md` for what each notice says.

| Key | Default | Meaning |
|---|---|---|
| `desktop` | `false` | Native desktop notifications (`--desktop`). |
| `transient_minutes` | `15` | How long a sync problem that fixes itself (files changing during capture, a lost push race, retried failures) must last, over at least two failing cycles, before it notifies; 1–1440 (`--transient-minutes`). Problems that need someone notify at once. |
| `reminders` | `true` | Remind once a day of a notified problem still open (`--reminders`). |
| `network_mode` | `"duration"` | When network problems notify: `duration`, `count`, `immediate`, or `ignore` (`--network-mode`). |
| `network_failure_count` | `3` | Failed jobs before a network notice under `count`; 2–100 (`--network-count`). |
| `network_failure_minutes` | `15` | Minutes of network failure before a notice under `duration`; 1–1440 (`--network-minutes`). |

`[notifications.email]` is the SMTP account this device sends notifications for people with
(the vault's `[notifications]` says who receives which kinds; `vulcan help notifications`).
Edit it by hand and restart the daemon; its `reminders` key above is the sync-notice reminder
flag and unrelated to the `reminder` notification kind.

| Key | Default | Meaning |
|---|---|---|
| `host` | none | The SMTP submission server. |
| `port` | `465` | 465 for implicit TLS; 587 uses STARTTLS. |
| `security` | by port | `tls`, `starttls`, or `none` (loopback hosts only). |
| `username`, `username_env` | none | The login name, or the environment variable holding it. |
| `password_env` | none | The environment variable holding the password (`daemon.env`); never the password. |
| `from` | none | The `From` address, such as `Vulcan <vulcan@notify.example.org>`. |
| `timeout_seconds` | `30` | How long one SMTP exchange may take. |

`[notifications.home_assistant]` is the Home Assistant this device pushes notifications
through (companion-app push with buttons) and hears button presses from over its websocket
API. Edit it by hand and restart the daemon.

| Key | Default | Meaning |
|---|---|---|
| `url` | none | Home Assistant's base URL; `https`, or `http` for a loopback host only. |
| `token_env` | `"VULCAN_HA_TOKEN"` | The environment variable holding an admin long-lived access token (`daemon.env`); never the token. Only admins may subscribe to button presses. |
| `allow_permission` | `false` | Offer Allow on permission asks, pressable only on an unlocked phone; off, they carry Deny and Open, and an Allow sent earlier no longer counts. |
| `timeout_seconds` | `30` | How long one call to Home Assistant may take. |

The ingress for other services (`POST <endpoint>/notify/<vault>` on the MCP listener) needs no
configuration key: each sender has a `notify` API token, made with `vulcan vault token create
<vault> --notify --person <name> --label <source>`, which holds its person, `--may-alert` and
`--per-hour` (30 by default). The person routes the `external` kind like any other.

`[notifications.forward]` sends this device's sync notices and heartbeats to a collector, a
vault another device's daemon serves, whose `[notifications]` decide where they go
(`docs/guide/notifications.md`). The collector makes the device token with `vulcan vault
token create <vault> --forward --device <name> --person <name> [--may-alert]`. Edit the
section by hand (or through `vulcan daemon apply`), restart the daemon, and check it with
`vulcan notify forward test`.

| Key | Default | Meaning |
|---|---|---|
| `endpoint` | none | The collector's public MCP (ingress) URL; requests go to `<endpoint>/notify/<vault>`. `https`, or `http` for a loopback host only. |
| `vault` | none | The collector vault the device token belongs to. |
| `token_env` | none | The environment variable holding the device token (`daemon.env`); never the token. |
| `heartbeat_minutes` | `15` | Minutes between heartbeats, 1–1440; `0` turns them off. |

Derived from Vulcan's config descriptor registry. `config set`, `config unset`, `config list`, the settings TUI, and this help surface share the same supported key metadata.

Precedence: `.vulcan/config.local.toml` > `.vulcan/config.toml` > `.obsidian/*` imports > built-in defaults.

Prefer dedicated commands when available: `config alias ...`, `config permissions profile ...`, `plugin set ...`, and `export profile ...`.

Manual editing is still supported. Use `.vulcan/config.toml` for shared defaults you want to sync, and `.vulcan/config.local.toml` for machine-local overrides such as developer-specific paths, API env-var names, or temporary experiments.

### Managed-directory profile

The `knowledge` or `files-only` profile belongs to the device-local daemon registration, not the vault configuration documented below. Set it with `vulcan vault add <id> <path> --profile files-only`, `vulcan vault clone <remote> <path> --profile files-only`, or `vulcan vault set <id> --profile files-only`; omit the option or choose `knowledge` to retain the established knowledge-vault behavior. `vulcan vault add <id> <path> --no-sync` registers a local directory without enabling Git sync. The CLI spelling `files-only` is stored as `files_only` in the device registry's TOML/JSON. Files-only status and mutation JSON includes versioned `capabilities`; the object is omitted for knowledge registrations to preserve existing JSON shapes. `materialization = full` is the only supported device-local materialization policy, independent of either content profile; selective materialization remains a later sync feature. `vulcan sync doctor [<wiki>]` uses a registered profile, or `--profile files-only` for a direct path. See the [Git sync guide](../guide/git-sync.md#managed-directory-profiles) for current boundaries.

Typical TOML blocks:

```toml
[aliases]
ship = "query --where 'status = shipped'"

[permissions.profiles.agent]
read = "all"
network = { allow = true, domains = ["docs.example.com"] }

[plugins.lint]
enabled = true
path = ".vulcan/plugins/lint.js"
events = ["on_note_write", "on_pre_commit"]
sandbox = "strict"
permission_profile = "agent"

[web.search]
backend = "brave"
api_key_env = "BRAVE_API_KEY"
```

### General

Top-level vault configuration not covered by a more specific section.

- `assistant.prompts_folder` — type: `string`; target: `shared|local|device`; default: `AI/Prompts`
  Edit `assistant.prompts_folder` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set assistant.prompts_folder <value>`
- `assistant.skills_folder` — type: `string`; target: `shared|local|device`; default: `.agents/skills`
  Edit `assistant.skills_folder` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set assistant.skills_folder <value>`
- `chunking.overlap` — type: `integer`; target: `shared|local|device`; default: `0`
  Edit `chunking.overlap` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set chunking.overlap <value>`
- `chunking.strategy` — type: `string`; target: `shared|local|device`; default: `heading`
  Edit `chunking.strategy` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set chunking.strategy <value>`
- `chunking.target_size` — type: `integer`; target: `shared|local|device`; default: `4000`
  Edit `chunking.target_size` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set chunking.target_size <value>`
- `embedding.api_key_env` — type: `string`; target: `shared|local|device`; unset by default; example: `OPENAI_API_KEY`
  Edit `embedding.api_key_env` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.api_key_env <value>`
- `embedding.base_url` — type: `string`; target: `shared|local|device`; unset by default; example: `http://localhost:11434/v1`
  Edit `embedding.base_url` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.base_url <value>`
- `embedding.cache_key` — type: `string`; target: `shared|local|device`; unset by default; example: `openai-compatible:text-embedding-3-small`
  Edit `embedding.cache_key` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.cache_key <value>`
- `embedding.max_batch_size` — type: `integer`; target: `shared|local|device`; unset by default; example: `32`
  Edit `embedding.max_batch_size` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.max_batch_size <value>`
- `embedding.max_concurrency` — type: `integer`; target: `shared|local|device`; unset by default; example: `4`
  Edit `embedding.max_concurrency` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.max_concurrency <value>`
- `embedding.max_input_tokens` — type: `integer`; target: `shared|local|device`; unset by default; example: `8192`
  Edit `embedding.max_input_tokens` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.max_input_tokens <value>`
- `embedding.model` — type: `string`; target: `shared|local|device`; unset by default; example: `text-embedding-3-small`
  Edit `embedding.model` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.model <value>`
- `embedding.normalized` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Edit `embedding.normalized` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.normalized <value>`
- `embedding.provider` — type: `string`; target: `shared|local|device`; unset by default; example: `openai-compatible`
  Edit `embedding.provider` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set embedding.provider <value>`
- `extraction.args` — type: `array`; target: `shared|local|device`; unset by default; example: `[5 items]`
  Edit `extraction.args` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set extraction.args <value>`
- `extraction.cache_key` — type: `string`; target: `shared|local|device`; unset by default; example: `pdftotext-24.02`
  Edit `extraction.cache_key` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set extraction.cache_key <value>`
- `extraction.command` — type: `string`; target: `shared|local|device`; unset by default; example: `sh`
  Edit `extraction.command` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set extraction.command <value>`
- `extraction.extensions` — type: `array`; target: `shared|local|device`; unset by default; example: `[5 items]`
  Edit `extraction.extensions` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set extraction.extensions <value>`
- `extraction.max_output_bytes` — type: `integer`; target: `shared|local|device`; unset by default; example: `262144`
  Edit `extraction.max_output_bytes` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set extraction.max_output_bytes <value>`
- `extraction.timeout_seconds` — type: `integer`; target: `shared|local|device`; unset by default; example: `30`
  Edit `extraction.timeout_seconds` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set extraction.timeout_seconds <value>`
- `git.auto_commit` — type: `boolean`; target: `shared|local|device`; default: `false`
  Edit `git.auto_commit` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set git.auto_commit <value>`
- `git.batch_interval_seconds` — type: `integer`; target: `shared|local|device`; default: `300`
  Edit `git.batch_interval_seconds` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set git.batch_interval_seconds <value>`
- `git.batch_messages` — type: `string`; target: `shared|local|device`; default: `template`
  Edit `git.batch_messages` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set git.batch_messages <value>`
- `git.branch` — type: `string`; target: `shared|local|device`; unset by default; example: `main`
  The branch automatic commits and Git sync act on. Unset (the default) means whichever branch is checked out. When set, auto-commit and sync wait, with a reason in their status, while `HEAD` is detached, another branch is checked out, or the branch does not exist; Vulcan never switches branches itself. `vulcan git commit` is not affected; `vulcan git snapshot` tags this branch's tip.
  Example: `vulcan config set git.branch <value>`
- `git.exclude` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Edit `git.exclude` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set git.exclude <value>`
- `git.message` — type: `string`; target: `shared|local|device`; default: `vulcan {action}: {files}`
  The auto-commit message template. `{action}` is what wrote (`batch` for batched commits), `{files}` names up to five changed files, `{count}` counts them, `{profile}` is the permission profile the write ran under (`unrestricted` when none was selected), and `{grant}` is the name of the MCP grant it came through (`local` for the CLI, editors, scripts, and other writes without one). A batched commit takes the paths of one set of writers, so `{profile}` and `{grant}` name exactly who wrote it; a file several writers changed lists them all, joined by `, `. Commit messages reach everyone who can read the vault's history (Git access, clones, sync remotes), so use `{grant}` only where those readers may know the grant names.
  Example: `vulcan config set git.message <value>`
- `git.scope` — type: `string`; target: `shared|local|device`; default: `vulcan-only`
  Edit `git.scope` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set git.scope <value>`
- `git.strategy` — type: `string`; target: `shared|local|device`; default: `per-write`
  Edit `git.strategy` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set git.strategy <value>`
- `git.trigger` — type: `string`; target: `shared|local|device`; default: `mutation`
  Edit `git.trigger` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set git.trigger <value>`
- `hub.enabled` — type: `boolean`; target: `shared|local|device`; default: `false`
  Make this vault's MCP server an agent hub: agents and people post to topics, threads, grants, humans and roles, read an inbox, subscribe to topics, threads, senders or vault paths, and attach files (`inbox`, `post`, `thread`, `subscribe`, `upload`). Posts are also pushed over SSE, the Claude Code channel, the web UI, Telegram and webhooks. Topics, kinds, humans and roles are declared under `[hub]`; see `vulcan help agent-hub`.
  Example: `vulcan config set hub.enabled <value>`
- `hub.limits.agent_only_streak` — type: `integer`; target: `shared|local|device`; default: `8`
  Consecutive agent posts after which a thread stops triggering pushes (webhooks, live events) until a person posts.
  Example: `vulcan config set hub.limits.agent_only_streak <value>`
- `hub.limits.human_posts_per_hour` — type: `integer`; target: `shared|local|device`; default: `12`
  Posts each grant may make per hour that reach a person, directly or through a role.
  Example: `vulcan config set hub.limits.human_posts_per_hour <value>`
- `hub.limits.meta_per_hour` — type: `integer`; target: `shared|local|device`; default: `30`
  Thread metadata changes (project, type, title, archive, pin) each grant may make per hour, 1 to 1000. People are not limited.
  Example: `vulcan config set hub.limits.meta_per_hour <value>`
- `hub.limits.min_timer_delay_minutes` — type: `integer`; target: `shared|local|device`; default: `5`
  The shortest delay of a timer, in minutes (1 to 1440), so a self-waking agent cannot loop fast.
  Example: `vulcan config set hub.limits.min_timer_delay_minutes <value>`
- `hub.limits.open_asks` — type: `integer`; target: `shared|local|device`; default: `5`
  Asks one asker may have open (not yet settled) with one addressee, 1 to 100. A shared grant, such as one token for several agents, is one asker.
  Example: `vulcan config set hub.limits.open_asks <value>`
- `hub.limits.pending_timers` — type: `integer`; target: `shared|local|device`; default: `5`
  Timers (delayed posts to oneself) one grant may have waiting, 1 to 100.
  Example: `vulcan config set hub.limits.pending_timers <value>`
- `hub.limits.posts_per_hour` — type: `integer`; target: `shared|local|device`; default: `120`
  Posts each grant may make per hour.
  Example: `vulcan config set hub.limits.posts_per_hour <value>`
- `hub.limits.urgent_per_hour` — type: `integer`; target: `shared|local|device`; default: `2`
  Urgent posts each grant allowed to send them may make per hour.
  Example: `vulcan config set hub.limits.urgent_per_hour <value>`
- `hub.limits.wait_seconds` — type: `integer`; target: `shared|local|device`; default: `60`
  The longest an MCP `wait` call blocks before it returns "nothing new", in seconds (1 to 300); a longer `timeout` is cut to it.
  Example: `vulcan config set hub.limits.wait_seconds <value>`
- `hub.open_reading` — type: `boolean`; target: `shared|local|device`; default: `false`
  Let every grant read every direct thread, read-only, as operators do (posting, answering, subscribing and the inbox stay as they were), and show permission asks whole (scope, answer and reasons) to everyone who reads their thread; only the addressee still answers. For a hub whose agents are all the operator's own; leave it off where other people's agents connect.
  Example: `vulcan config set hub.open_reading <value>`
- `hub.reminders.catch_up_window` — type: `string`; target: `shared|local|device`; default: `24h`
  Missed reminders for agents older than this are not posted.
  Example: `vulcan config set hub.reminders.catch_up_window <value>`
- `hub.reminders.enabled` — type: `boolean`; target: `shared|local|device`; default: `false`
  Post due reminders of tasks for agents to the hub (the daemon's delivery worker, every 30 seconds).
  Example: `vulcan config set hub.reminders.enabled <value>`
- `hub.reminders.field` — type: `string`; target: `shared|local|device`; default: `owner`
  The task property that names whom a task is for, such as `owner` (frontmatter or an inline field).
  Example: `vulcan config set hub.reminders.field <value>`
- `hub.store.backend` — type: `string`; target: `local|device`; default: `local`
  Where this device keeps the hub's records: `local` (an append-only log in the vault's device-local state) or `picomq` (a PicoMQ stream, shared by every device that points at it). Device-local only.
  Example: `vulcan config set hub.store.backend <value>`
- `hub.webhooks.allowed_hosts` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Hosts agents may register doorbell webhooks on (`host` or `*.<domain>`); empty refuses every registration. A host allowed only through a wildcard must resolve to a public address.
  Example: `vulcan config set hub.webhooks.allowed_hosts <value>`
- `inbox.format` — type: `string`; target: `shared|local|device`; default: `- {text}`
  Edit `inbox.format` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set inbox.format <value>`
- `inbox.heading` — type: `string`; target: `shared|local|device`; unset by default; example: `## Inbox`
  Edit `inbox.heading` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set inbox.heading <value>`
- `inbox.path` — type: `string`; target: `shared|local|device`; default: `Inbox.md`
  Edit `inbox.path` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set inbox.path <value>`
- `inbox.timestamp` — type: `boolean`; target: `shared|local|device`; default: `true`
  Edit `inbox.timestamp` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set inbox.timestamp <value>`
- `quickadd.capture_choices` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Edit `quickadd.capture_choices` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set quickadd.capture_choices <value>`
- `quickadd.global_variables` — type: `object`; target: `shared|local|device`; unset by default; example: `{2 keys}`
  Edit `quickadd.global_variables` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set quickadd.global_variables <value>`
- `quickadd.template_choices` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Edit `quickadd.template_choices` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set quickadd.template_choices <value>`
- `quickadd.template_folder` — type: `string`; target: `shared|local|device`; unset by default; example: `QuickAdd/Templates`
  Edit `quickadd.template_folder` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set quickadd.template_folder <value>`
- `scan.browse_mode` — type: `enum`; target: `shared|local|device`; default: `background`; values: `off`, `blocking`, `background`
  Edit `scan.browse_mode` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set scan.browse_mode <value>`
- `scan.default_mode` — type: `enum`; target: `shared|local|device`; default: `blocking`; values: `off`, `blocking`, `background`
  Edit `scan.default_mode` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set scan.default_mode <value>`

### Links

Link formatting, resolution rules, attachment paths, and Markdown compatibility.

- `attachment_folder` — type: `string`; target: `shared|local|device`; default: `.`
  Override the preferred folder for new attachments.
  Example: `vulcan config set attachment_folder <value>`
- `link_resolution` — type: `string`; target: `shared|local|device`; default: `shortest`
  Choose whether path-qualified links are interpreted relative to the current file or the vault root; unmatched links still resolve by note name and alias.
  Example: `vulcan config set link_resolution <value>`
- `link_style` — type: `string`; target: `shared|local|device`; default: `wikilink`
  Select wikilink or Markdown link formatting for generated links.
  Example: `vulcan config set link_style <value>`
- `strict_line_breaks` — type: `boolean`; target: `shared|local|device`; default: `false`
  Mirror Obsidian's strict line break behavior when rendering Markdown.
  Example: `vulcan config set strict_line_breaks <value>`

### Properties

Typed frontmatter and property parsing overrides.

- `property_types.<name>` — type: `string`; target: `shared|local|device`
  Explicit type overrides for frontmatter properties discovered in the vault.
  Example: `vulcan config set property_types.<name> <value>`

### Templates

Template folders, triggers, and Templater-compatible defaults.

- `templates.auto_jump_to_cursor` — type: `boolean`; target: `shared|local|device`; default: `false`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.auto_jump_to_cursor <value>`
- `templates.command_timeout` — type: `integer`; target: `shared|local|device`; default: `5`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.command_timeout <value>`
- `templates.date_format` — type: `string`; target: `shared|local|device`; default: `YYYY-MM-DD`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.date_format <value>`
- `templates.enable_file_templates` — type: `boolean`; target: `shared|local|device`; default: `false`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.enable_file_templates <value>`
- `templates.enable_folder_templates` — type: `boolean`; target: `shared|local|device`; default: `true`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.enable_folder_templates <value>`
- `templates.enable_system_commands` — type: `boolean`; target: `shared|local|device`; default: `false`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.enable_system_commands <value>`
- `templates.enabled_templates_hotkeys` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.enabled_templates_hotkeys <value>`
- `templates.file_templates` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.file_templates <value>`
- `templates.folder_templates` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.folder_templates <value>`
- `templates.ignore_folders_on_creation` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.ignore_folders_on_creation <value>`
- `templates.intellisense_render` — type: `integer`; target: `shared|local|device`; default: `1`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.intellisense_render <value>`
- `templates.obsidian_folder` — type: `string`; target: `shared|local|device`; unset by default; example: `Shared Templates`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.obsidian_folder <value>`
- `templates.shell_path` — type: `string`; target: `shared|local|device`; unset by default; example: `/bin/bash`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.shell_path <value>`
- `templates.startup_templates` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.startup_templates <value>`
- `templates.syntax_highlighting` — type: `boolean`; target: `shared|local|device`; default: `true`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.syntax_highlighting <value>`
- `templates.syntax_highlighting_mobile` — type: `boolean`; target: `shared|local|device`; default: `false`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.syntax_highlighting_mobile <value>`
- `templates.templater_folder` — type: `string`; target: `shared|local|device`; unset by default; example: `Templates`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.templater_folder <value>`
- `templates.templates_pairs` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.templates_pairs <value>`
- `templates.time_format` — type: `string`; target: `shared|local|device`; default: `HH:mm`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.time_format <value>`
- `templates.trigger_on_file_creation` — type: `boolean`; target: `shared|local|device`; default: `false`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.trigger_on_file_creation <value>`
- `templates.trigger_on_file_creation_mode` — type: `enum`; target: `shared|local|device`; unset by default; example: `none`; values: `none`, `folder`, `regex`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.trigger_on_file_creation_mode <value>`
- `templates.user_scripts_folder` — type: `string`; target: `shared|local|device`; unset by default; example: `Scripts`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.user_scripts_folder <value>`
- `templates.web_allowlist` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Template discovery, file triggers, folder mappings, and shell integration.
  Example: `vulcan config set templates.web_allowlist <value>`

### Periodic Notes

Daily, weekly, monthly, quarterly, and yearly note generation settings.

- `periodic.daily.enabled` — type: `boolean`; target: `shared|local|device`; default: `true`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.enabled <value>`
- `periodic.daily.folder` — type: `string`; target: `shared|local|device`; default: `Journal/Daily`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.folder <value>`
- `periodic.daily.format` — type: `string`; target: `shared|local|device`; default: `YYYY-MM-DD`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.format <value>`
- `periodic.daily.interval` — type: `integer`; target: `shared|local|device`; default: `1`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.interval <value>`
- `periodic.daily.schedule_heading` — type: `string`; target: `shared|local|device`; unset by default; example: `Schedule`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.schedule_heading <value>`
- `periodic.daily.start_of_week` — type: `string`; target: `shared|local|device`; default: `monday`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.start_of_week <value>`
- `periodic.daily.template` — type: `string`; target: `shared|local|device`; default: `daily`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.template <value>`
- `periodic.daily.unit` — type: `string`; target: `shared|local|device`; default: `days`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.daily.unit <value>`
- `periodic.monthly.enabled` — type: `boolean`; target: `shared|local|device`; default: `true`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.monthly.enabled <value>`
- `periodic.monthly.folder` — type: `string`; target: `shared|local|device`; default: `Journal/Monthly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.monthly.folder <value>`
- `periodic.monthly.format` — type: `string`; target: `shared|local|device`; default: `YYYY-MM`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.monthly.format <value>`
- `periodic.monthly.interval` — type: `integer`; target: `shared|local|device`; default: `1`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.monthly.interval <value>`
- `periodic.monthly.start_of_week` — type: `string`; target: `shared|local|device`; default: `monday`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.monthly.start_of_week <value>`
- `periodic.monthly.template` — type: `string`; target: `shared|local|device`; default: `monthly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.monthly.template <value>`
- `periodic.monthly.unit` — type: `string`; target: `shared|local|device`; default: `months`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.monthly.unit <value>`
- `periodic.quarterly.enabled` — type: `boolean`; target: `shared|local|device`; default: `false`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.quarterly.enabled <value>`
- `periodic.quarterly.folder` — type: `string`; target: `shared|local|device`; default: `Journal/Quarterly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.quarterly.folder <value>`
- `periodic.quarterly.format` — type: `string`; target: `shared|local|device`; default: `YYYY-[Q]Q`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.quarterly.format <value>`
- `periodic.quarterly.interval` — type: `integer`; target: `shared|local|device`; default: `1`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.quarterly.interval <value>`
- `periodic.quarterly.start_of_week` — type: `string`; target: `shared|local|device`; default: `monday`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.quarterly.start_of_week <value>`
- `periodic.quarterly.template` — type: `string`; target: `shared|local|device`; default: `quarterly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.quarterly.template <value>`
- `periodic.quarterly.unit` — type: `string`; target: `shared|local|device`; default: `quarters`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.quarterly.unit <value>`
- `periodic.sprint.anchor_date` — type: `string`; target: `shared|local|device`; unset by default; example: `2026-01-05`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.sprint.anchor_date <value>`
- `periodic.sprint.enabled` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.sprint.enabled <value>`
- `periodic.sprint.folder` — type: `string`; target: `shared|local|device`; unset by default; example: `Journal/Sprints`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.sprint.folder <value>`
- `periodic.sprint.format` — type: `string`; target: `shared|local|device`; unset by default; example: `YYYY-[Sprint]-MM-DD`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.sprint.format <value>`
- `periodic.sprint.interval` — type: `integer`; target: `shared|local|device`; unset by default; example: `2`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.sprint.interval <value>`
- `periodic.sprint.template` — type: `string`; target: `shared|local|device`; unset by default; example: `sprint`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.sprint.template <value>`
- `periodic.sprint.unit` — type: `string`; target: `shared|local|device`; unset by default; example: `weeks`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.sprint.unit <value>`
- `periodic.weekly.enabled` — type: `boolean`; target: `shared|local|device`; default: `true`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.weekly.enabled <value>`
- `periodic.weekly.folder` — type: `string`; target: `shared|local|device`; default: `Journal/Weekly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.weekly.folder <value>`
- `periodic.weekly.format` — type: `string`; target: `shared|local|device`; default: `YYYY-[W]ww`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.weekly.format <value>`
- `periodic.weekly.interval` — type: `integer`; target: `shared|local|device`; default: `1`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.weekly.interval <value>`
- `periodic.weekly.start_of_week` — type: `string`; target: `shared|local|device`; default: `monday`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.weekly.start_of_week <value>`
- `periodic.weekly.template` — type: `string`; target: `shared|local|device`; default: `weekly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.weekly.template <value>`
- `periodic.weekly.unit` — type: `string`; target: `shared|local|device`; default: `weeks`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.weekly.unit <value>`
- `periodic.yearly.enabled` — type: `boolean`; target: `shared|local|device`; default: `false`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.yearly.enabled <value>`
- `periodic.yearly.folder` — type: `string`; target: `shared|local|device`; default: `Journal/Yearly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.yearly.folder <value>`
- `periodic.yearly.format` — type: `string`; target: `shared|local|device`; default: `YYYY`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.yearly.format <value>`
- `periodic.yearly.interval` — type: `integer`; target: `shared|local|device`; default: `1`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.yearly.interval <value>`
- `periodic.yearly.start_of_week` — type: `string`; target: `shared|local|device`; default: `monday`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.yearly.start_of_week <value>`
- `periodic.yearly.template` — type: `string`; target: `shared|local|device`; default: `yearly`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.yearly.template <value>`
- `periodic.yearly.unit` — type: `string`; target: `shared|local|device`; default: `years`
  Periodic note folder, filename format, template, cadence, and schedule heading.
  Example: `vulcan config set periodic.yearly.unit <value>`

### Tasks

Task query defaults, statuses, and recurrence behavior.

- `tasks.default_source` — type: `enum`; target: `shared|local|device`; default: `all`; values: `tasknotes`, `inline`, `all`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.default_source <value>`
- `tasks.global_filter` — type: `string`; target: `shared|local|device`; unset by default; example: `#task`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.global_filter <value>`
- `tasks.global_query` — type: `string`; target: `shared|local|device`; unset by default; example: `not done`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.global_query <value>`
- `tasks.recurrence_on_completion` — type: `enum`; target: `shared|local|device`; unset by default; example: `next-line`; values: `same-line`, `next-line`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.recurrence_on_completion <value>`
- `tasks.reminders.default_time` — type: `string`; target: `shared|local|device`; default: `09:00`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.reminders.default_time <value>`
- `tasks.reminders.due_dates` — type: `enum`; target: `shared|local|device`; default: `ignore`; values: `ignore`, `notify`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.reminders.due_dates <value>`
- `tasks.reminders.inline` — type: `boolean`; target: `shared|local|device`; default: `true`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.reminders.inline <value>`
- `tasks.reminders.timezone` — type: `string`; target: `shared|local|device`; unset by default; example: `Europe/Berlin`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.reminders.timezone <value>`
- `tasks.remove_global_filter` — type: `boolean`; target: `shared|local|device`; default: `false`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.remove_global_filter <value>`
- `tasks.set_created_date` — type: `boolean`; target: `shared|local|device`; default: `false`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.set_created_date <value>`
- `tasks.statuses.cancelled` — type: `array`; target: `shared|local|device`; default: `[1 item]`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.statuses.cancelled <value>`
- `tasks.statuses.completed` — type: `array`; target: `shared|local|device`; default: `[2 items]`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.statuses.completed <value>`
- `tasks.statuses.definitions` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.statuses.definitions <value>`
- `tasks.statuses.in_progress` — type: `array`; target: `shared|local|device`; default: `[1 item]`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.statuses.in_progress <value>`
- `tasks.statuses.non_task` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.statuses.non_task <value>`
- `tasks.statuses.todo` — type: `array`; target: `shared|local|device`; default: `[1 item]`
  Task query defaults, status sets, created-date behavior, and recurrence settings.
  Example: `vulcan config set tasks.statuses.todo <value>`

### TaskNotes

TaskNotes folders, statuses, NLP, pomodoro, and saved views.

- `tasknotes.archive_folder` — type: `string`; target: `shared|local|device`; default: `TaskNotes/Archive`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.archive_folder <value>`
- `tasknotes.default_priority` — type: `string`; target: `shared|local|device`; default: `normal`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.default_priority <value>`
- `tasknotes.default_status` — type: `string`; target: `shared|local|device`; default: `open`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.default_status <value>`
- `tasknotes.enable_natural_language_input` — type: `boolean`; target: `shared|local|device`; default: `true`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.enable_natural_language_input <value>`
- `tasknotes.excluded_folders` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.excluded_folders <value>`
- `tasknotes.field_mapping.archive_tag` — type: `string`; target: `shared|local|device`; default: `archived`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.archive_tag <value>`
- `tasknotes.field_mapping.blocked_by` — type: `string`; target: `shared|local|device`; default: `blockedBy`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.blocked_by <value>`
- `tasknotes.field_mapping.complete_instances` — type: `string`; target: `shared|local|device`; default: `complete_instances`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.complete_instances <value>`
- `tasknotes.field_mapping.completed_date` — type: `string`; target: `shared|local|device`; default: `completedDate`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.completed_date <value>`
- `tasknotes.field_mapping.contexts` — type: `string`; target: `shared|local|device`; default: `contexts`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.contexts <value>`
- `tasknotes.field_mapping.date_created` — type: `string`; target: `shared|local|device`; default: `dateCreated`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.date_created <value>`
- `tasknotes.field_mapping.date_modified` — type: `string`; target: `shared|local|device`; default: `dateModified`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.date_modified <value>`
- `tasknotes.field_mapping.due` — type: `string`; target: `shared|local|device`; default: `due`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.due <value>`
- `tasknotes.field_mapping.occurrence_date` — type: `string`; target: `shared|local|device`; default: `occurrence_date`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.occurrence_date <value>`
- `tasknotes.field_mapping.pomodoros` — type: `string`; target: `shared|local|device`; default: `pomodoros`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.pomodoros <value>`
- `tasknotes.field_mapping.priority` — type: `string`; target: `shared|local|device`; default: `priority`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.priority <value>`
- `tasknotes.field_mapping.projects` — type: `string`; target: `shared|local|device`; default: `projects`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.projects <value>`
- `tasknotes.field_mapping.recurrence` — type: `string`; target: `shared|local|device`; default: `recurrence`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.recurrence <value>`
- `tasknotes.field_mapping.recurrence_anchor` — type: `string`; target: `shared|local|device`; default: `recurrence_anchor`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.recurrence_anchor <value>`
- `tasknotes.field_mapping.recurrence_original_date` — type: `string`; target: `shared|local|device`; default: `recurrence_original_date`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.recurrence_original_date <value>`
- `tasknotes.field_mapping.recurrence_parent` — type: `string`; target: `shared|local|device`; default: `recurrence_parent`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.recurrence_parent <value>`
- `tasknotes.field_mapping.reminders` — type: `string`; target: `shared|local|device`; default: `reminders`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.reminders <value>`
- `tasknotes.field_mapping.scheduled` — type: `string`; target: `shared|local|device`; default: `scheduled`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.scheduled <value>`
- `tasknotes.field_mapping.skipped_instances` — type: `string`; target: `shared|local|device`; default: `skipped_instances`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.skipped_instances <value>`
- `tasknotes.field_mapping.status` — type: `string`; target: `shared|local|device`; default: `status`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.status <value>`
- `tasknotes.field_mapping.time_entries` — type: `string`; target: `shared|local|device`; default: `timeEntries`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.time_entries <value>`
- `tasknotes.field_mapping.time_estimate` — type: `string`; target: `shared|local|device`; default: `timeEstimate`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.time_estimate <value>`
- `tasknotes.field_mapping.title` — type: `string`; target: `shared|local|device`; default: `title`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.field_mapping.title <value>`
- `tasknotes.filename_format` — type: `string`; target: `shared|local|device`; default: `title`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.filename_format <value>`
- `tasknotes.id_property` — type: `string`; target: `shared|local|device`; default: `id`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.id_property <value>`
- `tasknotes.identification_method` — type: `string`; target: `shared|local|device`; default: `tag`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.identification_method <value>`
- `tasknotes.nlp_default_to_scheduled` — type: `boolean`; target: `shared|local|device`; default: `false`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.nlp_default_to_scheduled <value>`
- `tasknotes.nlp_language` — type: `string`; target: `shared|local|device`; default: `en`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.nlp_language <value>`
- `tasknotes.nlp_triggers` — type: `array`; target: `shared|local|device`; default: `[5 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.nlp_triggers <value>`
- `tasknotes.pomodoro.long_break` — type: `integer`; target: `shared|local|device`; default: `15`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.pomodoro.long_break <value>`
- `tasknotes.pomodoro.long_break_interval` — type: `integer`; target: `shared|local|device`; default: `4`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.pomodoro.long_break_interval <value>`
- `tasknotes.pomodoro.short_break` — type: `integer`; target: `shared|local|device`; default: `5`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.pomodoro.short_break <value>`
- `tasknotes.pomodoro.storage_location` — type: `string`; target: `shared|local|device`; default: `task`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.pomodoro.storage_location <value>`
- `tasknotes.pomodoro.work_duration` — type: `integer`; target: `shared|local|device`; default: `25`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.pomodoro.work_duration <value>`
- `tasknotes.priorities` — type: `array`; target: `shared|local|device`; default: `[4 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.priorities <value>`
- `tasknotes.saved_views` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.saved_views <value>`
- `tasknotes.statuses` — type: `array`; target: `shared|local|device`; default: `[4 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.statuses <value>`
- `tasknotes.task_creation_defaults.default_contexts` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_creation_defaults.default_contexts <value>`
- `tasknotes.task_creation_defaults.default_due_date` — type: `string`; target: `shared|local|device`; default: `none`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_creation_defaults.default_due_date <value>`
- `tasknotes.task_creation_defaults.default_projects` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_creation_defaults.default_projects <value>`
- `tasknotes.task_creation_defaults.default_recurrence` — type: `string`; target: `shared|local|device`; default: `none`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_creation_defaults.default_recurrence <value>`
- `tasknotes.task_creation_defaults.default_reminders` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_creation_defaults.default_reminders <value>`
- `tasknotes.task_creation_defaults.default_scheduled_date` — type: `string`; target: `shared|local|device`; default: `none`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_creation_defaults.default_scheduled_date <value>`
- `tasknotes.task_creation_defaults.default_tags` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_creation_defaults.default_tags <value>`
- `tasknotes.task_tag` — type: `string`; target: `shared|local|device`; default: `task`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.task_tag <value>`
- `tasknotes.tasks_folder` — type: `string`; target: `shared|local|device`; default: `TaskNotes/Tasks`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.tasks_folder <value>`
- `tasknotes.user_fields` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  TaskNotes task storage, metadata mapping, automation defaults, and saved view settings.
  Example: `vulcan config set tasknotes.user_fields <value>`

### Kanban

Kanban board formatting, archiving, and display preferences.

- `kanban.append_archive_date` — type: `boolean`; target: `shared|local|device`; default: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.append_archive_date <value>`
- `kanban.archive_date_format` — type: `string`; target: `shared|local|device`; default: `YYYY-MM-DD HH:mm`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.archive_date_format <value>`
- `kanban.archive_date_separator` — type: `string`; target: `shared|local|device`; unset by default; example: ``
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.archive_date_separator <value>`
- `kanban.archive_with_date` — type: `boolean`; target: `shared|local|device`; default: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.archive_with_date <value>`
- `kanban.date_colors` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.date_colors <value>`
- `kanban.date_display_format` — type: `string`; target: `shared|local|device`; unset by default; example: `YYYY-MM-DD`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.date_display_format <value>`
- `kanban.date_format` — type: `string`; target: `shared|local|device`; default: `YYYY-MM-DD`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.date_format <value>`
- `kanban.date_picker_week_start` — type: `integer`; target: `shared|local|device`; unset by default; example: `1`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.date_picker_week_start <value>`
- `kanban.date_time_display_format` — type: `string`; target: `shared|local|device`; unset by default; example: `YYYY-MM-DD HH:mm`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.date_time_display_format <value>`
- `kanban.date_trigger` — type: `string`; target: `shared|local|device`; default: `@`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.date_trigger <value>`
- `kanban.full_list_lane_width` — type: `boolean`; target: `shared|local|device`; unset by default; example: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.full_list_lane_width <value>`
- `kanban.hide_card_count` — type: `boolean`; target: `shared|local|device`; default: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.hide_card_count <value>`
- `kanban.hide_tags_display` — type: `boolean`; target: `shared|local|device`; default: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.hide_tags_display <value>`
- `kanban.hide_tags_in_title` — type: `boolean`; target: `shared|local|device`; default: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.hide_tags_in_title <value>`
- `kanban.inline_metadata_position` — type: `enum`; target: `shared|local|device`; unset by default; example: `body`; values: `body`, `footer`, `metadata-table`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.inline_metadata_position <value>`
- `kanban.lane_width` — type: `integer`; target: `shared|local|device`; unset by default; example: `272`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.lane_width <value>`
- `kanban.link_date_to_daily_note` — type: `boolean`; target: `shared|local|device`; default: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.link_date_to_daily_note <value>`
- `kanban.list_collapse` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.list_collapse <value>`
- `kanban.max_archive_size` — type: `integer`; target: `shared|local|device`; unset by default; example: `100`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.max_archive_size <value>`
- `kanban.metadata_keys` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.metadata_keys <value>`
- `kanban.move_dates` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.move_dates <value>`
- `kanban.move_tags` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.move_tags <value>`
- `kanban.move_task_metadata` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.move_task_metadata <value>`
- `kanban.new_card_insertion_method` — type: `enum`; target: `shared|local|device`; default: `append`; values: `prepend`, `prepend-compact`, `append`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.new_card_insertion_method <value>`
- `kanban.new_line_trigger` — type: `enum`; target: `shared|local|device`; unset by default; example: `shift-enter`; values: `enter`, `shift-enter`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.new_line_trigger <value>`
- `kanban.new_note_folder` — type: `string`; target: `shared|local|device`; unset by default; example: `Cards`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.new_note_folder <value>`
- `kanban.new_note_template` — type: `string`; target: `shared|local|device`; unset by default; example: `Kanban Card`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.new_note_template <value>`
- `kanban.show_add_list` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_add_list <value>`
- `kanban.show_archive_all` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_archive_all <value>`
- `kanban.show_board_settings` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_board_settings <value>`
- `kanban.show_checkboxes` — type: `boolean`; target: `shared|local|device`; default: `false`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_checkboxes <value>`
- `kanban.show_relative_date` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_relative_date <value>`
- `kanban.show_search` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_search <value>`
- `kanban.show_set_view` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_set_view <value>`
- `kanban.show_view_as_markdown` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.show_view_as_markdown <value>`
- `kanban.table_sizing` — type: `object`; target: `shared|local|device`; unset by default; example: `{2 keys}`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.table_sizing <value>`
- `kanban.tag_action` — type: `enum`; target: `shared|local|device`; unset by default; example: `obsidian`; values: `kanban`, `obsidian`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.tag_action <value>`
- `kanban.tag_colors` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.tag_colors <value>`
- `kanban.tag_sort` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.tag_sort <value>`
- `kanban.time_format` — type: `string`; target: `shared|local|device`; default: `HH:mm`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.time_format <value>`
- `kanban.time_trigger` — type: `string`; target: `shared|local|device`; default: `@@`
  Kanban board metadata keys, archiving, layout, and card creation settings.
  Example: `vulcan config set kanban.time_trigger <value>`

### Dataview

Dataview compatibility flags, rendering behavior, and JS limits.

- `dataview.default_date_format` — type: `string`; target: `shared|local|device`; default: `MMMM dd, yyyy`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.default_date_format <value>`
- `dataview.default_datetime_format` — type: `string`; target: `shared|local|device`; default: `h:mm a - MMMM dd, yyyy`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.default_datetime_format <value>`
- `dataview.display_result_count` — type: `boolean`; target: `shared|local|device`; default: `true`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.display_result_count <value>`
- `dataview.enable_dataview_js` — type: `boolean`; target: `shared|local|device`; default: `true`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.enable_dataview_js <value>`
- `dataview.enable_inline_dataview_js` — type: `boolean`; target: `shared|local|device`; default: `false`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.enable_inline_dataview_js <value>`
- `dataview.group_column_name` — type: `string`; target: `shared|local|device`; default: `Group`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.group_column_name <value>`
- `dataview.inline_js_query_prefix` — type: `string`; target: `shared|local|device`; default: `$=`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.inline_js_query_prefix <value>`
- `dataview.inline_query_prefix` — type: `string`; target: `shared|local|device`; default: `=`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.inline_query_prefix <value>`
- `dataview.js_max_stack_size_bytes` — type: `integer`; target: `shared|local|device`; default: `262144`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.js_max_stack_size_bytes <value>`
- `dataview.js_memory_limit_bytes` — type: `integer`; target: `shared|local|device`; default: `16777216`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.js_memory_limit_bytes <value>`
- `dataview.js_timeout_seconds` — type: `integer`; target: `shared|local|device`; default: `120`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.js_timeout_seconds <value>`
- `dataview.max_recursive_render_depth` — type: `integer`; target: `shared|local|device`; default: `4`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.max_recursive_render_depth <value>`
- `dataview.primary_column_name` — type: `string`; target: `shared|local|device`; default: `File`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.primary_column_name <value>`
- `dataview.recursive_subtask_completion` — type: `boolean`; target: `shared|local|device`; default: `false`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.recursive_subtask_completion <value>`
- `dataview.render_dataview_js` — type: `string`; target: `shared|local|device`; unset by default; example: `off`
  DataviewJS policy for `render`, `note get`, `daily show`, browse previews, editors, MCP `note_get`, and evaluated exports when no explicit `--dataviewjs` is given: `off` leaves a notice, `static` runs blocks in the strict sandbox (deterministic, without wall-clock time, only for static sites and evaluated exports), `on` uses the configured sandbox tier but only in a vault trusted with `vulcan trust` (else `static`). Unset: `on` in trusted vaults, `static` elsewhere. Rendering never writes.
  Example: `vulcan config set dataview.render_dataview_js <value>`
- `dataview.task_completion_text` — type: `string`; target: `shared|local|device`; default: `completion`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.task_completion_text <value>`
- `dataview.task_completion_tracking` — type: `boolean`; target: `shared|local|device`; default: `false`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.task_completion_tracking <value>`
- `dataview.task_completion_use_emoji_shorthand` — type: `boolean`; target: `shared|local|device`; default: `false`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.task_completion_use_emoji_shorthand <value>`
- `dataview.timezone` — type: `string`; target: `shared|local|device`; unset by default; example: `+02:00`
  Dataview rendering compatibility, inline query prefixes, and JS execution limits.
  Example: `vulcan config set dataview.timezone <value>`

### JS Runtime

Sandbox defaults, runtime memory limits, and script locations.

- `js_runtime.default_sandbox` — type: `enum`; target: `shared|local|device`; default: `strict`; values: `strict`, `fs`, `net`, `none`
  Default sandbox, memory, stack, timeout, and script folder settings for `vulcan run`.
  Example: `vulcan config set js_runtime.default_sandbox <value>`
- `js_runtime.default_timeout_seconds` — type: `integer`; target: `shared|local|device`; default: `120`
  Default sandbox, memory, stack, timeout, and script folder settings for `vulcan run`.
  Example: `vulcan config set js_runtime.default_timeout_seconds <value>`
- `js_runtime.memory_limit_mb` — type: `integer`; target: `shared|local|device`; default: `2048`
  Default sandbox, memory, stack, timeout, and script folder settings for `vulcan run`.
  Example: `vulcan config set js_runtime.memory_limit_mb <value>`
- `js_runtime.scripts_folder` — type: `string`; target: `shared|local|device`; default: `.vulcan/scripts`
  Default sandbox, memory, stack, timeout, and script folder settings for `vulcan run`.
  Example: `vulcan config set js_runtime.scripts_folder <value>`
- `js_runtime.stack_limit_kb` — type: `integer`; target: `shared|local|device`; default: `1024`
  Default sandbox, memory, stack, timeout, and script folder settings for `vulcan run`.
  Example: `vulcan config set js_runtime.stack_limit_kb <value>`

### Web

Web search backend selection, API endpoints, co-editing limits, and web archive profiles and providers.

- `web.archive.default_profile` — type: `string`; target: `shared|local|device`; default: `default`
  The archive profile `vulcan web archive` uses without `--profile`; `default` is built in when no profile of that name is configured.
  Example: `vulcan config set web.archive.default_profile <value>`
- `web.archive.profiles.<name>` — type: `object`; target: `shared|local|device`
  An archive profile: `providers` (`wayback`, `archive_today`, tried in order), `mode` (`capture` or `lookup`), `record` (`append`, `replace`, or `frontmatter`), `link_text` with `{date}` and `{provider}`, `date_format`, `frontmatter_key`, `properties`, `bare_urls`, `images`, `include`/`exclude` regexes, `domains`/`exclude_domains`, `exclude_paths`, `substitutions` (`find`, `replace`, `regex`), `freshness_days`, `max_urls`, and `concurrency`. No secrets.
  Preferred command: `vulcan web archive --profile <name>`
  Example: `vulcan config set web.archive.profiles.<name> <value>`
- `web.archive.profiles.default.exclude_domains` — type: `array`; target: `shared|local|device`; unset by default; example: `[0 items]`
  Hosts (and their subdomains) whose URLs are never archived.
  Example: `vulcan config set web.archive.profiles.default.exclude_domains <value>`
- `web.archive.profiles.default.freshness_days` — type: `integer`; target: `shared|local|device`; unset by default; example: `0`
  Reuse a snapshot younger than this many days instead of capturing; `--recapture` replaces older annotations. 0 always captures.
  Example: `vulcan config set web.archive.profiles.default.freshness_days <value>`
- `web.archive.profiles.default.link_text` — type: `string`; target: `shared|local|device`; unset by default; example: `(Archived on {date})`
  Annotation text; `{date}` is the snapshot's date in `date_format`, `{provider}` the provider's name.
  Example: `vulcan config set web.archive.profiles.default.link_text <value>`
- `web.archive.profiles.default.max_urls` — type: `integer`; target: `shared|local|device`; unset by default; example: `50`
  Distinct URLs one run sends to providers; the rest are deferred to the next run.
  Example: `vulcan config set web.archive.profiles.default.max_urls <value>`
- `web.archive.profiles.default.mode` — type: `enum`; target: `shared|local|device`; unset by default; example: `capture`; values: `capture`, `lookup`
  `capture` asks providers for a new snapshot where they can; `lookup` only records snapshots they already have.
  Example: `vulcan config set web.archive.profiles.default.mode <value>`
- `web.archive.profiles.default.providers` — type: `array`; target: `shared|local|device`; unset by default; example: `[1 item]`
  Archive providers tried in order: `wayback` (lookups and captures) and `archive_today` (lookups only).
  Example: `vulcan config set web.archive.profiles.default.providers <value>`
- `web.archive.profiles.default.record` — type: `enum`; target: `shared|local|device`; unset by default; example: `append`; values: `append`, `replace`, `frontmatter`
  `append` adds an annotation link after the original, `replace` points the link at the snapshot, `frontmatter` lists snapshots in `frontmatter_key`.
  Example: `vulcan config set web.archive.profiles.default.record <value>`
- `web.archive.providers.archive_today.endpoint` — type: `string`; target: `local|device`; default: `https://archive.ph`
  Where archive.today `TimeMap` lookups go. Device-local.
  Example: `vulcan config set web.archive.providers.archive_today.endpoint <value>`
- `web.archive.providers.archive_today.retries` — type: `integer`; target: `local|device`; default: `1`
  Further attempts after a timeout, connection error, HTTP 429, or server error (at most 10). Device-local.
  Example: `vulcan config set web.archive.providers.archive_today.retries <value>`
- `web.archive.providers.archive_today.timeout_seconds` — type: `integer`; target: `local|device`; default: `30`
  Seconds one archive provider request may take (1 to 600). Device-local.
  Example: `vulcan config set web.archive.providers.archive_today.timeout_seconds <value>`
- `web.archive.providers.wayback.access_key_env` — type: `string`; target: `local|device`; default: `VULCAN_WAYBACK_ACCESS_KEY`
  The environment variable holding the Save Page Now access key. Device-local; the key itself never goes in config.
  Example: `vulcan config set web.archive.providers.wayback.access_key_env <value>`
- `web.archive.providers.wayback.endpoint` — type: `string`; target: `local|device`; default: `https://web.archive.org`
  Where Wayback Machine API requests go (CDX lookups, Save Page Now captures); snapshot URLs are written with `https://web.archive.org` regardless. Device-local.
  Example: `vulcan config set web.archive.providers.wayback.endpoint <value>`
- `web.archive.providers.wayback.max_wait_seconds` — type: `integer`; target: `local|device`; default: `120`
  Seconds one capture may stay pending before it counts as timed out (1 to 3600). Device-local.
  Example: `vulcan config set web.archive.providers.wayback.max_wait_seconds <value>`
- `web.archive.providers.wayback.poll_interval_seconds` — type: `integer`; target: `local|device`; default: `5`
  Seconds between Save Page Now capture status checks (1 to 300). Device-local.
  Example: `vulcan config set web.archive.providers.wayback.poll_interval_seconds <value>`
- `web.archive.providers.wayback.retries` — type: `integer`; target: `local|device`; default: `2`
  Further attempts after a timeout, connection error, HTTP 429, or server error (at most 10). Device-local.
  Example: `vulcan config set web.archive.providers.wayback.retries <value>`
- `web.archive.providers.wayback.secret_key_env` — type: `string`; target: `local|device`; default: `VULCAN_WAYBACK_SECRET_KEY`
  The environment variable holding the Save Page Now secret key. Device-local; the key itself never goes in config.
  Example: `vulcan config set web.archive.providers.wayback.secret_key_env <value>`
- `web.archive.providers.wayback.timeout_seconds` — type: `integer`; target: `local|device`; default: `30`
  Seconds one archive provider request may take (1 to 600). Device-local.
  Example: `vulcan config set web.archive.providers.wayback.timeout_seconds <value>`
- `web.collab_max_connections` — type: `integer`; target: `shared|local|device`; default: `128`
  Co-editing connections one listener process serves at once, across its vaults; read from the first vault it serves.
  Example: `vulcan config set web.collab_max_connections <value>`
- `web.collab_max_documents` — type: `integer`; target: `shared|local|device`; default: `64`
  Co-edited notes open at once in this vault; parked ones do not count. A new one past it is refused until one closes.
  Example: `vulcan config set web.collab_max_documents <value>`
- `web.collab_max_note_bytes` — type: `integer`; target: `shared|local|device`; default: `1048576`
  The largest note the web app co-edits, in bytes of text; larger notes open read-only.
  Example: `vulcan config set web.collab_max_note_bytes <value>`
- `web.collab_park_hours` — type: `integer`; target: `shared|local|device`; default: `24`
  How long a co-edited note nobody has open keeps its editing history, so an editor that comes back resumes where it left off.
  Example: `vulcan config set web.collab_park_hours <value>`
- `web.collab_quota_mib` — type: `integer`; target: `shared|local|device`; default: `256`
  Co-editing logs and recovery records this vault may keep, in MiB; past it new co-edited notes are refused and `vulcan doctor` says why.
  Example: `vulcan config set web.collab_quota_mib <value>`
- `web.search.backend` — type: `enum`; target: `shared|local|device`; default: `duckduckgo`; values: `disabled`, `duckduckgo`, `auto`, `kagi`, `exa`, `tavily`, `brave`, `ollama`
  Configure the preferred web search provider, API key env var, and base URL.
  Example: `vulcan config set web.search.backend <value>`
- `web.user_agent` — type: `string`; target: `shared|local|device`; default: `Vulcan/0.1 (+https://github.com/tionis/vulcan)`
  Shared web client settings such as the user agent used by fetch/search helpers.
  Example: `vulcan config set web.user_agent <value>`

### Plugins

Registered event-driven plugin settings for the current vault.

- `plugins.<name>` — type: `object`; target: `shared|local|device`
  Per-plugin registration, hook subscription, sandbox, and permission profile settings.
  Preferred command: `vulcan plugin set`
  Example: `vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict`
- `plugins.<name>.description` — type: `string`; target: `shared|local|device`
  Per-plugin registration, hook subscription, sandbox, and permission profile settings.
  Preferred command: `vulcan plugin set --description`
  Example: `vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict`
- `plugins.<name>.enabled` — type: `boolean`; target: `shared|local|device`; default: `true`
  Per-plugin registration, hook subscription, sandbox, and permission profile settings.
  Preferred command: `vulcan plugin enable`
  Example: `vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict`
- `plugins.<name>.events` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Per-plugin registration, hook subscription, sandbox, and permission profile settings.
  Preferred command: `vulcan plugin set --add-event`
  Example: `vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict`
- `plugins.<name>.path` — type: `string`; target: `shared|local|device`
  Per-plugin registration, hook subscription, sandbox, and permission profile settings.
  Preferred command: `vulcan plugin set --path`
  Example: `vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict`
- `plugins.<name>.permission_profile` — type: `string`; target: `shared|local|device`
  Per-plugin registration, hook subscription, sandbox, and permission profile settings.
  Preferred command: `vulcan plugin set --permission-profile`
  Example: `vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict`
- `plugins.<name>.sandbox` — type: `enum`; target: `shared|local|device`; values: `strict`, `fs`, `net`, `none`
  Per-plugin registration, hook subscription, sandbox, and permission profile settings.
  Preferred command: `vulcan plugin set --sandbox`
  Example: `vulcan plugin set lint --path .vulcan/plugins/lint.js --add-event on_pre_commit --sandbox strict`

### Permissions

Static permission profiles used by plugins, MCP, and scripted callers.

- `permissions.profiles.<name>` — type: `object`; target: `shared|local|device`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile create`
  Example: `vulcan config permissions profile create agent --clone readonly`
- `permissions.profiles.<name>.admin_tools` — type: `boolean`; target: `shared|local|device`
  List the MCP admin tool pack (`index_scan`, `config_get`, `config_set`, `graph_communities`, `graph_bindings`, `graph_relationships`, `link_suggestions`, `link_suggestion_resolve`, `changeset_*`, `sync_*`) to connections under this profile; each tool still needs its own permission. Off unless set; `maintainer` and `unrestricted` have it.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.agent` — type: `boolean`; target: `shared|local|device`
  Mark writes through this profile as an agent's (worldbuilding spec 8.4): `vulcan wb check --since <rev>` warns when commits naming the profile in their `Vulcan-MCP-Profile` trailer raise `canon` or add items without `cites`. Off unless set.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.browser_cookies` — type: `enum`; target: `shared|local|device`; values: `allow`, `deny`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.config` — type: `enum`; target: `shared|local|device`; values: `none`, `read`, `write`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.cpu_limit_ms` — type: `integer`; target: `shared|local|device`; values: `unlimited`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.execute` — type: `enum`; target: `shared|local|device`; values: `allow`, `deny`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.git` — type: `enum`; target: `shared|local|device`; values: `allow`, `deny`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.index` — type: `enum`; target: `shared|local|device`; values: `allow`, `deny`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.memory_limit_mb` — type: `integer`; target: `shared|local|device`; values: `unlimited`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.network` — type: `flexible`; target: `shared|local|device`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.policy_hook` — type: `string`; target: `shared|local|device`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.read` — type: `flexible`; target: `shared|local|device`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.refactor` — type: `flexible`; target: `shared|local|device`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.shell` — type: `enum`; target: `shared|local|device`; values: `allow`, `deny`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.sources` — type: `object`; target: `shared|local|device`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.stack_limit_kb` — type: `integer`; target: `shared|local|device`; values: `unlimited`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`
- `permissions.profiles.<name>.write` — type: `flexible`; target: `shared|local|device`
  Static permission profile rule used to restrict reads, writes, network, shell, or runtime limits.
  Preferred command: `vulcan config permissions profile set`
  Example: `vulcan config permissions profile set agent network '{ allow = true, domains = ["example.com"] }'`

### Aliases

Custom top-level CLI command aliases expanded before clap parsing.

- `aliases.<name>` — type: `string`; target: `shared|local|device`
  Alias expansion for short custom commands like `today = "query --format count"`.
  Preferred command: `vulcan config alias set`
  Example: `vulcan config alias set ship "query --where 'status = shipped'"`
- `aliases.q` — type: `string`; target: `shared|local|device`; default: `query`
  Alias expansion for short custom commands like `today = "query --format count"`.
  Preferred command: `vulcan config alias set`
  Example: `vulcan config set aliases.q <value>`
- `aliases.t` — type: `string`; target: `shared|local|device`; default: `tasks list`
  Alias expansion for short custom commands like `today = "query --format count"`.
  Preferred command: `vulcan config alias set`
  Example: `vulcan config set aliases.t <value>`
- `aliases.today` — type: `string`; target: `shared|local|device`; default: `daily today`
  Alias expansion for short custom commands like `today = "query --format count"`.
  Preferred command: `vulcan config alias set`
  Example: `vulcan config set aliases.today <value>`

### Export Profiles

Named export profiles stored in config and managed by dedicated export commands.

- `export.profiles.<name>` — type: `object`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile create`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.author` — type: `string`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.backlinks` — type: `boolean`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.content_transforms` — type: `array`; target: `shared`; default: `[0 items]`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile rule add`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.dataview_js` — type: `enum`; target: `shared`; values: `off`, `static`, `on`
  DataviewJS policy when `evaluate` is set: `off`, `static`, or `on`; defaults to `dataview.render_dataview_js`. `on` needs the vault to be trusted (`vulcan trust`).
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.evaluate` — type: `boolean`; target: `shared`
  Evaluate Dataview, Tasks, Bases, and note embeds in markdown, json, zip, and sqlite exports, after content transforms, under the selected profile.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.format` — type: `enum`; target: `shared`; values: `markdown`, `json`, `csv`, `graph`, `epub`, `zip`, `sqlite`, `search-index`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.frontmatter` — type: `boolean`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.graph_format` — type: `enum`; target: `shared`; values: `json`, `dot`, `graphml`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.path` — type: `string`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.pretty` — type: `boolean`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.query` — type: `string`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.query_json` — type: `string`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.title` — type: `string`; target: `shared`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`
- `export.profiles.<name>.toc` — type: `enum`; target: `shared`; values: `tree`, `flat`
  Named export profile metadata; dedicated `export profile` commands are preferred for edits.
  Preferred command: `vulcan export profile set`
  Example: `vulcan export profile create team-book --format epub 'from notes' -o exports/team.epub`

### Asset Localization

Where `vulcan assets localize` stores downloaded and decoded images, how it names them, and the limits and credentials its downloads run under.

- `assets.localize.allow_private_addresses` — type: `boolean`; target: `local|device`; default: `false`
  Allow hosts that resolve to loopback, private, or link-local addresses. Device-local: an untrusted shared config cannot set it.
  Example: `vulcan config set assets.localize.allow_private_addresses <value>`
- `assets.localize.allowed_domains` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  When non-empty, only these hosts and their subdomains are downloaded from.
  Example: `vulcan config set assets.localize.allowed_domains <value>`
- `assets.localize.concurrency` — type: `integer`; target: `shared|local|device`; default: `4`
  Downloads in flight at once (1 to 32).
  Example: `vulcan config set assets.localize.concurrency <value>`
- `assets.localize.credentials.<name>` — type: `object`; target: `local|device`
  A credential profile for `vulcan assets localize --credentials <name>`: `domains` it may be sent to, and `headers` or a `cookie`, each `{ env = "VAR" }`, or a `browser` source (`{ name = "firefox" }`, with an optional `profile` or `path`) whose cookies are read when the run starts and need the permission profile's `browser_cookies`. Device-local; values are read at run time and never stored.
  Example: `vulcan config set assets.localize.credentials.<name> <value>`
- `assets.localize.data_images` — type: `boolean`; target: `shared|local|device`; default: `true`
  Decode `data:` images into files as well as downloading remote ones.
  Example: `vulcan config set assets.localize.data_images <value>`
- `assets.localize.exclude_paths` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Folders or notes whose images are never localized.
  Example: `vulcan config set assets.localize.exclude_paths <value>`
- `assets.localize.exclude_urls` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Regular expressions; matching image URLs stay remote.
  Example: `vulcan config set assets.localize.exclude_urls <value>`
- `assets.localize.folder` — type: `string`; target: `shared|local|device`; unset by default; example: `_resources/{note}`
  Folder for localized images, read like `links.attachment_folder` (`.` is the vault root, `./sub` is below the note's folder) after `{note}` expands to the note's name. Unset: `links.attachment_folder`.
  Example: `vulcan config set assets.localize.folder <value>`
- `assets.localize.frontmatter_fields` — type: `array`; target: `shared|local|device`; default: `[4 items]`
  Frontmatter keys whose image URLs are localized; `*` means every key except `source` and `url`, for URLs with an image extension.
  Example: `vulcan config set assets.localize.frontmatter_fields <value>`
- `assets.localize.https_only` — type: `boolean`; target: `shared|local|device`; default: `true`
  Refuse plain `http://` image URLs.
  Example: `vulcan config set assets.localize.https_only <value>`
- `assets.localize.max_bytes` — type: `integer`; target: `shared|local|device`; default: `20971520`
  The largest download or decoded data image, in bytes.
  Example: `vulcan config set assets.localize.max_bytes <value>`
- `assets.localize.max_redirects` — type: `integer`; target: `shared|local|device`; default: `5`
  Redirects followed per download; each hop is checked against the permission profile.
  Example: `vulcan config set assets.localize.max_redirects <value>`
- `assets.localize.name` — type: `string`; target: `shared|local|device`; default: `{hash:16}`
  File name without extension: `{hash}` or `{hash:N}` (BLAKE3 of the bytes), `{source}` (the URL's file name), and `{note}`.
  Example: `vulcan config set assets.localize.name <value>`
- `assets.localize.retries` — type: `integer`; target: `shared|local|device`; default: `2`
  Further attempts after a connection failure, HTTP 429, or 5xx.
  Example: `vulcan config set assets.localize.retries <value>`
- `assets.localize.timeout_seconds` — type: `integer`; target: `shared|local|device`; default: `30`
  Connect and read timeout per request.
  Example: `vulcan config set assets.localize.timeout_seconds <value>`

### Chat Bot

Where a chat bot's captures and tasks go in this vault.

- `bot.attachment_folder` — type: `string`; target: `shared|local|device`; default: `Attachments`
  Folder that photos, files, and voice messages sent to the chat bot are saved in; the capture embeds them.
  Example: `vulcan config set bot.attachment_folder <value>`
- `bot.daily_format` — type: `string`; target: `shared|local|device`; default: `{text}`
  Edit `bot.daily_format` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set bot.daily_format <value>`
- `bot.daily_heading` — type: `string`; target: `shared|local|device`; unset by default; example: `## Notes`
  Edit `bot.daily_heading` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set bot.daily_heading <value>`
- `bot.default_capture` — type: `enum`; target: `shared|local|device`; default: `inbox`; values: `inbox`, `daily`
  Where free-text chat bot messages are captured: the `[inbox]` note or today's daily note.
  Example: `vulcan config set bot.default_capture <value>`
- `bot.link_titles` — type: `boolean`; target: `shared|local|device`; default: `true`
  Edit `bot.link_titles` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set bot.link_titles <value>`
- `bot.reminders.catch_up_window` — type: `string`; target: `shared|local|device`; default: `24h`
  How late a missed reminder may still be sent, for example after the device was off; older ones are skipped.
  Example: `vulcan config set bot.reminders.catch_up_window <value>`
- `bot.reminders.privacy` — type: `enum`; target: `shared|local|device`; default: `full`; values: `full`, `title_only`
  What reminder messages show: `full` (task title and note path) or `title_only`.
  Example: `vulcan config set bot.reminders.privacy <value>`
- `bot.reminders.privacy_overrides` — type: `array`; target: `shared|local|device`; unset by default; example: `[0 items]`
  Per-path reminder privacy: `{ glob, privacy }` entries, first match wins.
  Example: `vulcan config set bot.reminders.privacy_overrides <value>`
- `bot.reminders.snooze_options` — type: `array`; target: `shared|local|device`; default: `[2 items]`
  Snooze buttons on reminder messages beside Done: durations such as `1h` or `tomorrow` (the next day at `tasks.reminders.default_time`); at most three.
  Example: `vulcan config set bot.reminders.snooze_options <value>`
- `bot.task_target` — type: `enum`; target: `shared|local|device`; default: `tasknotes`; values: `tasknotes`, `inline`
  What the chat bot's `/task` creates: a TaskNotes task (with natural-language dates) or an inline task in the inbox note.
  Example: `vulcan config set bot.task_target <value>`

### Contacts

Where contact notes live, their frontmatter format, and how vCard imports write them.

- `contacts.assign_uids` — type: `boolean`; target: `shared|local|device`; default: `true`
  Give imported cards without a UID a stable one derived from the card, so re-imports match.
  Example: `vulcan config set contacts.assign_uids <value>`
- `contacts.avatar_folder` — type: `string`; target: `shared|local|device`; default: `Contacts/Avatars`
  Folder that extracted contact photos are written to.
  Example: `vulcan config set contacts.avatar_folder <value>`
- `contacts.avatars` — type: `enum`; target: `shared|local|device`; default: `extract`; values: `extract`, `keep`, `omit`
  What importing does with a card's inline photo: write it as a file under `avatar_folder` (`extract`), keep the URL or `data:` URI (`keep`), or leave it out (`omit`).
  Example: `vulcan config set contacts.avatars <value>`
- `contacts.default_fields` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Keys written empty into new contact notes, in the configured format.
  Example: `vulcan config set contacts.default_fields <value>`
- `contacts.filename` — type: `string`; target: `shared|local|device`; default: `{{name}}`
  Note stem for new contacts; `{{name}}`, `{{given_name}}`, `{{family_name}}`, `{{organization}}`, and `{{uid}}` expand, and the result is made file-name safe.
  Example: `vulcan config set contacts.filename <value>`
- `contacts.folder` — type: `string`; target: `shared|local|device`; default: `Contacts`
  Folder that holds contact notes; empty means the whole vault. Imports write new contacts here. Person notes (`type: person`) are contacts wherever they are.
  Example: `vulcan config set contacts.folder <value>`
- `contacts.format` — type: `enum`; target: `shared|local|device`; default: `native`; values: `native`, `vcf-contacts`
  Frontmatter layout for new and imported contact notes: Vulcan's plain keys (`native`) or the VCF Contacts plugin's bracketed vCard keys (`vcf-contacts`). Reading accepts both.
  Example: `vulcan config set contacts.format <value>`
- `contacts.notes_heading` — type: `string`; target: `shared|local|device`; default: `Notes`
  Heading of the body section that holds a contact's vCard NOTE.
  Example: `vulcan config set contacts.notes_heading <value>`
- `contacts.tag` — type: `string`; target: `shared|local|device`; default: `contact`
  Tag that marks contact notes: in `tags` for the native format, a body hashtag for VCF Contacts. Empty for none.
  Example: `vulcan config set contacts.tag <value>`
- `contacts.template` — type: `string`; target: `shared|local|device`; unset by default; example: `Templates/Person.md`
  A note whose frontmatter and body new contact notes start from.
  Example: `vulcan config set contacts.template <value>`

### CustomJS

CustomJS-compatible vault classes for DataviewJS and the Vulcan-only DQL function bridge.

- `customjs.invocable_scripts` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Classes registered as invocable scripts, listed by `vulcan plugin customjs list` and run with `vulcan plugin customjs invoke`.
  Example: `vulcan config set customjs.invocable_scripts <value>`
- `customjs.js_files` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Class files to load as `customJS.<ClassName>`, as vault paths; each file holds one class expression, as in the CustomJS plugin.
  Example: `vulcan config set customjs.js_files <value>`
- `customjs.js_folder` — type: `string`; target: `shared|local|device`; default: ``
  Load every vault `.js` file whose path starts with this prefix (a plain prefix, so it is recursive). Files load in file-name order.
  Example: `vulcan config set customjs.js_folder <value>`
- `customjs.startup_scripts` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Classes whose `invoke()` method `vulcan plugin customjs startup` runs, in order.
  Example: `vulcan config set customjs.startup_scripts <value>`

### Data Templates

Where named data templates live and the limits every data-template render runs under.

- `data_templates.allow_regex` — type: `boolean`; target: `shared|local|device`; default: `true`
  Let data-template filters use regular expressions, as upstream does; `false` makes `split` literal and refuses regex `replace`, the mode for untrusted templates.
  Example: `vulcan config set data_templates.allow_regex <value>`
- `data_templates.folder` — type: `string`; target: `shared|local|device`; unset by default; example: `Templates/Data`
  Vault folder holding named data templates (the Knap language), which `vulcan data-template render NAME` and `note create --data-template NAME` find by name, with or without a `.knap.md`, `.knap`, or `.md` extension. The scan skips its files, like every `*.knap.md` and `*.knap` file, so template syntax never shows up in search, links, or tasks.
  Example: `vulcan config set data_templates.folder <value>`
- `data_templates.max_depth` — type: `integer`; target: `shared|local|device`; default: `100`
  Deepest nesting of a data template and of the values it renders (1 to 256).
  Example: `vulcan config set data_templates.max_depth <value>`
- `data_templates.max_operations` — type: `integer`; target: `shared|local|device`; default: `100000`
  Evaluation steps one data-template render may take (1 or more): nodes, expressions, loop iterations, and value entries, counted as upstream Knap counts them.
  Example: `vulcan config set data_templates.max_operations <value>`
- `data_templates.max_output_length` — type: `integer`; target: `shared|local|device`; default: `5000000`
  Longest rendered output of a data template, in UTF-16 code units (1 or more); a render that exceeds it fails with `LIMIT_EXCEEDED` and empty output.
  Example: `vulcan config set data_templates.max_output_length <value>`

### Editor

Defaults for editors connected through `vulcan lsp`.

- `editor.code_lens` — type: `boolean`; target: `shared|local|device`; default: `true`
  Show a backlink-count code lens at the top of each note in editors.
  Example: `vulcan config set editor.code_lens <value>`
- `editor.diagnose_unsupported_syntax` — type: `boolean`; target: `shared|local|device`; default: `true`
  Report syntax Vulcan cannot interpret (for example DataviewJS in a build without JavaScript) as editor diagnostics.
  Example: `vulcan config set editor.diagnose_unsupported_syntax <value>`
- `editor.diagnostic_delay_ms` — type: `integer`; target: `shared|local|device`; default: `200`
  Milliseconds of quiet after an edit before `vulcan lsp` recomputes the buffer's diagnostics.
  Example: `vulcan config set editor.diagnostic_delay_ms <value>`
- `editor.inlay_hints` — type: `boolean`; target: `shared|local|device`; default: `true`
  Show editor inlay hints, such as how far off an open task's due date is.
  Example: `vulcan config set editor.inlay_hints <value>`
- `editor.live_sessions` — type: `boolean`; target: `shared|local|device`; default: `true`
  Start a live session when a note bound to a live remote document (a HedgeDoc note a profile serves) is opened in an editor: others' edits merge into the buffer and yours are sent as you type; saving stays yours. Editors can turn it off with the `liveSessions` initialization option.
  Example: `vulcan config set editor.live_sessions <value>`
- `editor.semantic_tokens` — type: `boolean`; target: `shared|local|device`; default: `true`
  Provide editor semantic tokens for links, embeds, tags, inline fields, and block ids (unresolved links are marked).
  Example: `vulcan config set editor.semantic_tokens <value>`

### Folder Notes

Explicit folder-note placement and filename convention used across Vulcan.

- `folder_notes.name` — type: `string`; target: `shared`; default: `{{folder_name}}`
  Set the exact folder-note stem/template; `{{folder_name}}` expands to the folder's basename.
  Preferred command: `vulcan refactor folder-notes`
  Example: `vulcan config set folder_notes.name <value>`
- `folder_notes.placement` — type: `enum`; target: `shared`; default: `inside`; values: `inside`, `outside`
  Choose whether a folder note lives inside its folder or beside it in the parent folder.
  Preferred command: `vulcan refactor folder-notes`
  Example: `vulcan config set folder_notes.placement <value>`

### Integrations

Named connector profiles and external-content routes: topology, authority, conflict, limit, and scheduling policy.

- `integrations.gitwiki.profiles.<name>` — type: `object`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name> <value>`
- `integrations.gitwiki.profiles.<name>.branch` — type: `string`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.branch` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.branch <value>`
- `integrations.gitwiki.profiles.<name>.commit_message` — type: `string`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.commit_message` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.commit_message <value>`
- `integrations.gitwiki.profiles.<name>.page_names` — type: `enum`; target: `shared|local|device`; default: `verbatim`; values: `verbatim`, `hyphenated`
  Edit `integrations.gitwiki.profiles.<name>.page_names` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.page_names <value>`
- `integrations.gitwiki.profiles.<name>.permissions` — type: `string`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.permissions` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.permissions <value>`
- `integrations.gitwiki.profiles.<name>.push` — type: `boolean`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.push` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.push <value>`
- `integrations.gitwiki.profiles.<name>.query` — type: `string`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.query` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.query <value>`
- `integrations.gitwiki.profiles.<name>.remote_archive` — type: `string`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.remote_archive` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.remote_archive <value>`
- `integrations.gitwiki.profiles.<name>.remote_root` — type: `string`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.remote_root` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.remote_root <value>`
- `integrations.gitwiki.profiles.<name>.repository` — type: `string`; target: `shared|local|device`
  Edit `integrations.gitwiki.profiles.<name>.repository` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.gitwiki.profiles.<name>.repository <value>`
- `integrations.hedgedoc.profiles.<name>` — type: `object`; target: `shared|local|device`
  Edit `integrations.hedgedoc.profiles.<name>` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name> <value>`
- `integrations.hedgedoc.profiles.<name>.attachments` — type: `enum`; target: `shared|local|device`; default: `pull`; values: `off`, `pull`, `both`
  Edit `integrations.hedgedoc.profiles.<name>.attachments` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.attachments <value>`
- `integrations.hedgedoc.profiles.<name>.cookie_env` — type: `string`; target: `shared|local|device`
  Edit `integrations.hedgedoc.profiles.<name>.cookie_env` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.cookie_env <value>`
- `integrations.hedgedoc.profiles.<name>.cookie_store` — type: `boolean`; target: `shared|local|device`; default: `true`
  Edit `integrations.hedgedoc.profiles.<name>.cookie_store` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.cookie_store <value>`
- `integrations.hedgedoc.profiles.<name>.create_permission` — type: `enum`; target: `shared|local|device`; default: `private`; values: `freely`, `editable`, `limited`, `locked`, `protected`, `private`
  Edit `integrations.hedgedoc.profiles.<name>.create_permission` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.create_permission <value>`
- `integrations.hedgedoc.profiles.<name>.create_unbound` — type: `boolean`; target: `shared|local|device`; default: `false`
  Edit `integrations.hedgedoc.profiles.<name>.create_unbound` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.create_unbound <value>`
- `integrations.hedgedoc.profiles.<name>.import_history` — type: `boolean`; target: `shared|local|device`; default: `false`
  Edit `integrations.hedgedoc.profiles.<name>.import_history` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.import_history <value>`
- `integrations.hedgedoc.profiles.<name>.import_tags` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Edit `integrations.hedgedoc.profiles.<name>.import_tags` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.import_tags <value>`
- `integrations.hedgedoc.profiles.<name>.links` — type: `enum`; target: `shared|local|device`; default: `verbatim`; values: `verbatim`, `translate`
  Edit `integrations.hedgedoc.profiles.<name>.links` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.links <value>`
- `integrations.hedgedoc.profiles.<name>.permissions` — type: `string`; target: `shared|local|device`
  Edit `integrations.hedgedoc.profiles.<name>.permissions` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.permissions <value>`
- `integrations.hedgedoc.profiles.<name>.property` — type: `string`; target: `shared|local|device`; default: `hedgedoc`
  Edit `integrations.hedgedoc.profiles.<name>.property` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.property <value>`
- `integrations.hedgedoc.profiles.<name>.query` — type: `string`; target: `shared|local|device`
  Edit `integrations.hedgedoc.profiles.<name>.query` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.query <value>`
- `integrations.hedgedoc.profiles.<name>.remote_metadata` — type: `enum`; target: `shared|local|device`; default: `body`; values: `body`, `managed`
  Edit `integrations.hedgedoc.profiles.<name>.remote_metadata` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.remote_metadata <value>`
- `integrations.hedgedoc.profiles.<name>.server_url` — type: `string`; target: `shared|local|device`
  Edit `integrations.hedgedoc.profiles.<name>.server_url` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.server_url <value>`
- `integrations.hedgedoc.profiles.<name>.timeout_seconds` — type: `integer`; target: `shared|local|device`; default: `30`
  Edit `integrations.hedgedoc.profiles.<name>.timeout_seconds` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.hedgedoc.profiles.<name>.timeout_seconds <value>`
- `integrations.profiles.<name>` — type: `object`; target: `shared|local|device`
  Connector profile for webcal, CalDAV, and CardDAV reference sources: endpoint, user name, credential environment variables, and request limits. The shared config declares the profile; `config.local.toml` adds device-local endpoints and credential references.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.connector` — type: `enum`; target: `shared|local|device`; values: `webcal`, `caldav`, `carddav`
  Connector profile for webcal, CalDAV, and CardDAV reference sources: endpoint, user name, credential environment variables, and request limits. The shared config declares the profile; `config.local.toml` adds device-local endpoints and credential references.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.max_redirects` — type: `integer`; target: `shared|local|device`
  Connector profile for webcal, CalDAV, and CardDAV reference sources: endpoint, user name, credential environment variables, and request limits. The shared config declares the profile; `config.local.toml` adds device-local endpoints and credential references.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.max_retries` — type: `integer`; target: `shared|local|device`
  Connector profile for webcal, CalDAV, and CardDAV reference sources: endpoint, user name, credential environment variables, and request limits. The shared config declares the profile; `config.local.toml` adds device-local endpoints and credential references.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.password_env` — type: `string`; target: `shared|local|device`
  Name of an environment variable holding a secret for this profile. The value itself is never stored in config.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.timeout_seconds` — type: `integer`; target: `shared|local|device`
  Connector profile for webcal, CalDAV, and CardDAV reference sources: endpoint, user name, credential environment variables, and request limits. The shared config declares the profile; `config.local.toml` adds device-local endpoints and credential references.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.token_env` — type: `string`; target: `shared|local|device`
  Name of an environment variable holding a secret for this profile. The value itself is never stored in config.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.url` — type: `string`; target: `shared|local|device`
  Endpoint URL: a feed URL (`https`, `http`, or `webcal`), or a CalDAV/CardDAV collection URL. A URL with credentials in it is ignored in the shared config; put a secret URL in `config.local.toml` or name an environment variable with `url_env`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.url_env` — type: `string`; target: `shared|local|device`
  Name of an environment variable holding a secret for this profile. The value itself is never stored in config.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.profiles.<name>.username` — type: `string`; target: `shared|local|device`
  Connector profile for webcal, CalDAV, and CardDAV reference sources: endpoint, user name, credential environment variables, and request limits. The shared config declares the profile; `config.local.toml` adds device-local endpoints and credential references.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.profiles.team '{ connector = "caldav", url = "https://dav.example.com/calendars/team/" }'`
- `integrations.routes.<name>` — type: `object`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.apply_remote_moves` — type: `boolean`; target: `shared`; default: `false`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.authority` — type: `enum`; target: `shared`; default: `review`; values: `local`, `remote`, `review`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.connector` — type: `enum`; target: `shared`; default: `outline`; values: `outline`, `silverbullet`, `gitwiki`, `hedgedoc`, `webcal`, `caldav`, `carddav`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.depends_on` — type: `array`; target: `shared`; default: `[0 items]`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.direction` — type: `enum`; target: `shared`; default: `mirror`; values: `pull`, `push`, `mirror`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.document_bindings` — type: `object`; target: `shared`; default: `{0 keys}`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.enabled` — type: `boolean`; target: `shared`; default: `true`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.excluded_documents` — type: `array`; target: `shared`; default: `[0 items]`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.local_root` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_age_seconds` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_attachment_bytes` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_attachments` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_changes` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_content_bytes` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_depth` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_documents` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_removals` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_runtime_seconds` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.max_total_attachment_bytes` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.missing_archive` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.missing_policy` — type: `enum`; target: `shared`; default: `retain`; values: `retain`, `archive`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.on_dependency_failure` — type: `enum`; target: `shared`; default: `block`; values: `block`, `continue`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.owner_device` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.poll_max_seconds` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.poll_min_seconds` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.profile` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.push` — type: `enum`; target: `shared`; default: `off`; values: `auto`, `jmap`, `off`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.reminders.mode` — type: `enum`; target: `shared`; default: `none`; values: `none`, `alarms`, `rules`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.reminders.recipients` — type: `array`; target: `shared`; default: `[0 items]`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.reminders.rules` — type: `array`; target: `shared`; default: `[0 items]`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.remote_roots` — type: `array`; target: `shared`; default: `[0 items]`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.schedule` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.shared_bindings` — type: `boolean`; target: `shared`; default: `false`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.stale_attachment_archive` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.stale_attachment_policy` — type: `enum`; target: `shared`; default: `retain`; values: `retain`, `archive`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.task_inbox.after` — type: `enum`; target: `shared`; default: `complete`; values: `complete`, `delete`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.task_inbox.folder` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.webhook_debounce_seconds` — type: `integer`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.routes.<name>.webhook_secret_env` — type: `string`; target: `shared`
  Named external-content route topology, authority, conflict policy, bounds, and schedule interval.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.routes.players '{ profile = "wiki", direction = "mirror", authority = "review", local_root = "Players/Wiki" }'`
- `integrations.silverbullet.profiles.<name>` — type: `object`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name> <value>`
- `integrations.silverbullet.profiles.<name>.max_retries` — type: `integer`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.max_retries` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.max_retries <value>`
- `integrations.silverbullet.profiles.<name>.permissions` — type: `string`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.permissions` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.permissions <value>`
- `integrations.silverbullet.profiles.<name>.query` — type: `string`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.query` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.query <value>`
- `integrations.silverbullet.profiles.<name>.remote_archive` — type: `string`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.remote_archive` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.remote_archive <value>`
- `integrations.silverbullet.profiles.<name>.remote_root` — type: `string`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.remote_root` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.remote_root <value>`
- `integrations.silverbullet.profiles.<name>.space_url` — type: `string`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.space_url` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.space_url <value>`
- `integrations.silverbullet.profiles.<name>.timeout_seconds` — type: `integer`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.timeout_seconds` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.timeout_seconds <value>`
- `integrations.silverbullet.profiles.<name>.token_env` — type: `string`; target: `shared|local|device`
  Edit `integrations.silverbullet.profiles.<name>.token_env` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set integrations.silverbullet.profiles.<name>.token_env <value>`

### Language Check

The language checker `vulcan lint language` asks, and what of each note it checks.

- `language_check.api_key_env` — type: `string`; target: `shared|local|device`; unset by default; example: `LANGUAGETOOL_API_KEY`
  Environment variable holding the LanguageTool API key; the key never appears in config or reports.
  Example: `vulcan config set language_check.api_key_env <value>`
- `language_check.concurrency` — type: `integer`; target: `shared|local|device`; default: `2`
  Requests in flight at once (1 to 16).
  Example: `vulcan config set language_check.concurrency <value>`
- `language_check.dictionary` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Words never reported as misspelled.
  Example: `vulcan config set language_check.dictionary <value>`
- `language_check.dictionary_files` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Vault files with more dictionary words, one per line or as `- word` list items.
  Example: `vulcan config set language_check.dictionary_files <value>`
- `language_check.disabled_categories` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  LanguageTool category ids never reported.
  Example: `vulcan config set language_check.disabled_categories <value>`
- `language_check.disabled_rules` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  LanguageTool rule ids never reported.
  Example: `vulcan config set language_check.disabled_rules <value>`
- `language_check.enabled_categories` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  LanguageTool category ids to turn on.
  Example: `vulcan config set language_check.enabled_categories <value>`
- `language_check.enabled_rules` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  LanguageTool rule ids to turn on.
  Example: `vulcan config set language_check.enabled_rules <value>`
- `language_check.endpoint` — type: `string`; target: `shared|local|device`; unset by default; example: `http://localhost:8081`
  LanguageTool server to ask, such as `http://localhost:8081` for a self-hosted one. No default: nothing is sent anywhere until this is set.
  Example: `vulcan config set language_check.endpoint <value>`
- `language_check.ignore_paths` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Globs over vault paths of notes never checked.
  Example: `vulcan config set language_check.ignore_paths <value>`
- `language_check.ignore_patterns` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Regular expressions whose matches are never checked.
  Example: `vulcan config set language_check.ignore_patterns <value>`
- `language_check.ignore_syntax` — type: `enum`; target: `shared|local|device`; default: `[0 items]`; values: `headings`, `blockquotes`, `tables`, `link_text`, `footnotes`
  Block kinds left unchecked on top of the fixed exclusions: `headings`, `blockquotes`, `tables`, `link_text`, `footnotes`.
  Example: `vulcan config set language_check.ignore_syntax <value>`
- `language_check.language` — type: `string`; target: `shared|local|device`; default: `auto`
  Language code such as `en-US`, or `auto` to let the server detect it per request.
  Example: `vulcan config set language_check.language <value>`
- `language_check.language_property` — type: `string`; target: `shared|local|device`; default: `lang`
  Frontmatter property naming a note's language; empty to ignore.
  Example: `vulcan config set language_check.language_property <value>`
- `language_check.max_note_bytes` — type: `integer`; target: `shared|local|device`; default: `1048576`
  Notes larger than this many bytes are skipped and reported.
  Example: `vulcan config set language_check.max_note_bytes <value>`
- `language_check.max_replacements` — type: `integer`; target: `shared|local|device`; default: `5`
  Replacements kept per diagnostic.
  Example: `vulcan config set language_check.max_replacements <value>`
- `language_check.max_request_chars` — type: `integer`; target: `shared|local|device`; default: `20000`
  Longest request in UTF-16 code units; longer notes are split at paragraph boundaries.
  Example: `vulcan config set language_check.max_request_chars <value>`
- `language_check.max_requests` — type: `integer`; target: `shared|local|device`; default: `1000`
  Most requests one run sends; 0 for no limit.
  Example: `vulcan config set language_check.max_requests <value>`
- `language_check.picky` — type: `boolean`; target: `shared|local|device`; default: `false`
  Use LanguageTool's picky level, with more style and typography rules.
  Example: `vulcan config set language_check.picky <value>`
- `language_check.preferred_variants` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Variants preferred when the language is detected, such as `en-GB` or `de-AT`.
  Example: `vulcan config set language_check.preferred_variants <value>`
- `language_check.profiles.<name>` — type: `object`; target: `shared|local|device`
  A named language-check profile for `vulcan lint language --profile <name>`: any of endpoint, username, api_key_env, language, mother_tongue, preferred_variants, picky, the rule and category lists, dictionary, dictionary_files, ignore_paths, ignore_patterns, and ignore_syntax, replacing the base settings.
  Example: `vulcan config set language_check.profiles.<name> <value>`
- `language_check.profiles.german.language` — type: `string`; target: `shared|local|device`; unset by default; example: `de-DE`
  Edit `language_check.profiles.german.language` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set language_check.profiles.german.language <value>`
- `language_check.property_adapters` — type: `array`; target: `shared|local|device`; default: `[1 item]`
  Plugin note properties read as per-note options; `languagetool` reads `lt-language`, `lt-picky`, `lt-dictionary`, `lt-disabledRules`, and `lt-disabledCategories`.
  Example: `vulcan config set language_check.property_adapters <value>`
- `language_check.retries` — type: `integer`; target: `shared|local|device`; default: `2`
  Further attempts per request after a timeout, connection error, HTTP 429, or server error (at most 5).
  Example: `vulcan config set language_check.retries <value>`
- `language_check.timeout_seconds` — type: `integer`; target: `shared|local|device`; default: `30`
  Seconds one request may take (1 to 600).
  Example: `vulcan config set language_check.timeout_seconds <value>`
- `language_check.username` — type: `string`; target: `shared|local|device`; unset by default; example: `me@example.com`
  Account name for a premium LanguageTool server; sent only together with the API key.
  Example: `vulcan config set language_check.username <value>`

### Link Titles

Which web links `vulcan refactor link-titles` gives page titles and how it fetches them.

- `link_titles.autolinks` — type: `boolean`; target: `shared|local|device`; default: `false`
  Turn `<https://...>` autolinks into titled links too.
  Example: `vulcan config set link_titles.autolinks <value>`
- `link_titles.bare_urls` — type: `boolean`; target: `shared|local|device`; default: `true`
  Turn bare `https://` URLs in text into titled links.
  Example: `vulcan config set link_titles.bare_urls <value>`
- `link_titles.concurrency` — type: `integer`; target: `shared|local|device`; default: `4`
  Title requests in flight at once (1 to 32).
  Example: `vulcan config set link_titles.concurrency <value>`
- `link_titles.exclude` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  URLs never fetched or rewritten: a host (covering its subdomains) or, for an entry containing `://`, a URL prefix.
  Example: `vulcan config set link_titles.exclude <value>`
- `link_titles.max_length` — type: `integer`; target: `shared|local|device`; default: `0`
  Cut titles longer than this many characters and end them in `...`; 0 keeps them whole.
  Example: `vulcan config set link_titles.max_length <value>`
- `link_titles.retries` — type: `integer`; target: `shared|local|device`; default: `1`
  Further attempts after a timeout, connection error, HTTP 429, or server error (at most 5).
  Example: `vulcan config set link_titles.retries <value>`
- `link_titles.timeout_seconds` — type: `integer`; target: `shared|local|device`; default: `10`
  Seconds one title request may take (1 to 300).
  Example: `vulcan config set link_titles.timeout_seconds <value>`

### MCP

How Vulcan's MCP server treats this vault's connections.

- `mcp.confirm_destructive` — type: `boolean`; target: `shared|local|device`; default: `false`
  Ask the person to confirm each destructive MCP tool call (overwrite or delete) through the client's form. Clients that cannot show one (2025 clients, clients without form elicitation) are refused those calls; dry runs are never asked. Off by default, since client approval prompts usually cover them.
  Example: `vulcan config set mcp.confirm_destructive <value>`

### MCP Remote

The named MCP remote this vault describes; devices opt in to serve it from daemon.toml.

- `mcp_remote.ceiling_profile` — type: `string`; target: `shared|local|device`; unset by default; example: `readonly`
  Maximum permission profile for remote connections; must be a built-in (such as `writer`) or defined on the device, so a push cannot widen it. `readonly` when unset.
  Example: `vulcan config set mcp_remote.ceiling_profile <value>`
- `mcp_remote.default_profile` — type: `string`; target: `shared|local|device`; unset by default; example: `readonly`
  Profile preselected on the remote's consent page, within the ceiling. `readonly` when unset.
  Example: `vulcan config set mcp_remote.default_profile <value>`
- `mcp_remote.identity` — type: `string`; target: `shared|local|device`; unset by default; example: `https://me.example.com/`
  IndieAuth identity URL allowed to approve connections. Each device records the identity it accepted; a changed one waits for `vulcan daemon apply --accept-remote <vault>` there.
  Example: `vulcan config set mcp_remote.identity <value>`
- `mcp_remote.public_url` — type: `string`; target: `shared|local|device`; unset by default; example: `https://notes.example.com/mcp`
  Public HTTPS URL of this vault's MCP remote. Devices that opt in serve it; a change applies at their next `vulcan daemon apply`.
  Example: `vulcan config set mcp_remote.public_url <value>`
- `mcp_remote.redirect_hosts` — type: `array`; target: `shared|local|device`; unset by default; example: `[0 items]`
  Hosts OAuth clients may send the authorization to (HTTPS on the host or its subdomains). Empty, the default, allows any valid redirect: HTTPS, loopback http for desktop and command-line clients, or an app scheme; the consent page shows the destination.
  Example: `vulcan config set mcp_remote.redirect_hosts <value>`

### Meta Bind

Meta Bind-compatible INPUT, VIEW, and BUTTON fields bound to note metadata; `vulcan metabind` writes their values.

- `metabind.button_templates` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Button declarations, as objects with an `id`, that `BUTTON[id]` fields in any note can use.
  Example: `vulcan config set metabind.button_templates <value>`
- `metabind.enable_js` — type: `boolean`; target: `shared|local|device`; default: `false`
  Meta Bind's JavaScript switch, imported from the plugin. `meta-bind-js-view` blocks and JavaScript buttons run only in Obsidian.
  Example: `vulcan config set metabind.enable_js <value>`
- `metabind.enabled` — type: `boolean`; target: `shared|local|device`; default: `true`
  Render Meta Bind `INPUT[...]`, `VIEW[...]`, and `BUTTON[...]` fields and `meta-bind*` blocks with the values they bind to. Rendering never writes; `vulcan metabind set` and `vulcan metabind apply` do.
  Example: `vulcan config set metabind.enabled <value>`
- `metabind.excluded_folders` — type: `array`; target: `shared|local|device`; default: `[1 item]`
  Folders whose notes show a notice instead of their fields, such as template folders.
  Example: `vulcan config set metabind.excluded_folders <value>`
- `metabind.ignore_code_block_restrictions` — type: `boolean`; target: `shared|local|device`; default: `false`
  Allow block-only input types (such as `select` and `list`) in inline fields.
  Example: `vulcan config set metabind.ignore_code_block_restrictions <value>`
- `metabind.input_field_templates` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Named input declarations (`name`, `declaration`) used as `INPUT[name][...]`.
  Example: `vulcan config set metabind.input_field_templates <value>`
- `metabind.preferred_date_format` — type: `string`; target: `shared|local|device`; default: `YYYY-MM-DD`
  The format `datePicker` inputs store, in Moment.js tokens.
  Example: `vulcan config set metabind.preferred_date_format <value>`
- `metabind.view_field_display_null_as_empty` — type: `boolean`; target: `shared|local|device`; default: `false`
  Show missing or null values in `text` views as nothing instead of `null`.
  Example: `vulcan config set metabind.view_field_display_null_as_empty <value>`

### Generated Navigation

Waypoint and landmark markers and how generated folder-note tables of contents are built.

- `navigation.exclude` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Regular expressions; files and folders whose vault path matches one are left out of generated trees.
  Example: `vulcan config set navigation.exclude <value>`
- `navigation.export` — type: `enum`; target: `shared|local|device`; default: `source`; values: `source`, `require_current`, `warn`, `regenerate`
  What exports, site builds, and publications do with generated regions: publish them as stored (`source`), refuse stale ones (`require_current`), publish them as stored with a warning for each stale one (`warn`), or publish regenerated regions without writing the source (`regenerate`).
  Example: `vulcan config set navigation.export <value>`
- `navigation.folders_first` — type: `boolean`; target: `shared|local|device`; default: `true`
  List subfolders before the notes of a folder.
  Example: `vulcan config set navigation.folders_first <value>`
- `navigation.include_attachments` — type: `boolean`; target: `shared|local|device`; default: `false`
  List non-Markdown files besides notes and bases.
  Example: `vulcan config set navigation.include_attachments <value>`
- `navigation.include_folder_notes` — type: `boolean`; target: `shared|local|device`; default: `false`
  List folder notes alongside the other notes of their folder.
  Example: `vulcan config set navigation.include_folder_notes <value>`
- `navigation.indent` — type: `enum`; target: `shared|local|device`; default: `tab`; values: `tab`, `spaces`
  Indent nested entries with tabs or spaces.
  Example: `vulcan config set navigation.indent <value>`
- `navigation.indent_width` — type: `integer`; target: `shared|local|device`; default: `2`
  Spaces per level when `indent = "spaces"`.
  Example: `vulcan config set navigation.indent_width <value>`
- `navigation.label` — type: `enum`; target: `shared|local|device`; default: `file_name`; values: `file_name`, `title`, `alias`
  Link text: the file name, the `title` property, or the first alias (falling back to the title, then the file name).
  Example: `vulcan config set navigation.label <value>`
- `navigation.landmark_marker` — type: `string`; target: `shared|local|device`; default: `%% Landmark %%`
  Trigger comment for a landmark: an index that parent waypoints pass through instead of stopping at.
  Example: `vulcan config set navigation.landmark_marker <value>`
- `navigation.link_style` — type: `enum`; target: `shared|local|device`; default: `wikilink`; values: `wikilink`, `markdown`
  Generate `[[wikilinks]]` or relative Markdown links.
  Example: `vulcan config set navigation.link_style <value>`
- `navigation.on_change` — type: `enum`; target: `shared|local|device`; default: `report`; values: `report`, `reconcile`
  When moves leave generated regions stale: `report` them, or `reconcile` them in the same operation (the daemon reconciles after file changes only with `reconcile`).
  Example: `vulcan config set navigation.on_change <value>`
- `navigation.show_enclosing_note` — type: `boolean`; target: `shared|local|device`; default: `false`
  Start the generated tree with the folder of the note that holds it.
  Example: `vulcan config set navigation.show_enclosing_note <value>`
- `navigation.stop_at` — type: `enum`; target: `shared|local|device`; default: `waypoints`; values: `waypoints`, `folder_notes`
  Stop descending into a subfolder at its folder note only when that note is a waypoint (`waypoints`), or at any folder note (`folder_notes`).
  Example: `vulcan config set navigation.stop_at <value>`
- `navigation.waypoint_marker` — type: `string`; target: `shared|local|device`; default: `%% Waypoint %%`
  Trigger comment that turns a folder note into a waypoint; generated trees stop at child waypoints. Must be `%%`-delimited text.
  Example: `vulcan config set navigation.waypoint_marker <value>`

### Notifications

Who receives which kinds of notification on which channels, and when they stay quiet. Channel credentials live in each sending device's `daemon.toml`; see `vulcan help notify`.

- `notifications.devices.<name>` — type: `object`; target: `shared|local|device`
  A device that forwards its sync notices and heartbeats to this vault with a `forward` token (`vulcan vault token create <vault> --forward --device <name>`), by its device name.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.devices.<name> <value>`
- `notifications.devices.<name>.stale_after` — type: `string`; target: `shared|local|device`
  How long the device may go unheard before it is reported, not counting time this daemon's listener was down: a number with `m`, `h` or `d` such as `7d`, or `off`. 3 days when unset; a stale device is reminded weekly.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.devices.<name>.stale_after <value>`
- `notifications.people.<name>` — type: `object`; target: `shared|local|device`
  A person notifications are for, named like their `[hub.humans]` entry when the vault has a hub.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name> <value>`
- `notifications.people.<name>.detail` — type: `object`; target: `shared|local|device`
  How much each channel carries, by channel: `full` (subject and body), `title` (the subject only) or `minimal` (kind and vault). Defaults to `full` for `email` and `title` for `home_assistant`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.detail <value>`
- `notifications.people.<name>.digest_time` — type: `string`; target: `shared|local|device`
  When the daily digest goes out, local time (`HH:MM`); 07:00 when unset.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.digest_time <value>`
- `notifications.people.<name>.email` — type: `string`; target: `shared|local|device`
  The address the email channel sends to.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.email <value>`
- `notifications.people.<name>.home_assistant` — type: `array`; target: `shared|local|device`
  The Home Assistant notify services that reach the person's phones, such as `["mobile_app_pixel"]` (without `notify.`); each notification goes to all of them.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.home_assistant <value>`
- `notifications.people.<name>.home_assistant_users` — type: `array`; target: `shared|local|device`
  The Home Assistant user IDs whose presses on a notification's buttons count as this person's; a press by any other user, automation or client is ignored.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.home_assistant_users <value>`
- `notifications.people.<name>.quiet_hours` — type: `string`; target: `shared|local|device`
  A local range such as `23:00-07:00` (it may wrap midnight) in which everything but `alert` goes without sound. Email is unaffected.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.quiet_hours <value>`
- `notifications.people.<name>.routes` — type: `object`; target: `shared|local|device`
  Kind → channels, such as `sync = ["email"]`. Kinds: `ask`, `message`, `watch`, `reminder`, `digest`, `validation`, `sync`, `route`, `external`; channels: `email`, `home_assistant`. An unrouted kind reaches only the web app.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.routes <value>`
- `notifications.people.<name>.time_zone` — type: `string`; target: `shared|local|device`
  The IANA time zone of `quiet_hours` and `digest_time`, such as `Europe/Berlin`; UTC when unset.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.people.<name>.time_zone <value>`
- `notifications.sender` — type: `string`; target: `shared|local|device`
  The device that sends this vault's digests, validation alerts, task reminders and hub notifications (asks, messages, watched posts; it must hold the hub store): a device ID from `vulcan device show` or a `VULCAN_RUNNER` name, checked as a route's `owner_device` is. Unset, no device sends them. Sync notices go from each device for its own clone, route results from the device that ran the route.
  Preferred command: `vulcan config set`
  Example: `vulcan config set notifications.sender <value>`

### Numerals

Numerals-compatible calculator blocks (```math) and inline calculations, evaluated with the bundled mathjs.

- `numerals.cross_note_references` — type: `boolean`; target: `shared|local|device`; default: `true`
  Allow `[[Note]].property` references to other notes' exposed properties.
  Example: `vulcan config set numerals.cross_note_references <value>`
- `numerals.currency_display` — type: `string`; target: `shared|local|device`; default: `code`
  Show currency results with their `code` (`12.50 USD`) or `symbol` (`$12.50`).
  Example: `vulcan config set numerals.currency_display <value>`
- `numerals.currency_precision` — type: `string`; target: `shared|local|device`; default: `currency-standard`
  Decimals of currency results: `currency-standard` (the currency's minor units, such as 2 for USD and 0 for JPY) or `follow-number-format`.
  Example: `vulcan config set numerals.currency_precision <value>`
- `numerals.custom_currency_code` — type: `string`; target: `shared|local|device`; default: ``
  The ISO 4217 code of `numerals.custom_currency_symbol`.
  Example: `vulcan config set numerals.custom_currency_code <value>`
- `numerals.custom_currency_decimal_places` — type: `integer`; target: `shared|local|device`; default: `2`
  Decimals of the custom currency (0 to 20).
  Example: `vulcan config set numerals.custom_currency_decimal_places <value>`
- `numerals.custom_currency_symbol` — type: `string`; target: `shared|local|device`; default: ``
  An extra currency symbol, used with `numerals.custom_currency_code`.
  Example: `vulcan config set numerals.custom_currency_symbol <value>`
- `numerals.dollar_currency` — type: `string`; target: `shared|local|device`; default: `USD`
  The currency `$` stands for, as an ISO 4217 code.
  Example: `vulcan config set numerals.dollar_currency <value>`
- `numerals.enabled` — type: `boolean`; target: `shared|local|device`; default: `false`
  Render ` ```math ` blocks (and `math-plain`, `math-tex`, `math-highlight`) and inline calculations as the Numerals plugin does. Off by default, since other tools use `math` blocks for LaTeX; `vulcan config import numerals` turns it on.
  Example: `vulcan config set numerals.enabled <value>`
- `numerals.force_all_frontmatter` — type: `boolean`; target: `shared|local|device`; default: `false`
  Expose every frontmatter property to blocks, not only `$`-prefixed ones and those the note's `numerals` property names.
  Example: `vulcan config set numerals.force_all_frontmatter <value>`
- `numerals.hide_emitter_markup` — type: `boolean`; target: `shared|local|device`; default: `true`
  Hide the `=>` markers in shown lines.
  Example: `vulcan config set numerals.hide_emitter_markup <value>`
- `numerals.hide_non_emitters` — type: `boolean`; target: `shared|local|device`; default: `true`
  When a block marks lines with `=>`, show only those lines.
  Example: `vulcan config set numerals.hide_non_emitters <value>`
- `numerals.inline` — type: `boolean`; target: `shared|local|device`; default: `true`
  Evaluate inline calculations such as `` `#: 2 + 2` ``.
  Example: `vulcan config set numerals.inline <value>`
- `numerals.inline_equation_separator` — type: `string`; target: `shared|local|device`; default: ` = `
  Text between the expression and its result for equation triggers.
  Example: `vulcan config set numerals.inline_equation_separator <value>`
- `numerals.inline_equation_trigger` — type: `string`; target: `shared|local|device`; default: `#=:`
  Inline code prefix that shows the expression and its result.
  Example: `vulcan config set numerals.inline_equation_trigger <value>`
- `numerals.inline_result_trigger` — type: `string`; target: `shared|local|device`; default: `#:`
  Inline code prefix that shows only the result.
  Example: `vulcan config set numerals.inline_result_trigger <value>`
- `numerals.inline_tex_equation_trigger` — type: `string`; target: `shared|local|device`; default: `#$=:`
  Inline code prefix that shows the expression and its result as TeX.
  Example: `vulcan config set numerals.inline_tex_equation_trigger <value>`
- `numerals.inline_tex_result_trigger` — type: `string`; target: `shared|local|device`; default: `#$:`
  Inline code prefix that shows the result as TeX.
  Example: `vulcan config set numerals.inline_tex_result_trigger <value>`
- `numerals.number_format` — type: `string`; target: `shared|local|device`; default: `system`
  Result number format: `system` (comma thousands, period decimal), `fixed`, `exponential`, `engineering`, `comma-period`, `period-comma`, `space-comma`, or `indian`. A block can override it with `@format`.
  Example: `vulcan config set numerals.number_format <value>`
- `numerals.render_style` — type: `string`; target: `shared|local|device`; default: `plain`
  How a ` ```math ` block shows its lines: `plain`, `tex` (display math), or `highlight` (plain in Vulcan). The `math-plain`, `math-tex`, and `math-highlight` languages choose a style per block.
  Example: `vulcan config set numerals.render_style <value>`
- `numerals.result_separator` — type: `string`; target: `shared|local|device`; default: ` → `
  Text between a line and its result in plain blocks.
  Example: `vulcan config set numerals.result_separator <value>`
- `numerals.yen_currency` — type: `string`; target: `shared|local|device`; default: `JPY`
  The currency `¥` stands for: `JPY` or `CNY`.
  Example: `vulcan config set numerals.yen_currency <value>`

### Publishing

One-way remote publication profiles and reconciliation settings.

- `publish.outline.profiles.<name>` — type: `object`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.auto_create_collection` — type: `boolean`; target: `shared|local|device`; default: `false`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan outline collections create`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.base_url` — type: `string`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.block_reference_policy` — type: `enum`; target: `shared|local|device`; default: `error`; values: `error`, `plain-text`, `annotated-text`, `custom`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.collection_id` — type: `string`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.collection_title` — type: `string`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.content_transforms` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.excluded_target_policy` — type: `enum`; target: `shared|local|device`; default: `error`; values: `error`, `plain-text`, `annotated-text`, `custom`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.link_transform` — type: `string`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.max_retries` — type: `integer`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.owner_device` — type: `string`; target: `shared`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.page_size` — type: `integer`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.query` — type: `string`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.query_json` — type: `string`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.remove_toc` — type: `boolean`; target: `shared|local|device`; default: `false`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.shared_bindings` — type: `boolean`; target: `shared`; default: `false`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.timeout_seconds` — type: `integer`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`
- `publish.outline.profiles.<name>.token_env` — type: `string`; target: `shared|local|device`
  One-way Outline target, query, credential environment binding, and request limits.
  Preferred command: `vulcan config set`
  Example: `vulcan config set publish.outline.profiles.wiki.base_url '"https://outline.example.com"'`

### Typed Relationships

The registry of relationship types that `@type` alias annotations and frontmatter properties declare.

- `relationships.frontmatter` — type: `enum`; target: `shared|local|device`; default: `independent`; values: `independent`, `mirror`
  Whether frontmatter properties declare relationships on their own (`independent`) or mirror the alias annotations, as the Wikilink Types plugin keeps them (`mirror`, where doctor reports drift between the two).
  Example: `vulcan config set relationships.frontmatter <value>`
- `relationships.types` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  The relationship registry, in order: each entry's `key` is both the `@key` annotation in wikilink aliases and the frontmatter property listing the related notes, with an optional `label` and `description`. Keys hold ASCII letters, digits, `_`, and `-`.
  Example: `vulcan config set relationships.types <value>`

### SilverBullet

Vault folders read as SilverBullet 3.0 spaces, with SilverBullet's link resolution and anchors.

- `silverbullet.routes` — type: `boolean`; target: `shared|local|device`; default: `false`
  Also read the `local_root` of every SilverBullet route as a space folder, mapped onto the space path its profile's `remote_root` names.
  Example: `vulcan config set silverbullet.routes <value>`
- `silverbullet.spaces` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Vault folders read as SilverBullet 3.0 spaces: links in their notes resolve as SilverBullet resolves them (an exact path from the space root, then a case-insensitive name or path-suffix lookup ranked by proximity), `$anchor`, `@offset`, and `@L<line>C<col>` targets are indexed and checked, and disagreements with Obsidian resolution are reported. `""` makes the whole vault one space. Notes outside these folders keep Obsidian semantics.
  Example: `vulcan config set silverbullet.spaces <value>`

### Static Site

Static-site publication profiles, filters, route policies, and theme assets.

- `site.profiles.<name>` — type: `object`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public '{}'`
- `site.profiles.<name>.asset_policy.include_folders` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.asset_policy.mode` — type: `enum`; target: `shared|local|device`; values: `copy_referenced`, `error_on_missing`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.backlinks` — type: `boolean`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.base_url` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.content_transforms` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.dataview_js` — type: `enum`; target: `shared|local|device`; values: `off`, `static`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.deploy_path` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.exclude_folders` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.exclude_paths` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.exclude_tags` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.extra_css` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.extra_js` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.favicon` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.graph` — type: `boolean`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.home` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.include_folders` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.include_paths` — type: `array`; target: `shared|local|device`; default: `[0 items]`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.include_query` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.include_query_json` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.language` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.link_policy` — type: `enum`; target: `shared|local|device`; values: `error`, `warn`, `drop_link`, `render_plain_text`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.logo` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.output_dir` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.page_title_template` — type: `string`; target: `shared|local|device`
  Template for the HTML `<title>` tag on built pages. Supported placeholders: `{page}`, `{site}`, and `{profile}`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.page_title_template '"{site} :: {page}"'`
- `site.profiles.<name>.raw_html` — type: `enum`; target: `shared|local|device`; values: `passthrough`, `sanitize`, `strip`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.rss` — type: `boolean`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.search` — type: `boolean`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.theme` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`
- `site.profiles.<name>.title` — type: `string`; target: `shared|local|device`
  Static-site publication profile metadata, publish filters, theme assets, and route policy settings.
  Preferred command: `vulcan config set`
  Example: `vulcan config set site.profiles.public.title '"Public Notes"'`

### Sites

Named reader-facing sites of the vault: the folder and notes each shows, its home and title. The live web app scopes its explorer, search, graph, tags and properties to the current site.

- `sites.<name>` — type: `object`; target: `shared`
  A named reader-facing site of the vault. Defined in the shared config only; every vault also has the implicit site `all`. Coexists with the static builder's `[site.profiles]` for now.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.active_attachments` — type: `boolean`; target: `shared`; default: `false`
  Publish SVG and HTML attachments for direct opening instead of only as images. Parsed, not used yet.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.css` — type: `array`; target: `shared`; default: `[0 items]`
  Extra stylesheets for the site, vault-relative. Parsed and checked, not used yet (static mode).
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.dataview_js` — type: `enum`; target: `shared`; values: `off`, `static`, `on`
  DataviewJS in the site's pages: `off`, `static`, or `on`. Parsed and checked, not used yet (static mode).
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.home` — type: `string`; target: `shared`
  The note the site opens on, relative to the root (`.md` may be left out). Unset or unreadable: `index.md`, `README.md` or `Home.md` in the root, else the root's folder page.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.lang` — type: `string`; target: `shared`
  The site's language tag, such as `en`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.outside_links` — type: `enum`; target: `shared`; default: `redact`; values: `redact`, `text`
  How static output shows links to notes that are not pages: `redact` (drop the title too) or `text`. The live app opens them under `all` instead. Not used yet.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.permissions` — type: `string`; target: `shared`
  The permission profile that caps static builds and anonymous readers of the site. Parsed and checked, but not used by the live app yet: signed-in readers read through their own profile.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.properties.hide` — type: `array`; target: `shared`; default: `[0 items]`
  Properties a note's page does not show. Display only, not access control: the note's frontmatter, property listings and search still carry them; hide a value from a reader with a permission profile.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.properties.show` — type: `array`; target: `shared`; default: `[0 items]`
  Properties a note's page shows, in this order; empty shows all but `hide`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.publish.base_url` — type: `string`; target: `shared|local|device`
  Static target: the site's public http(s) URL. A device may override it. Not used yet.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.publish.deploy_path` — type: `string`; target: `shared|local|device`
  Static target: the path the site is deployed under, starting with `/`. A device may override it. Not used yet.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.publish.output_dir` — type: `string`; target: `shared|local|device`
  Static target: where a build writes the site. A device may override it. Not used yet.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.remote_images` — type: `boolean`; target: `shared`; default: `false`
  Load `http(s)` images in the site's notes. Parsed, not used yet.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.root` — type: `string`; target: `shared`
  The folder the site shows (vault-relative; empty for the whole vault). The live app's explorer, search, graph, tags and properties list only notes under it.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.selection` — type: `object`; target: `shared`
  Which notes under the root are the site's pages, as a selection plan (`clauses`, `exclusions`, `max_nodes`); unset means all of them. Without `clauses` it starts from every note and removes the exclusions, e.g. `{ exclusions = { query = "from notes where tags contains draft" } }`. Evaluated per reader, under their own permission profile.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.<name>.title` — type: `string`; target: `shared`
  The site's title, shown in the site switcher and in outside-the-site banners.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.wiki '{ root = "wiki", home = "Home", title = "Grimoire" }'`
- `sites.default` — type: `string`; target: `shared|local|device`
  The site the live web app opens (`all`, the whole vault, when unset). A device may override it with `site = "…"` on the vault's `[[vault]]` entry in `daemon.toml` or in `config.local.toml`.
  Preferred command: `vulcan config set`
  Example: `vulcan config set sites.default '"wiki"'`

### Synchronization

How Git sync integrates and publishes the checked-out branch, the device backup, and daemon polling.

- `sync.branch_pull` — type: `enum`; target: `shared|local|device`; unset by default; example: `git`; values: `git: follow each device's pull.rebase/pull.ff`, `ff-only`, `merge`, `rebase`, `guarded-rebase: rebase only commits nothing else builds on`
  How sync reconciles the checked-out branch with its upstream: `git` (default) follows each device's `pull.rebase`/`pull.ff` settings; `ff-only`, `merge`, or `rebase` fixes the strategy for every device, and `guarded-rebase` rebases only when the replayed commits are on no other branch, tag, remote-tracking ref, or worktree and include no merges, pausing otherwise. Set it in the shared config so it travels with the repository.
  Example: `vulcan config set sync.branch_pull <value>`
- `sync.branch_push` — type: `boolean`; target: `shared|local|device`; unset by default; example: `true`
  Edit `sync.branch_push` in `.vulcan/config.toml` or `.vulcan/config.local.toml`.
  Example: `vulcan config set sync.branch_push <value>`
- `sync.mirror_device_backup` — type: `boolean`; target: `shared|local|device`; unset by default; example: `false`
  Also push this device's backup ref to every mirror, as the primary remote holds it after the cycle: fast-forward only, never forced. Needs `sync.publish_device_backup`; off by default, so uncommitted text reaches no mirror.
  Example: `vulcan config set sync.mirror_device_backup <value>`
- `sync.mirror_tags` — type: `boolean`; target: `shared|local|device`; unset by default; example: `false`
  Also create on every mirror the tags the primary remote has, fetched into a private namespace each cycle. A tag the mirror holds at another object is refused, never moved, and tags are never deleted. Local-only tags, such as Git snapshots, and `checkpoint/*` tags are never mirrored. Off by default.
  Example: `vulcan config set sync.mirror_tags <value>`
- `sync.mirrors` — type: `array`; target: `shared|local|device`; unset by default; example: `[0 items]`
  Git remotes of this clone (`git remote add <name> <url>`) that receive the branch tip the primary remote has after each healthy cycle: fast-forward only, never forced, and never commits the primary lacks. A failing mirror is reported without failing the cycle. Set it in the local config, since remote names belong to each clone.
  Example: `vulcan config set sync.mirrors <value>`
- `sync.poll_max_seconds` — type: `integer`; target: `shared|local|device`; unset by default; example: `900`
  Longest interval, in seconds, between the daemon's remote checks of an idle wiki (default 900). Each quiet check doubles the interval up to this ceiling.
  Example: `vulcan config set sync.poll_max_seconds <value>`
- `sync.poll_min_seconds` — type: `integer`; target: `shared|local|device`; unset by default; example: `15`
  Shortest interval, in seconds, between the daemon's remote checks of an active wiki (default 15, never below 5). Activity resets polling to this interval.
  Example: `vulcan config set sync.poll_min_seconds <value>`
- `sync.publish_device_backup` — type: `boolean`; target: `shared|local|device`; unset by default; example: `false`
  Also push this device's safety snapshot of uncommitted edits to its private remote branch. Off by default, so uncommitted text never leaves the device.
  Example: `vulcan config set sync.publish_device_backup <value>`
