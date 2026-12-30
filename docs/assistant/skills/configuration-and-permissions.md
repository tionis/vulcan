---
name: configuration-and-permissions
description: Configure Vulcan safely, manage device-local wiki registrations and groups, inspect settings, manage permission profiles, schedule vault jobs, and understand trust boundaries. Use when the user asks about registered vaults, daemon.toml, setting up a device (`daemon plan`/`apply`), config, permissions, profiles, access control, sandboxing, trust, scheduled or recurring jobs, the Telegram chat bot, notifications by email or Home Assistant, setup, or why a command/tool is denied.
version: 66
tools:
  - config_get
  - config_get
  - config_set
  - config_list
  - trust
  - help
metadata:
  vulcan:
    managed: true
require_confirmation: false
---

# Configuration and Permissions

## When to Use This Skill

Use this skill when a task changes Vulcan settings, explains effective configuration, adjusts
permission profiles, or diagnoses permission and trust failures.

## Recommended Flow

1. Inspect before editing: `vulcan config show`, `vulcan config get <key>`, or `vulcan config list`.
2. Prefer dedicated config subcommands over manual TOML edits.
3. Use `--target local` for machine-specific secrets, paths, or credentials.
4. Use permission profiles to narrow assistant/MCP authority instead of relying on prompt text. A profile's `hub = { access = "none"|"read"|"post", topics = [...], address = [...], urgent = false, choices = false, asks = true, ask_permission = false }` bounds the vault's agent hub (`urgent = true` lets it send urgent posts, which wake people in quiet hours; grant it sparingly; `choices = true` lets it offer answer buttons on questions; `asks = false` stops it making asks; `ask_permission = true` lets it ask people for permission to act, so grant it only to agents whose actions need consent), which `[hub]` declares in the shared config (topics, kinds, humans, roles, limits; describe list-form roles in `[hub.role_descriptions]` when devices on older Vulcan versions sync the vault, since they fail on `[hub.roles.<role>]` tables); the stream backend `[hub.store]` and its token variable are device-local (`--target local`) and ignored in the shared file, as is `[hub.remote]` (`url`, `token_env`, `vault`), which sends this device's `vulcan hub` commands and local stdio MCP hub tools to another device's listener. `[hub.limits]` sets `posts_per_hour`, `human_posts_per_hour`, `urgent_per_hour`, `agent_only_streak`, `open_asks` (per asker and addressee), `pending_timers` and `min_timer_delay_minutes` (defaults 120, 12, 2, 8, 5, 5, 5); raise them when several agents share one grant. `[hub] open_reading = true` gives every connection a read-only view of every direct thread (inbox, posting and subscribing unchanged); set it only on a hub whose agents are all the operator's own. `[hub.webhooks] allowed_hosts` (`host` or `*.<domain>`) bounds where agents' doorbell webhooks may point; `[hub.reminders]` (`enabled`, `field`, `recipients`, `catch_up_window`) posts due reminders of tasks for agents to hub addresses. `vulcan hub topics|inbox|post|thread|subscribe` reads, posts and subscribes from the terminal, as `cli@<device>` or `--as-human <name>`; the store may also sit in the vault's `[vault.config.hub.store]` in `daemon.toml`. `read` lists `inbox`, `thread` and `subscribe`, `post` adds `post`, `upload` and the ask tools. When a client registers again or a device is renamed, `vulcan mcp connections rebind <new-id> --to <old-id> [--revoke-old] --dry-run` lets the new connection answer and read what the old one could (its asks and direct threads); `unbind <id>` reverses it. How posts reach people (web UI, Telegram, webhooks) and agents (SSE, the Claude Code channel) is in `vulcan help agent-hub`.
   Over MCP, the admin tools (`index_scan`, `config_get`, `config_set`, `graph_communities`, `link_suggestions`, `link_suggestion_resolve`, `changeset_*`, `sync_*`) are listed only under profiles with `admin_tools = true` (built in: `maintainer`, `unrestricted`); when a connection lacks one of them but has the permission it needs, the profile needs `admin_tools = true` (`vulcan config permissions profile set <name> admin_tools true`). The CLI is unaffected.
5. Check trust separately from permissions when JS, plugins, or skill command tools fail to run.
   Sites (`[sites.<name>]`: `root`, `home`, `title`, `selection`, `properties.show|hide`) scope what the live web app shows; they never widen or replace a permission profile, which still bounds every read, so restrict readers with profiles and use sites for navigation. Define them in the shared `.vulcan/config.toml`; a device may only pick `[sites] default` (in `config.local.toml`, or `site = "<name>"` on the vault's `[[vault]]` entry in `daemon.toml`) and set a defined site's `publish` keys. They coexist with the static-build `[site.profiles.*]`. An invalid site is dropped, a device default naming no shared site is ignored, and an unknown shared default falls back to `all`; the config diagnostics say which, and `vulcan doctor` reports roots without notes, homes that are no note and selections naming no single note. `properties.hide` is display only, not access control.
6. Preview Obsidian migration with `vulcan config import <source> --preview` or `vulcan config import --all --preview`. Importers apply only settings actually present in the source; unsupported values are reported as skipped without blocking valid sibling settings. Review skipped and lossy mappings before applying. Folder-note structure is shared repository state, so its importer rejects a local target. TaskNotes import also converts a recognized generated mdbase 0.2 collection/type pair to 0.3 and disables `enableMdbaseSpec` in TaskNotes while preserving all other plugin settings. The converted `scheduled` and `due` fields accept a date or a TaskNotes time such as `2026-11-08T12:00`, and rerunning the import widens a type converted by an older Vulcan that still rejects times; confirm those control-file changes in the preview before applying.
7. Use `vulcan vault clone/add/list/show/set/remove` for device-local wiki setup and registration. Registration is optional; `add`, `set`, and `remove` do not initialize, synchronize, or delete the materialized vault, while `clone` explicitly creates a new Git worktree before registering it. Existing registrations default to `knowledge`; choose `--profile files-only` for a full working tree without knowledge services, or `--no-sync` to register without a file-tree sync backend (the default for a directory that is not a Git repository). Change the backend of an existing registration with `vault set <id> --sync-backend git|--no-sync` rather than removing and re-adding it, which drops its tokens and `--serve-remote` opt-in. Profile and full-materialization metadata are device-local. `vulcan vault recover-git` is the narrow repair path for a registered missing detached Git directory and preserves the existing materialized vault before fetching.
   Once registered, any command can select the vault by ID from any directory with global `--vault <id>` (or `VULCAN_VAULT`); `--root <dir>` selects an unregistered vault by its root directory, and `-C <dir>` runs as if started in that directory.
8. Use `vulcan sync pause/resume [<wiki>]` for the registration's device-local automatic-sync switch; omission resolves the currently selected registered vault.
9. Git sync moves only commits. Its settings are `sync.branch_pull`, `sync.branch_push`, and `sync.publish_device_backup` (plus the polling keys below). `sync.worktree` is obsolete: `"none"` is accepted as a no-op, and settings from the removed whole-worktree mode are ignored with a config diagnostic; remove them rather than tuning them.
10. Use `vulcan daemon config show` for process-owned settings. Preview `set-bind`, `set-agent resolution|semantic --base-url <url> --model <model> [--api-key-env <name>]`, `set-conflict-worker --wiki <id> ...`, or the corresponding clear commands with `--dry-run` before applying them; in text output every `daemon config` change prints the diff of `daemon.toml` it makes (or would make, under `--dry-run`), and `--output json` prints the resulting configuration. Restart the daemon after changing provider or worker configuration; startup reads any named credential from the inherited environment or the protected device-local `daemon.env`, with inherited values taking precedence, and capabilities advertise only providers that were constructed successfully. A named credential that is not set leaves that provider unavailable without stopping the daemon: workers needing it appear as `disabled` with a `disabled_reason` in `vulcan daemon status`, so check there when unattended resolution or semantic commits are not running. The conflict worker requires the resolution provider and at least one explicit wiki, and its status is device-local under `daemon conflict-status`.
11. Use `vulcan daemon companion --output json` for non-secret local-client connection metadata. `--reveal-token` is an explicit bearer-authority transfer and its output belongs only in device-local client storage, never shared configuration or synchronized plugin data.
12. The reference Obsidian companion requires Obsidian 1.11.4+ and stores the bearer token through native `SecretStorage`; its ordinary plugin data contains only allowlisted non-secret endpoint/wiki/trigger preferences. Keep the daemon loopback-only and use the registration's permission profile as the authority boundary.
13. Preview companion installation with `vulcan daemon companion install [<wiki>] --dry-run`, then apply after checking the registered vault and managed files. First install seeds only the non-secret endpoint/wiki preferences; upgrades preserve `data.json`, and pairing still requires the explicit token handoff into Obsidian `SecretStorage`.
14. Scheduled jobs live in shared `.vulcan/config.toml` under `[[schedules.jobs]]` (`[schedules] version = 1`); a `[schedules]` table in `config.local.toml` is ignored. Each job names a built-in `target` (`scan`, `batch-commit`, or `integration-route` with `input = { route = "<name>" }`, which runs that integration route unattended on exactly one node, the route's `owner_device`), the exact device IDs in `nodes` that run it (from `vulcan device show`), a `trigger` (`every = "15m"` or `cron = "..."` with a required IANA `timezone`), and an `authority` permission profile. Check with `vulcan schedule list` (where each job runs, whether it is authorized, next and last runs), preview a run with `vulcan schedule run <id> --dry-run`, and toggle with `vulcan schedule enable|disable <id> --dry-run` first. The daemon runs due jobs; `vulcan schedule run <id>` runs one now without it. A device can require signed job definitions (trusted-commit): check `vulcan schedule trust status` (policy, checkpoint, and each job's state such as `authorized` or `unsigned-change`). Under it, jobs come from the signed commit, so an edit to `[[schedules.jobs]]`, `[git]`, an `integration-route` job's route table, connector profile, or route permission profiles, or a policy hook or link transform script those name only takes effect once the user commits and signs it; an unsigned commit that changes one blocks the job. Trusted runs read scripts from the signed commit, so a hook or transform that is not committed makes the run fail; one outside the vault, or a route whose `connector` Vulcan cannot bind, shows the job as `unbound` and it never runs until fixed.
15. For interactive Templater creation-rule setup, use `vulcan config edit`: its structured folder and regex rule editors can add/remove rows, and folder fields suggest current vault directories without rejecting manually entered paths.
16. How often the daemon checks a Git wiki's remote is vault configuration:
    `sync.poll_min_seconds` (default 15, floor 5) after activity and `sync.poll_max_seconds`
    (default 900) when idle, in shared `.vulcan/config.toml` or a device's
    `.vulcan/config.local.toml`. There is no forge-side setup. `sync.mirrors` lists Git remotes of
    the clone that receive the branch after each healthy cycle; set it in
    `.vulcan/config.local.toml`, since remote names belong to each clone.
17. Operational sync alerts are a separate daemon-owned concern. Warning/error logs are always on.
    Preview `vulcan daemon config set-notifications --desktop true --dry-run`, apply it, and restart
    the daemon to opt into native desktop delivery. This setting contains no credential and a
    desktop delivery failure never changes the retained sync result. Enabling it reconciles the
    current retained terminal job into the durable alert ledger once; successful delivery prevents
    repeat alerts on later restarts.
18. Add remote alerts with `daemon config set-notification-webhook <name> --url <url>
    --format json|ntfy [--token-env <name>] [--secret-env <name>] [--event <kind>]... [--hub-human <name>] --dry-run`
    (`--hub-human` delivers that agent-hub person's posts in vaults whose person lists
    `webhook:<sink name>` in `delivery`),
    or an absolute shell-free local bridge with
    `set-notification-command <name> --program <path> [--arg <literal>]... [--event <kind>]... --dry-run`.
    Sinks get sync alerts by default; `--event integration_route_completed` and
    `--event integration_route_failed` subscribe them to finished live integration route runs,
    and `--secret-env` signs webhook deliveries with a `Vulcan-Signature` HMAC header. Restart after
    applying configuration and inspect the secret-minimal queue with `daemon alert-status`. Remove
    either kind with `daemon config remove-notification-sink <name> --dry-run`.
    Notifications for people by email and Home Assistant are a separate pipeline (`vulcan help
    notifications`): who receives which kinds (`sync`, `route`, `validation`, `digest`,
    `reminder`, the hub's `ask`, `message`, `watch`, and `external`) on which channels (`email`,
    `home_assistant`), with quiet hours, lives in the shared `[notifications]` (`sender` names the
    device sending digests, validation problems, task reminders and hub notifications, which must
    be the hub host; a person routing a hub kind no longer gets it from the Telegram bot;
    `[notifications.people.<name>]`, named like the `[hub.humans]` entry, holds `email`, `home_assistant` (notify
    services such as `mobile_app_pixel`), `home_assistant_users` (the HA user IDs whose button
    presses count), `time_zone`, `quiet_hours`, `digest_time`, `detail`, and `routes`). Channel
    credentials live only in the sending device's `daemon.toml`: `[notifications.email]` (`host`,
    `port` 465 or 587, `username` or `username_env`, `password_env`, `from`) and
    `[notifications.home_assistant]` (`url`, `token_env`, default `VULCAN_HA_TOKEN`, an admin
    token; `allow_permission`), with the secrets in `daemon.env`;
    never put SMTP or HA credentials in the vault config, and never set `allow_permission` unless the user asks for
    Allow on permission asks. Calendar reminders name their `recipients` by person. Check with
    `vulcan notify status [--probe]`, preview a mail with
    `vulcan notify test --person <name> --dry-run` (add `--channel home_assistant` for a push),
    send one sample without `--dry-run` only when the user asks, and read `vulcan doctor`'s
    `notification-config` and `notify-*` findings. `notify status` also lists hub mutes set from
    Mute buttons; end one only when the user asks, with
    `vulcan notify unmute --person <name> --thread <id>|--sender <sender>|--all --dry-run` first.
    Restart the daemon after changing either channel. Other services (Alertmanager, n8n) send
    `external` notifications to `POST <endpoint>/notify/<vault>` on the MCP listener with a token
    from `vulcan vault token create <wiki> --notify --person <name> --label <source> [--may-alert]
    [--per-hour <n>] --dry-run` first; it reaches nothing else, the person must route `external`,
    and without `--may-alert` its notifications are capped at `notify`. The daemon's loopback
    `GET /health` (`notify`) and `GET /metrics` report the outbox for monitoring.
19. Read `vulcan help mcp-remotes` and manage hosted-client MCP exposure with `vulcan mcp remote init/list/show/set/run/remove`.
    Definitions live in device-global daemon configuration and reference registered wikis plus
    vault-defined permission profiles; they never live in synced `.vulcan/config.toml`. Inspect and
    revoke the separate durable approval state with `vulcan mcp connections list/show/revoke`.
    `vulcan daemon start --detach` hosts configured remotes. Stop the remote before `remote set`
    or `remote remove`, then restart the daemon. Use `remote set --add-wiki <id>`, `--wiki <id>`
    for vault-specific policy changes, or `--remove-wiki <id>` to revoke one vault's grants.
    Named issuer/client credentials use device-local SecretStore references, not local vault
    config. Stop legacy remotes and preview `remote migrate-credentials <name> --dry-run` before
    applying; never replace keys or delete fingerprint receipts to bypass a custody failure.
20. The Telegram chat bot is device-local daemon configuration, run by one device per bot token.
    Preview `vulcan daemon config set-telegram-bot [--token-env NAME] --dry-run`, then apply it.
    Ask the user to put the token in that variable in `~/.config/vulcan/daemon.env` (mode 0600)
    themselves; never write, echo, or store the token. Allow a user with
    `daemon config set-bot-user <telegram-id> --wiki <id> [--default-wiki <id>] [--profile <name>] [--reminders] [--alerts] [--digest HH:MM] [--hub-human <name>] [--quiet-hours HH:MM-HH:MM] --dry-run`
    (the command replaces the user's whole entry, so repeat every flag they should keep; `--alerts`
    sends sync failures and conflicts and needs a daemon restart when it is the first, and also
    reports notes that newly fail mdbase validation,
    `--digest` sends one morning message across the user's vaults: overdue, today's and this
    week's tasks, today's schedule and reminders, yesterday's completions and captures, and the inbox count, marking tasks postponed again and again;
    the bot's `/agenda [day]` sends it on demand; `--hub-human <name>` delivers that agent-hub
    person's posts in vaults whose `[hub.humans.<name>] delivery` lists `telegram`, and the user's
    replies post in the thread as them, which needs a profile with `hub = "post"`; the same
    mapping gives them `/post`, `/inbox` and `/hub` in the chat; the person's
    own `[hub.humans.<name>] profile` bounds them too, and vaults using `[hub.remote]` are not
    served by the bot):
    the profile defaults to `readonly` and must stay within each wiki registration's permissions
    profile, so grant writes with a narrow device-local profile rather than `unrestricted`.
    Restart the daemon, then check `vulcan daemon bot-status`: it shows whether the token
    variable is set, the service state (`conflict` means another device polls the same bot), and
    ignored sender ids, which is how a user finds their numeric id after messaging the bot.
    Follow its `hints` (JSON) or `Hint:` lines first; they name the fix for a missing token,
    a second polling device, a stopped daemon, or state left behind after the bot moved.
    Voice transcription is opt-in device config: `vulcan daemon config set-transcription
    --base-url <OpenAI-compatible /v1 URL> --model <name> [--api-key-env VAR] [--language de]`;
    the key lives only in the environment or `daemon.env`, and voice is sent to that service, so
    confirm the provider with the user first.
    Remove access with `remove-bot-user <id>` or `clear-telegram-bot`. Per-vault capture targets
    live in shared `[bot]` config (`default_capture = "inbox" | "daily"`,
    `task_target = "tasknotes" | "inline"`, `attachment_folder` for photos and files sent to the
    bot, `hub_transcription = true` to transcribe voice messages people send into hub threads,
    which sends them to the device's transcription service, so confirm with the user). `docs/guide/chat-bot.md` is the user-facing setup guide, including a narrow
    `bot-capture` profile example.

## Guardrails

- Device-key transport policy, known forge hosts, and the default route for routable reads (`[client] route`: direct, daemon, or auto) live in the device-global `device.toml` (`vulcan device config show|set-transport|set-forge|remove-forge|set-route|clear-route`), never in vault config. It holds only non-secret values: an OAuth client ID is public, and a token is named by environment variable, never stored.
- Do not put private credentials in shared `.vulcan/config.toml`; use local config or environment variables.
- A scheduled job's `authority` must stay within the device's ceiling for the vault (the registration's permission profile); a job asking for more fails authorization rather than running with less. That ceiling profile resolves only from built-ins and device-local `.vulcan/config.local.toml`, never from shared `.vulcan/config.toml`, so editing a shared profile cannot raise it. Do not widen a registration's profile just to let a job run, and do not list a device in `nodes` unless the user wants that device to run the job. When moving a job between devices, tell the user that an offline old device keeps running it until it syncs, and check `vulcan schedule list` there before claiming the handover is done. Missed runs coalesce into one, and runs never overlap, so do not add duplicate jobs to "catch up". Never sign commits, run `vulcan schedule trust enable|accept|disable`, or edit the allowed-signers file on the user's behalf: these are the user's own trust decisions. Preview them with `--dry-run` and let the user run them.
- `daemon.toml` holds only owner intent and may be edited by hand; CLI commands keep its comments and formatting. Vulcan keeps the identities it generates for vaults and named remotes in `daemon.identities.toml` beside it. Never edit that file or copy it to another device: API tokens, scan state, and OAuth grants refer to those identities. `vault remove`, `mcp remote remove`, and deleting an entry by hand all keep the identity as drift, so adding or declaring the entry again restores its tokens and grants; `vault remove --forget` or `daemon apply --prune` discards it. To move a vault use `vault set <id> --path <dir>`, and to rename one `vault set <id> --id <new-id>`; never remove and re-add for either.
- `daemon.toml` may define device-global `[permissions.profiles.<name>]`, valid as device ceilings for every vault (named remotes, API tokens, schedules), and a `[[vault]]` entry may carry a `config` table with the schema of that vault's `.vulcan/config.local.toml`; vault paths may start with `~`. Both apply to direct CLI runs too. Keep each setting in one place: a key set differently there and in `config.local.toml` is reported, `config.local.toml` wins for settings, and a profile defined differently in both makes every device ceiling for that vault unavailable until fixed. Write there with `config set|unset --target device` or `config permissions profile create|set|delete --target device`; move existing local settings with `config permissions profile move <name>` (one profile) or `config local move` (the whole `config.local.toml`), previewing with `--dry-run`. `config list` reports such values with source `device_override`. A top-level `[embedding]` in `daemon.toml` is the device-wide default for every vault (source `device_default`, written with `config set embedding.<key> --target device-wide`); a vault's entry and `config.local.toml` override it. An untrusted synced config keeps its embedding `model`, `cache_key`, `normalized` and limits but drops `provider`, `base_url` and `api_key_env`, and its embedding settings apply only once the device supplies an endpoint. A `[[vault]]` entry may name a Git `source`; `vulcan daemon plan` shows what the device lacks (exit 0 nothing, 2 pending, 1 error) and `vulcan daemon apply` stores identities, clones missing vaults and installs or restarts the daemon. Use `--dry-run` first. `--prune` removes undeclared Vulcan state (never vault files); do not pass it unless the user asked to clean up. To try a configuration under another `XDG_CONFIG_HOME` (a test device), pass `--no-service` to `plan` and `apply` and start that daemon with `vulcan daemon start`; without it apply refuses, because systemd's `vulcan-daemon.service` belongs to the usual configuration. When `daemon.toml` has `managed_by`, edit that tool's source instead of the file (`vulcan help device-config`).
- Never put a provider key in `daemon.toml` or a CLI argument. `daemon config set-agent --api-key-env` accepts the environment-variable name only. For an installed Linux/macOS service, use a mode-`0600` `$XDG_CONFIG_HOME/vulcan/daemon.env` containing literal `NAME=value` records when ordinary environment inheritance is unavailable; never put this file in a vault.
- Notification webhooks follow the same credential rule: store only `--token-env <name>` in
  `daemon.toml`. URLs must use HTTPS (loopback HTTP is accepted for local bridges) and cannot carry
  credentials, query strings, or fragments. Do not use a secret-as-topic URL; use an authenticated
  endpoint. Each webhook delivery must pass the affected wiki profile's network policy. Command
  adapters require execute permission, use an absolute executable and literal argument vector,
  receive the bounded event on stdin, and never invoke a shell. Do not place credentials in adapter
  arguments.
- Never copy a revealed companion token into vault content, `.obsidian/plugins/*/data.json`, logs, shell history, or source control.
- A permission profile can also describe a publication audience. Its optional `[permissions.profiles.<name>.publication]` table (`require_tags`, `forbid_tags`, `forbid_callouts`, `forbid_comments`, `embeds_within_selection`, `links_within_selection`, and `forbid_queries`, query-DSL rules such as `{ query = 'from notes where canon = "idea"', reason = "..." }` that refuse every selected note they match) is the publication gate for Outline profiles, export profiles, and routes bound with `permissions = "<name>"`, and `vulcan doctor` reports the same rules under `audience`. The table never changes what the profile can read, so the same profile can serve a player assistant over MCP. Tag rules match nested tags (`audience/players/...`). Profiles with a `policy_hook` cannot be bound to a publication. To publish less, narrow the profile or its rules; never widen a bound profile, remove a `rating/explicit` deny, or switch to `unrestricted` to get a gated publication through.
- Keep assistant-facing profiles narrow. Add only the read/write/network/execute capabilities required by the workflow.
- `destructive = "allow"` is what lets a profile replace whole notes, delete notes, overwrite files, or abandon changesets; `write` alone covers create, append and patch. Leave it denied for agents that should only add to the vault; "requires destructive access" errors mean exactly this.
- `browser_cookies = "allow"` lets a profile read a web browser's cookie store for an asset credential profile with a `browser` source. It is separate from `network` and denied in every built-in profile except `unrestricted`; never grant it to an agent profile unless the person asks for authenticated localization with their browser session.
- `sources = { read = ["team"] }` names the calendar and contact sources (webcal, CalDAV, CardDAV routes) a profile may see; only `unrestricted` sees every source and every other profile sees none. To give an MCP remote or the chat digest a calendar, add the source to that profile's `sources.read` deliberately; never widen a remote's profile to `unrestricted` for it.
- A skill command can narrow authority with `permission_profile`; it cannot widen the caller's profile.
- Managed mdbase writes can require scope-complete read access for uniqueness and incoming link constraints declared by other types, even when editing an untyped note. `permission_denied` does not imply that a hidden conflicting record exists. Do not probe hidden paths, silently borrow an unrestricted grant, or bypass validation with a raw edit; request an explicit authorized grant change if needed.
- A profile that may write anywhere reads the mdbase controls (`mdbase.yaml`, `mdbase.lock.yaml`, the type and contract folders, and referenced schemas) implicitly for routing and validation, even where its read `allow` list stops, so a folder-scoped writer needs no control grants. It still cannot list or `note get` those files. An explicit `folder:` or `note:` read deny on a control wins and refuses mdbase-governed writes with "permission denied for required mdbase controls"; tag denies do not apply to controls. Read-only profiles get no implicit control reads. Dynamic-policy profiles still fail closed at this boundary; do not disable their hooks or switch profiles to force a write through.
- Restricted MDB reads (`status`, `types`, `contracts`, `validate`, `read`, and `query`) also need read access to `mdbase.yaml`, the complete configured type and contract folders, and every referenced local schema. Control-folder coverage is required even when a folder is empty. A denied control makes the operation unavailable; do not omit it or widen the profile implicitly. Keep ordinary record visibility scoped separately.
- MDB write planning and apply need the same controls plus `mdbase.lock.yaml`, even when it is absent; a writing profile reads them implicitly unless a path deny hides one. Lifecycle recaptures and apply-time dependency rechecks keep the same control ceiling; explicit raw repair does not bypass it. Profiles with dynamic policy hooks are currently denied because complete control-namespace visibility cannot be proved. Do not disable a policy hook or broaden a grant merely to force the write through.
- Local mdbase schema references must resolve to regular files inside the collection, without symlinked files or parent directories. Diagnose rejected references with `vulcan mdbase status --output json`; a symlink to an in-collection schema is still rejected. Use a directly addressed canonical schema file instead of disabling validation.
- Type and contract schema-wrapper `ref` paths start from their control-file folder; nested file references start from the containing schema's folder. In the pinned MDB profile, a wrapper fragment selects the schema before compilation, so its fragment-only `$ref` pointers address that selected schema. This differs from an ordinary JSON Schema `$ref` with a fragment. After editing a schema, rerun the direct MDB command to load the new controls.
- Trust is an execution gate, not a permission profile. A trusted vault can still be denied by a profile.
- Importing folder-note settings configures the convention; it does not auto-detect or move existing folder notes. Use `vulcan refactor folder-notes --dry-run` for a layout conversion.
- `vulcan config import vcf-contacts` seeds `[contacts]` (folder, tag, default fields, UID assignment) and switches contact notes to the plugin's `vcf-contacts` key format so Obsidian keeps reading them; it writes no notes. Its CardDAV settings are skipped and its CardDAV key is never imported: never copy that credential into config yourself.
- `vulcan config import wikilink-types` seeds the `[relationships]` registry and sets `frontmatter = "mirror"`; it writes no notes. Review its `skipped` entries (unsafe or repeated keys, a fallback to the plugin's defaults) with the user.
- `vulcan config import waypoint` seeds `[navigation]` and, from Waypoint's folder-note type, `[folder_notes]`; it writes no notes. Review its `skipped` entries (JavaScript-only regexes, invalid flags) with the user, then run `vulcan navigation plan`.
- `vulcan config import auto-link-title` seeds `[link_titles]` (exclusions and the title length) for `vulcan refactor link-titles`; it never imports the plugin's LinkPreview API key. Review its `skipped` entries (paste settings, blacklist entries with a path but no scheme) with the user.
- `vulcan config import wayback-archiver` seeds `[web.archive]` profiles (record mode, link text, date format, exclusions, substitutions, providers) for `vulcan web archive`; it writes no notes and never imports the Save Page Now keys. If the user wants captures, ask them to export the keys as `VULCAN_WAYBACK_ACCESS_KEY` and `VULCAN_WAYBACK_SECRET_KEY`. Review its `skipped` entries (folder allowlists, per-URL policies, rejected patterns) with the user.
- `vulcan config import languagetool` seeds `[language_check]` (server, account name, language, variants, rules, categories, dictionary) for `vulcan lint language`; it never imports the plugin's API key. If the user has a premium account, ask them to export the key in an environment variable and set `language_check.api_key_env` to its name. An imported public `serverUrl` sends note text to that service: confirm it with the user, or point `endpoint` at a self-hosted server.
- `vulcan config import local-images-plus` seeds `[assets.localize]` (folder, file-name template, frontmatter, retries, exclusions) from the Local Images Plus plugin; it downloads nothing. Review its `skipped` entries with the user (`${date}` names, conversion, automatic processing), then preview with `vulcan assets localize --dry-run`. Credential profiles and `allow_private_addresses` belong in `config.local.toml`; a shared `config.toml` cannot set credentials.
- `vulcan sync status` and `vulcan sync run` both inspect repository and remote state and therefore require the selected profile's Git permission; `--dry-run` prevents mutation but does not bypass that permission boundary.
- MCP's `sync_*` tools additionally require full-vault read access. Repository-wide status, doctor, plans, and conflict records can contain paths outside a partial read allowlist, so Vulcan hides them all instead of returning a misleading or leaky partially filtered safety report.
- A device's own limits (`--permissions`, a registration's `--permissions-profile`, a named MCP remote's ceiling, the schedule ceiling) resolve only from built-ins (`readonly`, `researcher`, `daily-wiki-agent`, `writer`, `maintainer`, `unrestricted`) and device-local profiles in `daemon.toml` or `.vulcan/config.local.toml`; prefer a built-in when one fits. If one is refused as "defined only in the vault's synced configuration" or "beyond this device's definition", show the user `vulcan config permissions profile pin <name> --dry-run` and let them decide; never run `pin` or `vulcan config permissions profile create <name> --target local` yourself to make a refusal go away, and never edit shared profiles to widen a device's limit.
- Named MCP remote ceilings cannot use `unrestricted`. The permission profile alone decides which MCP tools a connection sees, and every approved connection remains bounded by both its permission snapshot and the remote's current ceiling.
- Preview clone and registration mutations with `vulcan vault clone ... --dry-run`, `vault add ... --dry-run`, `vault set ... --dry-run`, or `vault remove ... --dry-run`. Clone dry-run does not contact the remote or create destinations. Removing a registration must never be treated as permission to delete its worktree or Git directory. Current registrations use full-tree materialization; sparse or partial sync is not enabled by selecting files-only.
- To find vaults that are not registered yet, run `vulcan vault discover [<dir>...]` (or remember a parent folder once with `vulcan vault scan-dir add <dir>`). It only reports: each unregistered vault comes with a suggested ID and the `vulcan vault add` command to run. Show those to the user rather than registering every candidate yourself; whether a folder should be managed, and under which ID, is their choice.
- Preview automatic-sync changes with `vulcan sync pause/resume ... --dry-run`. This state is device-local and does not alter repository policy or prevent an explicit manual sync.

## Example Moves

- Explain why an MCP tool is hidden under `--permissions readonly`.
- Add a local web search backend key without changing shared vault config.
- Preview and import a shared folder-note convention, then separately plan any required layout conversion.
- Configure Templater folder or regex creation rules interactively, selecting an existing vault folder when appropriate or entering a planned path manually.
- Create a profile for a daily wiki agent with notes/tasks/search access but no shell or git mutation.
- Register personal and work wikis in separate local groups, then inspect their availability with `vulcan vault list`.
- Clone an Obsidian-visible Android worktree with a Termux-private `--git-dir` and `--platform android-shared`, then confirm the recorded paths with `vulcan vault show <id>`.
