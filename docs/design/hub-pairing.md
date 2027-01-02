# Hub pairing: a new agent gets a token Eric approves

Status: proposal, 2027-01-02 (Grimoire task `vulcan-hub-pairing`). Nothing is built; Eric decides
from this whether to build it. Extends the service tokens of [`mcp.md`](../specs/mcp.md) §12 and
the principals of [`hub-attention.md`](../specs/hub-attention.md) §3.1.

## 1. The problem

An agent that cannot run OAuth (a sprite, a script, `[hub.remote]` of a local agent) reaches the
hub with a service token. Today Eric runs `vulcan mcp connections create-token <name>` on Citadel,
the token is vaulted in Gandalf's inventory and deployed, or copied by hand, and the agent reads
it from a file. Every new agent and every yearly renewal needs Eric at a shell plus a deploy, and
each copy is one more place a live token passes through a terminal, a chat or a clipboard.

Agents that can run OAuth (Claude Code, claude.ai) already pair well: the consent page signs Eric
in with IndieAuth and he picks vault, profile and expiry. This proposal gives the same approval to
programs that cannot open a browser.

## 2. The proposal in one paragraph

Add the OAuth 2.0 device authorization grant (RFC 8628) to the named remote's authorization
server, issuing a **service token** rather than OAuth tokens. `vulcan hub pair` asks for a grant
and prints a short code; the hub asks Eric; he approves (possibly narrower) or rejects; the
requester's poll receives the token once and writes it to its token file. The result is exactly
the grant `create-token` makes today, so nothing downstream changes.

## 3. Flow

1. **Request.** `vulcan hub pair --remote <url> --name <grant> --profile <p> [--expires 90d]
   [--token-file <path>]` posts to `<issuer>/pair` with name, profile, expiry, and a
   self-declared host label. The hub stores a pending request and returns a `device_code`
   (256-bit, kept by the requester only in memory), a `user_code` (8 characters from an
   unambiguous alphabet, `WDJB-MJHT`), an expiry (10 minutes) and a poll interval (5 s).
   The requester prints the code and the approval URL and polls.
2. **Ask.** The hub makes a **permission ask** (hub-attention §4.2) to the approvers (§5):
   "Pair `sprite-knap` on vault grimoire, profile `agent`, 90 days, from 203.0.113.7
   (self-declared host `sprite-knap`)". It is delivered like any permission ask (Telegram,
   web). It never takes a default, so silence is a rejection.
3. **Approve.** The approver confirms the code (§6), then Approve or Reject. The web page also
   offers **narrowing**: a smaller profile, a shorter expiry, a different name. Nothing can be
   widened past the request or the remote's ceiling.
4. **Receive.** The next poll with the `device_code` returns the token once
   (`vst_<grant id>_<secret>`) and the request is deleted; the grant keeps only the hash, as
   today. `vulcan hub pair` writes it with mode 0600 to `--token-file` (default: the path the
   remote's client config reads) and never prints it. A second poll gets `expired_token`.
5. **Audit.** Each step is a hub event (`pair.requested`, `pair.approved` with the approver and
   any narrowing, `pair.rejected`, `pair.expired`, `pair.redeemed`) and a request-log line.

Poll errors follow RFC 8628: `authorization_pending`, `slow_down`, `access_denied`,
`expired_token`. A Rust client in `vulcan-app` serves the CLI and any other Vulcan program; a
non-Vulcan client only needs two POSTs.

## 4. What may be requested

- **A profile, a name and an expiry.** Expiry is at most the consent page's longest choice (a
  year); the default is 90 days.
- **No roles.** Hub roles are declared in the synced vault config (`[hub.roles]`), so holding a
  role is a reviewed config change, not something a token request can carry. A paired grant that
  should hold `@dispatcher` is added to `holders` by a commit, as today.
- **A ceiling per remote:** `[mcp_remote.pairing] profiles = ["agent", "researcher"]` lists what
  pairing may ask for; default is empty, which turns pairing off. `unrestricted` and any profile
  with `urgent`, `choices` or `ask_default` cannot be listed (config validation refuses it), so
  authority-carrying grants still need `create-token` at a shell.
- **Rate limits:** at most 3 pending requests per remote and 10 requests an hour per source
  address; further requests get `slow_down` and make no ask. Per-remote limits stop a flood of
  asks to Eric even from many addresses.

## 5. Who approves

The humans in the vault's `operator` role, who already read everything and rebind grants. The
ask goes to each of them; the first answer settles it and the others' cards show the outcome.
A per-vault `[mcp_remote.pairing] approvers = ["human:eric"]` may narrow this but not name
agents: an agent approving another agent's token would let one grant mint others.

## 6. Phishing resistance

The known attack on device flows: someone starts a request and gets the victim to approve it.
Here the approver is never sent a link by the requester; the hub asks him itself, so the attack
is "approve a request you did not start". Three measures:

- **Code matching.** The ask does not show the code. On Telegram it shows three codes, one real,
  and Approve needs a tap on the one the requester printed; on the web it needs the code typed.
  An unexpected request can then only be rejected: Eric has no code to match. This is number
  matching from MFA push fatigue, and it binds the approval to the terminal Eric is looking at.
- **Observed facts first.** The ask leads with what the hub saw: source address, time, vault.
  Citadel sits behind a proxy and the daemon reads no forwarded-address header today, so this
  needs a small `trusted_proxies` setting to be worth showing. The requester's host label comes
  after, marked self-declared.
- **Expiry and one use.** The code lives 10 minutes and redeems once; a rejection or expiry is
  final.

For sprites, the requester is the sprite's own `vulcan hub pair`, whose output the starting
agent relays to Eric together with the code. The code match still holds: the relayed code has to
match the pending request that came from the sprite's address.

## 7. Renewal

`vulcan hub pair --replace <grant>` presents the current token with the request. The ask reads
"Renew `gandalf-agent` (unchanged: profile `agent`, 1 year)" and approval performs the existing
`create-token --replace` rebind (read state, subscriptions, asks carried over) and returns the
new token to the same file. A renewal may not widen the old grant. This replaces the yearly
"Eric approves, Gandalf vaults, Gandalf deploys" round for agents.

## 8. Relation to other token paths

- **Gandalf's vaulted tokens:** services deployed by Ansible (Citadel's own daemons, n8n) keep
  `create-token` plus the vault: their token must survive a host rebuild without a human, and
  the inventory is their source of truth. Pairing is for agents and sprites, whose tokens live
  with them. A token that moves from pairing to the vault is just copied once by Gandalf.
- **NTF.6 `token create --forward`:** separate and unchanged. Forward tokens are REST API tokens
  on a vault's token store, not MCP grants, carry no profile and are made once per device by the
  person setting the device up. A later slice could let `vulcan notify pair` use the same ask
  and code matching for them; it is not part of this proposal.

## 9. Changes, if built

- `vulcan-app`: the pending-request store (device state beside the grant store, not the cache;
  requests are not secret but hold the `device_code` hash), the endpoints, the client.
- `vulcan-daemon`: `/pair` and `/pair/token` on the named remote's issuer, rate limits, the ask.
- `vulcan-cli`: `vulcan hub pair`, and `vulcan mcp connections pairing list|reject` for the
  pending requests.
- Hub: the permission ask with code choices (a new ask origin, `pairing`), the events.
- Docs: `docs/guide/mcp*.md`, the hub skill in `docs/assistant/skills/`, the renewal runbook.

Tests: the RFC 8628 state machine (pending, slow_down, denied, expired, redeemed once); narrowing
never widens; code mismatch cannot approve; the per-remote and per-address limits make no ask;
`--replace` needs the old token and carries the principal; the token file is 0600 and the token
never appears in output, logs or hub events.

## 10. Questions for Eric

1. Build it at all, or keep `create-token` plus Gandalf for the few agents there are?
2. Approvers: the `operator` role (only you today), as proposed?
3. Renewal: one tap as proposed, or automatic for an unchanged renewal presented with a valid
   token?
4. Which profiles may pairing request on Grimoire: `agent` and `researcher`?
