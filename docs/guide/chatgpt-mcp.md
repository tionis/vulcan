# ChatGPT Plugin / MCP Wiki Setup

Use this setup for a private ChatGPT Developer Mode plugin connection to a personal wiki. Developer Mode availability depends on the account and workspace policy.

## Recommended Server Shape

Do not expose `vulcan mcp --auth-token` directly to the public internet. For ChatGPT, initialize a
named remote. It keeps Vulcan on loopback by default, authenticates the approving person with IndieAuth, and
records the authority selected on Vulcan's consent page as a revocable device-local connection.
The HTTPS reverse proxy is transport, not the authorization boundary.

Recommended setup:

1. Register the vault once, then preview and initialize the named remote:

   ```sh
   vulcan vault add personal /path/to/vault
   vulcan --root /path/to/vault mcp remote init personal-chatgpt \
     --public-url https://wiki.example.com/mcp \
     --identity https://example.com/ \
     --ceiling-profile daily-wiki-agent \
     --default-profile daily-wiki-agent \
     --dry-run
   vulcan --root /path/to/vault mcp remote init personal-chatgpt \
     --public-url https://wiki.example.com/mcp \
     --identity https://example.com/ \
     --ceiling-profile daily-wiki-agent \
     --default-profile daily-wiki-agent
   vulcan mcp remote run personal-chatgpt
   ```

   For a resident process, use `vulcan daemon start --detach` in place of `remote run`. The
   daemon starts all configured named remotes together and reports the aggregate
   `listener.mcp-remotes` service in `vulcan daemon status`. Do not run the same instance in
   foreground and resident mode at once; its instance lock rejects the overlap. Restart the
   daemon after `remote init`, `set`, or `remove` to reload listener definitions. Stop the remote
   before changing it; an active instance lock rejects `set` and `remove`. To use one MCP URL for
   multiple vaults, register each vault and run `vulcan mcp remote set personal-chatgpt
   --add-wiki <id> --dry-run`, then apply it without `--dry-run`. `remote set --wiki <id>` changes
   only that vault's ceiling or default profile. `remote set --remove-wiki <id>` revokes that vault's
   grants and refresh tokens; it cannot remove the final vault.

   Startup fetches the IndieAuth identity page and, when advertised, its metadata. Each discovery
   request has a three-second timeout and a bounded response; redirects are not followed. If
   discovery reports a redirect, configure `--identity` with the final canonical HTTPS URL.

2. Publish `https://wiki.example.com/mcp` through an HTTPS reverse proxy to the local Vulcan bind. Also proxy `https://wiki.example.com/mcp/operations/*`, `https://wiki.example.com/.well-known/oauth-protected-resource/mcp`, `https://wiki.example.com/.well-known/oauth-authorization-server/mcp`, and `https://wiki.example.com/oauth/*` to the same Vulcan server.
3. In ChatGPT, open **Settings → Security and login**, enable **Developer mode**, then open **ChatGPT Plugins**, add a connection, and enter the public MCP URL including `/mcp`.
4. Sign in through IndieAuth. On Vulcan's consent page, verify the client, identity, exact MCP URL,
   vault, permission profile, and expiry before approving. The profile decides which tools ChatGPT sees.
5. Inspect or revoke access later with `vulcan mcp connections list`, `show <id>`, or
   `revoke <id>`. Removing a remote revokes its grants unless `--preserve-grants` is explicit.

`daily-wiki-agent` is the built-in pilot profile for this shape. It allows full vault note/task edits, config reads, and explicit index maintenance, with no shell, host execution, git mutation, refactor, or network access.

Vulcan owns ChatGPT-facing authorization-code + PKCE, Client ID Metadata Document and dynamic
client registration validation, 15-minute access tokens, rotating refresh tokens, replay-driven
token-family revocation, and bearer-token validation. The upstream IndieAuth hop also uses PKCE.
IndieAuth authenticates the human; it does not itself grant vault access.
Registered OAuth redirect URIs may be any HTTPS URL, `http` to a loopback address, or a private-use
app scheme, without credentials or fragments; a named remote's `redirect_hosts` restricts them to HTTPS on listed hosts. The consent page shows where the
authorization goes. An authorization request's `redirect_uri` must match a registered one exactly,
except that an `http` loopback redirect (`127.0.0.1`, `[::1]` or `localhost`) may name any port, as
RFC 8252 §7.3 requires for native apps such as opencode that listen on a port the system picks;
scheme, host, path and query still match. Existing query parameters are preserved when Vulcan redirects with an
authorization code.
At the token endpoint, dynamically registered clients must use their declared authentication method:
`client_secret_basic`, `client_secret_post`, or public-client `none`. The authorization-server metadata
advertises all three; mixed header/form credentials are rejected.
Dynamic registration also rejects mixed or duplicate redirect URI entries and unsupported response or
grant types; malformed client metadata is not silently discarded.

For CIMD, a present `token_endpoint_auth_methods_supported` list must include `none`.
The legacy singular preference does not override that list; only an absent list uses
the legacy field. Empty or malformed lists fail validation. This supports ChatGPT's
public-client method negotiation described in the [official authentication guidance](https://developers.openai.com/plugins/build/auth).
Vulcan does not implement `private_key_jwt`; token requests containing client assertions
are rejected rather than treated as public requests. Exact client IDs, redirect checks
and PKCE remain required.

Named definitions are device-global in Vulcan's user configuration, not in synced
`.vulcan/config.toml`. They reference registered wikis and vault-defined permission profiles. Grant,
refresh-family, last-use, and revocation state is device-local under Vulcan's user state directory;
Issuer keys and confidential OAuth client secrets use the device-local `SecretStore` with
instance-bound `file_v1` references. Init/show JSON exposes only those non-secret references;
OAuth client metadata stores references instead of inline secrets. `file_v1` uses protected
owner-only files, not a native keychain, encryption, or hardware custody. Public OAuth clients
require no stored secret. `remote set` preserves the
instance identity, and different remotes can run concurrently when their binds and public
URLs do not conflict.

For the minimal read-only setup, multi-instance lifecycle, fingerprint-based credential recovery,
and write-status handling, see [named MCP remotes](mcp-remotes.md) or `vulcan help mcp-remotes`.

Existing named remotes using legacy issuer files or inline OAuth client secrets require explicit
migration while stopped:

```sh
vulcan mcp remote migrate-credentials personal-chatgpt --dry-run
vulcan mcp remote migrate-credentials personal-chatgpt
```

Preview checks source metadata and destination references without reading secret bytes or writing
state. Applying copies and verifies credentials before publishing reference-only client metadata.
It preserves signing-key bytes, OAuth client IDs, and existing grants; interrupted copies resume
only when immutable destination values match their source. Legacy issuer files remain inactive,
protected recovery material. Do not delete them to bypass migration or generate a replacement key.
A mismatched, unavailable, or malformed credential fails closed without provider fallback or
automatic permission repair. Ordinary local stdio and advanced direct HTTP configurations retain
their existing storage behavior; migration does not ingest environment-variable credentials.

OAuth is served only by named remotes: the direct `--public-url` and `--oauth-*` flags of
`vulcan mcp` and the external OIDC resource-server mode were removed, and passing one of those
flags is refused with a pointer to `vulcan mcp remote`. `vulcan mcp` without a management
subcommand remains the daemon-independent stdio default and does not require a named remote or
browser login.

`--auth-token` remains useful for private/internal clients that can send a shared token as
`Authorization: Bearer`. It is not a ChatGPT-compatible public auth mechanism.

Foreground HTTP MCP starts a background vault watcher; resident mode uses the daemon's vault
observation runtime. Both run incremental scans after filesystem changes. Use `index_scan` when
you want an explicit refresh or a full reindex. Each request is bounded by the configured request
timeout, so long-running tool calls return a structured timeout error instead of leaving the client
waiting indefinitely. Resident requests wait for the daemon's per-vault read/write lane and
recheck their grant after queuing. A request that times out before dispatch is cancelled, but a
write already running may still finish; inspect the vault before retrying a timed-out mutation.

For private development without publishing a public Vulcan endpoint, ChatGPT also supports Secure MCP Tunnel. That is a separate OpenAI-hosted connection path rather than a Vulcan authentication mode; keep the direct HTTPS/OAuth deployment above when you need a conventional independently reachable endpoint.

## ChatGPT Developer Mode

In ChatGPT Developer Mode, add the HTTPS MCP URL exposed by your front door. ChatGPT loads every tool the connection's profile allows and keeps imported tool definitions in conversation context, so it does not notice registry changes on its own. After changing server tool metadata, use the connection's **Refresh** action and start a new conversation before retesting. ChatGPT asks for confirmation before any tool not marked read-only.

```sh
vulcan --permissions daily-wiki-agent mcp --transport http
```

`--permissions` names this device's own limit: a built-in such as `daily-wiki-agent`, or a profile
in the vault's `.vulcan/config.local.toml`. A synced edit to the vault cannot widen it; see
[whose profile it is](sandbox.md#whose-profile-it-is).

## Tool Selection Guidance

For daily workflow questions, prefer:

- `daily` with `operation: latest|today|show|list|range` before generic reads or search. List/range calls are paginated and omit full event objects unless requested.
- `task_query` for task summaries.
- `task_create`, `task_set` (TaskNotes fields, custom ones included), `task_complete`, and `task_reschedule` for task changes, and `task_reminder_add` and `task_reminder_remove` for TaskNotes reminders.
- `index_scan` with `full: false` to refresh stale search/query results, or `full: true` to force a full reindex.
- `note_append --periodic daily` as a low-risk log fallback.

Use generic note edits only when the task/daily tools do not model the requested change. MCP `note_set` and `note_delete` take `dry_run: true` for a preview, and need the profile's `destructive` permission to run.

## Vault Preparation

Run:

```sh
vulcan agent install
```

This refreshes skills that retain `metadata.vulcan.managed: true` and preserves unmarked
same-name skills. Use `vulcan agent install --reset <skill>` for a deliberate targeted reset.

Then edit the vault `AGENTS.md` with your routine conventions, inbox paths, daily-note headings, task conventions, and edit rules. Add a Daily Review or Routine skill under `.agents/skills/` when the routine has stable steps.

Current OpenAI references: [connect and test a ChatGPT plugin](https://developers.openai.com/plugins/deploy/connect-chatgpt) and [build an MCP server for plugins](https://developers.openai.com/api/docs/mcp).
