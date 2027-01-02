# Named MCP Remotes

Use `vulcan --root /path/to/vault mcp` for local stdio, or add
`--transport http --bind 127.0.0.1:8765` for local HTTP. Neither requires a daemon,
named remote, or browser login; [Connecting MCP clients](mcp-clients.md) (`vulcan help
mcp-clients`) covers them and what a connection sees. Named remotes provide HTTPS-facing OAuth
access for hosted clients such as claude.ai and ChatGPT; they require a build with the `oauth`
feature.

## Start with read-only access

Register a Markdown directory, preview the definition, then apply it:

```sh
vulcan vault add personal /path/to/vault --no-sync
vulcan mcp remote init personal-agent --wiki personal --public-url https://wiki.example.com/mcp --identity https://example.com/ --dry-run
vulcan mcp remote init personal-agent --wiki personal --public-url https://wiki.example.com/mcp --identity https://example.com/
vulcan mcp remote show personal-agent
vulcan mcp remote run personal-agent
```

The defaults are a loopback bind and the `readonly` ceiling and consent profile. When the reverse proxy runs on another host, pass an explicit
`--bind` such as the device's private-network address (for example a NetBird or Tailscale IP) or a
wildcard like `0.0.0.0:8765`. Named remotes always require IndieAuth sign-in and Vulcan consent, so
a wider bind does not admit unauthenticated requests, but the hop between proxy and Vulcan is plain
HTTP unless the network encrypts it. `--identity` is your canonical HTTPS IndieAuth
identity, not the MCP client's identity; plain HTTP is accepted only for an identity on loopback,
such as the test issuer of the web app's end-to-end tests. An HTTPS identity's profile must name
HTTPS endpoints. Discovery does not follow redirects.

Forward the exact public MCP path, its `/operations/<id>` subpath,
`/.well-known/oauth-protected-resource/mcp`,
`/.well-known/oauth-authorization-server/mcp`, and `/oauth/*` to the
listener reported by `show`. These metadata examples assume `/mcp` as the resource
path. Request bodies may be length-delimited or chunked, up to 4 MiB. Pass the public
host in `Host`, or rewrite it to the listener's IP address (or `localhost` on a loopback
bind); Vulcan refuses other host names with 421 so a web page cannot reach the listener
through DNS rebinding. HTTPS ingress supplies transport security; Vulcan still
authenticates and authorizes each connection.

The human signs in through IndieAuth, then separately approves a vault, permission
profile, and expiry on Vulcan's consent page. There is one OAuth scope, `mcp`; what a
connection may do comes from the profile. The
approval lasts 1 hour, 1 day, 7, 30 (the default) or 90 days, or 1 year, or until the
end of a chosen day at most a year ahead, read in the server's time zone; a longer
connection is approved again. The chosen profile decides both which tools the
connection sees and what they may do. The server ceiling is the
maximum, not an automatic grant. A ceiling cannot be `unrestricted`, and it must be a built-in
profile (`writer` suits a remote that edits notes) or one defined in this device's `daemon.toml` or
the vault's device-local `.vulcan/config.local.toml`: a profile the
synced `config.toml` defines, or widens, is refused as a ceiling, so a push to the vault cannot raise
it. The consent profiles a connection may choose can still come from the synced config, within the
ceiling.

For writable daily/task workflows, review the `daily-wiki-agent` profile in
[ChatGPT MCP setup](chatgpt-mcp.md), also available through `vulcan help chatgpt-mcp`.

## Connecting clients

Give the client the public MCP URL including its path, such as `https://wiki.example.com/mcp`; the
bare origin answers 404. Any MCP client with OAuth support can connect: hosted clients such as
ChatGPT, claude.ai and n8n, and desktop or command-line clients such as Claude Code, Claude Desktop
and MCP Inspector. A client either registers itself (dynamic client registration) or identifies
itself by the HTTPS URL of a Client ID Metadata Document; the authorization-server metadata
advertises both.

By default a client may ask for the authorization to go to any valid redirect: an HTTPS URL, `http`
to a loopback address (`127.0.0.1`, `::1` or `localhost`, as desktop and command-line clients use),
or a private-use app scheme such as `cursor://`. Schemes that run code or open files (`javascript:`,
`data:`, `file:` and the like), plain `http` to other hosts, fragments and embedded credentials are
refused. Since anyone can register a client under any name, the consent page shows where the
authorization goes. Approve only a connection you started yourself, from the client that page names
as the destination.

To restrict a remote to known clients, list their hosts; only HTTPS redirects on those hosts or
their subdomains are then accepted:

```sh
vulcan mcp remote init personal-agent ... --redirect-host claude.ai --redirect-host chatgpt.com
vulcan mcp remote set personal-agent --redirect-host n8n.example.org   # replaces the list
vulcan mcp remote set personal-agent --any-redirect                    # back to the default
```

In `daemon.toml` the list is `redirect_hosts = ["claude.ai"]` on the `[[mcp_remote]]` entry, and a
vault's `[mcp_remote]` takes the same key.

### The client's address behind a proxy

The listener sees the reverse proxy as the client. Features that look at where a request came from
(the rate limits and the request card of hub pairing) read `X-Forwarded-For` only when the request
arrives from an address in `trusted_proxies`; the client is then the rightmost forwarded address that
is not itself a trusted proxy. The list names exact addresses and lives on the device only: on the
`[[mcp_remote]]` entry in `daemon.toml` (`trusted_proxies = ["127.0.0.1"]`), or on a vault's
opt-in (`mcp_remote = { bind = "0.0.0.0:8765", trusted_proxies = ["10.0.0.2"] }`), never in the
vault's shared settings. `vault set --serve-remote` keeps the list when it changes the address.
Without it the forwarded header is ignored and every request counts as coming from the proxy.

## A remote described by its vault

Instead of `mcp remote init` on every device, a vault can carry its remote's settings in
`[mcp_remote]` of its shared `.vulcan/config.toml` (public URL, IndieAuth identity, ceiling,
default profile, and optionally `redirect_hosts`). Each device opts in with `vulcan vault set <id> --serve-remote
0.0.0.0:8765` and runs `vulcan daemon apply`. A push cannot expose the vault or widen the ceiling,
and a changed identity waits for `vulcan daemon apply --accept-remote <id>` on each device. See
`vulcan help device-config`.

## Multiple instances and vaults

Different named remotes can run concurrently with distinct binds and
non-conflicting public URLs. Use separate foreground processes, or
`vulcan daemon start --detach` to host all configured remotes. Daemon status reports
`listener.mcp-remotes`. A foreground process and the daemon cannot own the same
instance simultaneously.

Stop the affected listener before `remote set`, `remote remove`, or credential
migration. For resident listeners, stop the daemon; restart it after definition
changes. To expose another registered vault through one URL:

```sh
vulcan mcp remote set personal-agent --add-wiki team --dry-run
vulcan mcp remote set personal-agent --add-wiki team
vulcan mcp remote set personal-agent --wiki team --default-profile readonly --dry-run
```

Review the last preview and apply without `--dry-run` when intended. `--wiki`
selects the existing vault whose ceiling or default profile changes. Both foreground
and resident hosting support multiple vaults, but each approval and MCP session
is bound to one explicitly selected vault. `--remove-wiki <id>` revokes that
vault's grants and refresh families and cannot remove the final vault.

## Inspect and revoke approvals

```sh
vulcan mcp connections list --remote personal-agent
vulcan mcp connections show <grant-id>
vulcan mcp connections revoke <grant-id> --dry-run
vulcan mcp connections revoke <grant-id>
vulcan mcp connections rename <grant-id> claude.ai
vulcan mcp connections sessions --remote personal-agent
vulcan mcp connections end-session <session-id>
```

`sessions` lists the browsers signed in to the remote's web app; a session ends 30 days after
its last use or when `end-session` signs it out.

Each connection has a name for the vault's [agent hub](agent-hub.md): consent
offers one (from the client's own name, its `client_name`, or for a client whose ID is a
metadata document URL without one, that URL's host, such as `antigravity.google`; you can
change it before approving), and
`rename` changes it or `--clear`s it. The hub shows a connection's posts under that
name and addresses it as `grant:<name>`; names are unique among a vault's active
connections. Connections approved before names existed show as `grant-<id prefix>`.

Hub operators can also rename and revoke connections, and make service tokens, in the web app's
hub (`<endpoint>/app/`, Connections; see [operating from the web app](web-operator.md)). Revocation also retires sessions and closes their SSE streams. Access tokens are
short-lived; refresh tokens rotate. Requests and refreshes revalidate the approved
snapshot against current policy. A connection used or refreshed under narrower
permissions stays narrowed even if the profile is later widened, and a profile that
grows past what a connection's consent approved stops that connection ("current
permission policy is not a safe attenuation of the approved grant"): expansion needs
fresh consent. An approval that allows `execute` also covers `browser_cookies`, which
running host programs already reaches. Consent can come from the device's operator instead of a new sign-in or
token: `vulcan mcp connections reapprove <id>` (or `--all` for every voided service
token) lists what each profile now allows beyond its approval and, after `[y/N]` in a
terminal or with `--yes`, approves exactly what it listed; a profile changed in between
is refused ("the profile changed since the preview; run again"). Review the list first:
whoever edited the vault's config, an agent included, may have made the change. It
never passes the remote's ceiling and never revives a revoked or expired connection;
OAuth connections are re-approved only one at a time, by ID. `--all` exits non-zero
when it skipped a connection (an OAuth one, one beyond the ceiling, one whose remote or
vault is gone), and an error partway names the connections already re-approved. `remote remove` revokes connections by default; retained grants
with `--preserve-grants` remain unusable without their original instance.
Expired and revoked approvals stay listed for 30 days and are then dropped,
together with their refresh-token families, the next time a client connects.

## Service tokens for programs

A program that cannot sign in through a browser, such as agents using a hub on another device
with `[hub.remote]`, gets a service token instead:

```sh
vulcan mcp connections create-token sprites --remote personal-agent --profile agent --expires 365d --dry-run
vulcan mcp connections create-token sprites --remote personal-agent --profile agent --expires 365d
```

A hub operator can make the same token in the web app's Connections (**New service token**), which
shows it once with a Copy button.

The token (`vst_…`) is printed once; store it where the program reads it, such as the
environment variable `[hub.remote] token_env` names. Vulcan keeps only its hash. It is a
connection like an approved one: the hub calls it `grant:sprites`, several agents sharing it
tell themselves apart with session labels, and `connections list`, `show`, `rename` and
`revoke` manage it. Its profile must stay within the remote's ceiling, and `--wiki` picks the
vault when the remote exposes several. `--expires` takes `1h`, `1d`, `7d`, `30d`, `90d` or
`365d`, or a last day such as `2027-06-30`, at most a year ahead.

To renew or rotate a token, replace it:

```sh
vulcan mcp connections create-token --replace <old connection id> --expires 365d
```

This creates the new token with the old one's name, wiki and profile (unless you give others),
binds it to the old one's principal in the agent hub (as `rebind` does) and then revokes the old
token. The new token keeps seeing the threads the old one started or was addressed in; the old
one's pending asks stay pending and it answers them; it reads on from the old one's read
positions and thread read marks; and the old one's subscriptions and webhook doorbells move to it.
If the token cannot be created, the binding is taken back. `--replace` accepts any connection of
the same remote and wiki, an OAuth one or one revoked long ago included. A wiki whose hub is on
another device, or that has none, has nothing to bind; the token is still replaced.

A token created without `--replace` under a name an earlier token had starts afresh: the hub
never lets a reused name inherit anything. If you already revoked the old token and made a new
one, run `vulcan mcp connections rebind <new id> --to <old id>`: the hub dropped the old token's
read positions when it learned of the revocation, so the new one starts as having read
everything up to then (nothing old comes back as unread, nothing older is shown as new). Give a program that holds a role its own token, so the role can name
it (`[hub.roles] dispatcher = ["grant:hub-sprite"]`).

## Pairing: a token an operator approves

An agent that cannot sign in through a browser can also ask for its token itself and have an
operator approve it, so the token never passes through a person
([design](../design/hub-pairing.md)). Pairing is off unless the device turns it on, in
`daemon.toml` only, never in the vault's shared settings:

```toml
[[mcp_remote]]
id = "grimoire"
# bind, public_url, authentication, vaults as usual
[mcp_remote.pairing]
enabled = true
profiles = ["agent", "researcher"]   # what pairing may hand out
max_expiry = "1y"                    # 90d when unset
```

On a vault's opt-in the same table goes inline:
`mcp_remote = { bind = "0.0.0.0:8765", pairing = { enabled = true, profiles = ["agent"] } }`.
A listed profile must be within the remote's ceiling; one that may send urgent posts, lists the
admin tools, may address everyone (`address = "all"`) or allows host execution is never handed
out, and `vulcan doctor` in the vault says so (`pairing-profile-excluded`), as it does when no
listed profile is left (`pairing-no-profile`) or no one can approve (`pairing-no-approver`).
The setting is read at each step, so turning it off also stops requests already waiting; a
remote that started without a `pairing` table needs a daemon restart (`vulcan daemon stop`, then `start` or the service) to gain
one. Pairing on a remote behind a reverse proxy that is not in `trusted_proxies` is reported as
`pairing-no-trusted-proxies`.

The agent runs:

```sh
vulcan hub pair --remote https://grimoire.example/mcp --name sprite-7 --profile agent \
  --token-file ~/.config/vulcan/hub.token
```

It prints a code such as `WDJB-MJHT` and the Pair page's address, `<endpoint>/app/pair`. A human
of the vault's `operator` role who signs in on the web (has an IndieAuth `me`) types the code
there and sees what is asked (name, profile, vault, lifetime), what the hub saw (when, from
which address) and, apart from both, the host label the requester gave, marked self-declared.
They approve, possibly with a smaller profile or a shorter lifetime, or reject. The command then
writes the token to the file (atomically, mode 0600, never over an existing file) and never
prints it. The grant is the one `create-token` makes, with the approving human recorded as
`approved_by` in `connections show`.

- A request waits ten minutes; a daemon restart drops it, and the agent asks again.
- The name and the host label are ASCII (letters, digits, `._-@+`), and the name must be one no
  connection of this device ever had, in any letter case: revoked, expired, renamed and pruned
  ones included, and no `[hub.roles]` holder's `grant:<name>`. Roles and addresses follow names,
  so a new agent must never take over, or look like, an old one. Names of grants pruned before
  this release are not remembered.
- At most 5 requests wait at once per remote and 2 per source address (an IPv6 /64), a source
  address may ask 10 times an hour, and an approver who types 5 wrong codes in an hour is locked
  out for the hour (typing a code they already reached again does not count). Behind a reverse
  proxy, list it in `trusted_proxies` so the limits count clients, not the proxy; otherwise the
  Pair page shows such requests as "behind a proxy, unknown".
- A requester is told only that pairing is not available, or that the remote does not pair what
  it asked; `vulcan doctor` and the Pair page give the reasons.
- The agent's command keeps polling through lost answers and server errors until the request's
  ten minutes plus the two-minute redemption window have passed, so a lost answer to the
  approved poll still delivers the token. It checks before asking that the token file can be
  written.
- An approval fixes what its profile allowed then: if a commit widens the profile, or the
  approver stops being an operator, before the agent's next poll, the request fails and a
  `pair.failed` line records it.
- The page's address is `<endpoint>/app/pair`; a vault named `pair` keeps its other pages but
  not its home page there.
- Only decided requests leave a trace: `pair.approved`, `pair.rejected` and `pair.redeemed`
  lines in the request log, without codes or tokens.
- Approve only a code you read yourself on the agent's terminal: whoever hands you a code
  chooses which request you approve.

Renewal by pairing (`vulcan hub pair --replace`) and sponsored requests come later; until then
renew with `create-token --replace`.

## Configuration, credentials, and recovery

Definitions are device-global in Vulcan's user configuration, not in either vault
config file. They reference registered vaults and permission profiles; profiles
remain in shared `.vulcan/config.toml` or local `.vulcan/config.local.toml`.
Grant, refresh, revocation, and operation state lives outside the rebuildable
SQLite cache in device-local operational storage. None of this is vault sync state.

Issuer keys and confidential client secrets use instance-bound `file_v1`
SecretStore references. Inspection reports references, never secret values.
This is protected-file custody, not encryption, a native keychain, or hardware
custody. Public OAuth clients need no stored client secret. Older named remotes
require explicit migration while stopped:

```sh
vulcan mcp remote migrate-credentials personal-agent --dry-run
vulcan mcp remote migrate-credentials personal-agent
```

Preview inspects metadata without reading secret bytes or writing state. Applying
preserves key bytes, client identities, and grants, verifies copies, and retains
legacy issuer files as inactive protected recovery material. Missing or changed
established credentials fail closed against separate fingerprint receipts.
Restore exact credentials from a reviewed device backup, or migrate from an
unchanged retained legacy source. Never delete receipts, replace keys, or recreate
the remote as an implicit repair. Direct HTTP credentials are not migrated.

A hosted write may finish after a response timeout or cancellation. Inspect its
returned `operation_id` and `status_path` with `GET <public-origin><status_path>`
and a current bearer token for the same connection grant before retrying. Known
terminal outcomes are retained for 30 days, unknown outcomes for 90 days. If the
outcome is unknown or expired, inspect the vault before deciding whether to retry.
An operation ledger is not an idempotency guarantee or a Git auto-commit feature.

Every write result carries a `commit` object saying what became of the change: `committed` with
its `sha`, `batched` (the daemon commits it once the vault is quiet), or `uncommitted` with the reason. Git
sync moves only commits, so a synced vault needs `[git] auto_commit = true` with
`strategy = "batched"` for remote writes to reach other devices; see
[How a cycle works](git-sync.md#how-a-cycle-works).

If the commit fails after the file was written (for example the host has no Git author identity),
the result says `uncommitted` with "the change was written, but committing it failed" and the
reason; the write itself succeeded. While the vault's latest sync on this device is failing,
`status` reports `sync_failure` (since when, how many times, whether retrying can help, and the
error with a hint such as a renamed repository), `sync_status` reports it as `last_sync`, and write
results add a `sync_warning`. A read waits at most 10 seconds for a sync or write that holds the
vault and then fails with `vault_busy` instead of outliving the client's timeout.

See [configuration reference](../reference/config.md) for storage conventions and
[implementation acceptance](../specs/named-mcp-acceptance.md) for tested boundaries.
Real client acceptance (claude.ai, ChatGPT) through public ingress is a separate deployment
check.
