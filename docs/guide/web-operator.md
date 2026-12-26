# Operating Vulcan from the web app

A person who operates a vault's hub sees, in the web app (`<endpoint>/app/`), how the vaults they
run and the daemon are doing, and makes and revokes the service tokens programs connect with. The
contract is [`docs/specs/web-app.md`](../specs/web-app.md) §7 and §8.

## Who is an operator

An operator is a person the vault's configuration names in the `operator` role, signed in to the
web app with IndieAuth:

```toml
[hub.humans.eric]
me = "https://eric.example/"

[hub.roles]
operator = ["human:eric"]
```

Operators find **Operator** in the header (and in the folder menu on a phone). Everyone else is
refused with 403, whatever their profile: other people, and every bearer connection (OAuth
grants and service tokens), since a connection is never a person. An operator sees only the vaults
of this listener whose configuration makes them an operator, and only those vaults' errors.

## Vaults

`<endpoint>/app/<vault>/admin/vaults` lists those vaults with one status each:

| Status | Meaning |
|---|---|
| online | Registered, its index fresh and its watcher running. |
| syncing | A sync is queued or running. |
| indexing | The daemon has seen changes it has not indexed yet. |
| error: … | Its directory is gone, its last sync or scan failed, an interrupted sync left state to recover, conflicts wait, or a watcher component stopped; the cause shows beneath. |
| paused, offline, unindexed | Automatic sync is paused, the remote could not be reached, or the vault has no cache yet (`vulcan scan`). |
| not registered | The listener serves the directory, but this device's registry does not list it. |

The Sync column shows the sync engine's state, `external` for a vault registered with
`--no-sync` (another tool such as Syncthing may replicate it; Vulcan watches and scans it without
conflict or snapshot guarantees), or `no sync` when nothing is known.

These are the states `vulcan vault list` shows, from the same sources: the registry and the
daemon's durable state, and a running daemon for what it keeps in memory (job progress, watchers,
cache freshness). When no daemon answers, for example for a remote run on its own with `vulcan mcp
remote run`, the page says so and shows what the daemon last recorded. The page refreshes every 10
seconds while it is visible.

## Health

`<endpoint>/app/<vault>/admin/health` shows:

- **Daemon:** whether it runs, its uptime, resident memory and process, and its services with
  their restarts and last failure (services of vaults you do not operate are left out).
- **This listener:** the Vulcan version, its uptime, memory and process, whether it runs inside
  the daemon or on its own, and its open MCP sessions.
- **Watchers:** each component (observer, index, sync, auto-commit) of your vaults, running or
  stopped, with its restarts. Only a running daemon reports them.
- **Recent errors:** the 50 newest of your vaults' open problems (with the one thing to do), sync
  failures from the failure log, watcher exits and scan errors.

The command line has the same and more: `vulcan daemon status`, `vulcan vault list`, `vulcan sync
status` and the daemon's REST `GET /health`.

## Tokens

The **Tokens** link opens the hub's Connections, the list of everything that may connect to the
vault: OAuth approvals and service tokens, with their profile, state, expiry and last use. There
you can rename or revoke any of them; revoking is immediate and final.

To give a program that cannot sign in (an agent, a script, a CI job) its own connection, fill in
**New service token**:

- **Name:** what the hub calls it (`grant:<name>`), 1 to 64 letters, digits or `._-@+`.
- **Profile:** what it may read and write. Only profiles within the remote's ceiling are offered.
- **Expires after:** a day to a year. Renew a token before it ends with `vulcan mcp connections
  create-token --replace <old id>`, which keeps its hub identity.

**Create token** shows the token once. Copy it with **Copy** and hand it to the program, for
example through an environment variable, never a file in the vault; **Done** removes it from the
page. Vulcan keeps only its hash, so a lost token cannot be shown again: revoke it and make
another. A token made here is the same as one made with `vulcan mcp connections create-token`,
and is recorded as made by you.

The daemon's REST API tokens (`vulcan vault token create`) are not made here: they act with the
vault registration's profile, which may reach further than the remote lets its operators hand out.

## Not in the browser

Registering or removing vaults and changing a vault's sync, Git or embedding settings stay on the
command line and in `daemon.toml`, the device's declarative configuration (see [device
configuration](device-config.md)).
