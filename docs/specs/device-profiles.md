# Device profiles from a vault

**Status:** Proposed 2026-12-08, not decided. Nothing here is built. Eric suggested deriving
device settings from a vault; this note sets out one shape for that, its trade-offs and the open
questions, for Eric to decide.

## Problem

Some device-wide settings in `~/.config/vulcan/daemon.toml` are the same on every device Eric runs.
The trigger was the network notification policy: Citadel (Gandalf's `vulcan_mcp` role), normandy
and Enterprise each set `network_mode = "duration"` and `network_failure_minutes = 15` by hand,
through two different tools (the dotfiles repository for workstations, Ansible for Citadel). A
change means editing both and rolling both out.

That particular case is solved by changing the built-in default (2026-12-08: `duration` with 15
minutes). The question here is the general one: should a vault be able to carry device settings
that several devices pick up?

## Proposed shape

A **named device profile** lives in one vault and a device opts into it explicitly.

```toml
# <vault>/.vulcan/device-profiles/workstation.toml  (synced with the vault)
[notifications]
network_mode = "duration"
network_failure_minutes = 15

[embedding]
max_batch_size = 64
max_concurrency = 4
```

```toml
# ~/.config/vulcan/daemon.toml  (device-local)
profile_from = "grimoire:workstation"   # <registered vault id>:<profile name>

[notifications]
network_failure_minutes = 30            # local value wins over the profile
```

- **One profile per device.** `profile_from` names exactly one vault and one profile, so two
  registered vaults can never disagree about a device setting: vaults that do not hold the named
  profile are never read for device settings. This is the whole answer to the merge-order
  concern, at the cost of not composing profiles (see open questions).
- **Merge order,** lowest to highest: built-in defaults, the profile, `daemon.toml`. Merged key by
  key, as the device-wide `[embedding]` default is today. A key set in both is not a conflict:
  `daemon.toml` overriding a shared default is ordinary.
- **An allowlist of keys,** checked when the profile is read. A key outside it is ignored with a
  `plan` warning and a daemon log line, never an error that stops the daemon. First list:
  - `[notifications]`: `network_mode`, `network_failure_count`, `network_failure_minutes`,
    `transient_minutes`, `reminders`, `desktop`;
  - `[embedding]`: `max_batch_size`, `max_concurrency` (batching and parallelism only).

  Never allowed: `bind` and other listeners, `[[mcp_remote]]`, anything naming a token, key or
  environment variable (`api_key_env`, `token_env`, `secret_env`), `base_url` and `provider`, the
  chat bot, webhook URLs, notification commands (they run programs), `[[vault]]` entries,
  `[permissions]` and profiles, `scan_dirs`, and `managed_by`.
- **Provenance.** `vulcan daemon plan` and `vulcan daemon alert-status` show where each effective
  value came from (`default`, `profile grimoire:workstation`, `daemon.toml`), as `vulcan config
  show` already does for vault settings. `set-notifications` and the other CLI mutations keep
  writing `daemon.toml`, so a local change is an override, visible as one.
- **Availability.** If the vault is missing, not yet cloned, or the profile does not parse, the
  device keeps the values it last applied from the profile (stored with the device's other state,
  outside any cache) and `plan` reports why. A device whose profile has never loaded runs on
  built-in defaults plus `daemon.toml`.

This mirrors an existing pattern: a vault may describe its own MCP remote in `[mcp_remote]`, and a
device serves it only when its `[[vault]]` entry opts in, with everything that reaches the network
or names a secret kept device-local (`docs/specs/declarative-device-config.md`).

## Trust

Whoever can push to the profile's vault can change every device that opts in. The allowlist bounds
what they can change, but not to nothing: setting `network_mode = "ignore"` or `desktop = false`
silences the alerts that would show that a device is in trouble, which is what an attacker would
want. Options, from loosest to strictest:

1. **Opt-in is the trust decision.** Naming the vault in `profile_from` trusts it for the
   allowlisted keys. Simple; relies on the vault's push access being as tight as the device.
2. **Require `vulcan trust` on the vault** in addition to the opt-in, the bar DataviewJS and
   plugins already use. An untrusted vault's profile is ignored with a warning, like the endpoint
   half of an untrusted `[embedding]`.
3. **Require a signed profile,** reusing the signed-commit trust that vault schedules use
   (`docs/specs/scheduled-execution.md`): only a commit signed by an allowed signer may change the
   profile.

Independently of the option, the allowlist could refuse values that only quiet things down without
a bound: for example accept `ignore` only from `daemon.toml`, and cap `network_failure_minutes`
from a profile at an hour.

## Overlap with dotfiles and Ansible

The same settings can already be templated: chezmoi renders `daemon.toml` on workstations, and the
Gandalf role renders it on Citadel. `managed_by` exists for exactly that. A vault profile would be a
third source of device settings next to those two, and for Citadel it would mean Ansible no longer
fully describes the host. Profiles pay off only where a setting is shared by devices that do not
share a configuration tool, or where Eric wants to change it from a phone through the vault.

## Alternatives

- **Do nothing; change defaults instead.** When a value is the right one for every device, make it
  the built-in default, as was done for the network policy. No new mechanism, no trust question.
  Fails only for values that are right for Eric's devices and wrong as a product default.
- **Keep templating with existing tools.** Put the shared values in one place both tools read (a
  shared snippet in the dotfiles repository that the Ansible role also includes). No Vulcan change.
- **The proposal above.**

## Open questions

1. Is there a second setting, besides the network policy that is now a default, that Eric sets
   identically by hand on several devices today? If not, this solves no current problem, and the
   recommendation is to wait until there is one.
2. Which trust option (1, 2 or 3)? The recommendation, if built, is 2: it reuses an existing,
   understood bar and keeps profiles out of untrusted clones.
3. Should profile changes take effect when the vault syncs, or only on `vulcan daemon apply`?
   Following sync is the point of the feature; applying on `apply` keeps a human in the loop.
   Notification settings currently need a daemon restart either way.
4. Should a device be able to stack profiles (`profile_from = ["grimoire:base",
   "grimoire:laptop"]`, later winning)? Recommended not at first: one profile keeps the provenance
   readable and avoids order bugs.
5. Should the allowlist grow to background-sync policy (`automatic_sync`: battery and metered
   network rules), which differ between laptops and servers but agree within each group?

## Recommendation

Do not build this yet. The motivating case is solved by the new default. Revisit when a second
setting is being duplicated by hand across devices that do not share a configuration tool; then
build the shape above with trust option 2 and the allowlist as listed.
