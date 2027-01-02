# Hub pairing: a new agent gets a token Eric approves

Status: accepted 2027-01-02 (Grimoire task `vulcan-hub-pairing`; Eric's answers in §11, relayed by
the Grimoire agent). Revised the same day after an adversarial review: the approver now **enters
the code** (the RFC 8628 pull model) instead of being pushed an ask, which removes ask spam, the
three-code guess and quiet-hours expiry (§11 notes the change). Extends the service tokens of
[`mcp.md`](../specs/mcp.md) §12 and the principals of
[`hub-attention.md`](../specs/hub-attention.md) §3.1.

## 1. The problem

An agent that cannot run OAuth (a sprite, a script, `[hub.remote]` of a local agent) reaches the
hub with a service token. An operator can make one with `vulcan mcp connections create-token` or
the web app's *Create token* form (`hub_web.rs` `web_create_token`), but the token then has to
reach the agent: vaulted and deployed by Gandalf, or pasted through a terminal, chat or
clipboard. Renewal is worse: the web form cannot replace, so each yearly renewal is a shell
command plus a deploy.

Agents that can run OAuth already pair well through the consent page. This gives programs that
cannot open a browser the same approval, and the token never passes through a person.

## 2. The proposal in one paragraph

An RFC 8628-shaped device flow on the named remote's issuer, issuing a **service token**.
`vulcan hub pair` asks for a grant and prints a short code; Eric enters that code in the web app,
sees what is asked, and approves (possibly narrower) or rejects;
the requester's poll receives the token once and writes it to its token file. The result is the
grant `create-token` makes, so nothing downstream changes. It is "RFC 8628-shaped", not RFC 8628:
there is no `client_id` and no OAuth token, and the issuer does not advertise a
`device_authorization_endpoint`, so generic OAuth clients never try it.

## 3. Flow

1. **Request.** `vulcan hub pair --remote <url> --name <grant> --profile <p> [--vault <v>]
   [--expires 90d] --token-file <path>` posts JSON to `<issuer>/pair`: name, profile, vault
   (required when the remote exposes more than one), expiry, and a host label. The daemon checks
   them (§4) and keeps a pending request **in memory only**. It returns a `device_code` (256-bit,
   held by the requester in memory), a `user_code` (8 characters from an unambiguous alphabet,
   `WDJB-MJHT`, about 40 bits, unique among pending requests), a 10-minute expiry and a 5-second
   interval. The requester prints the code and `<endpoint>/app/pair`, and polls
   `<issuer>/pair/token`. Nothing is sent to anyone: an unclaimed request is invisible.
2. **Claim.** An approver (§5) enters the code on `<endpoint>/app/pair`, signed in through
   IndieAuth. This is the only approval path: the Telegram bot is gone (NTF.5, hub delivery is
   web only since 2027-01-01), and an agent's chat would make that agent an approver. A wrong
   code is counted (5 wrong codes an hour per approver, then the form locks for the hour) and
   says only "no such request". A right code shows the request (§6), with the page's own Approve
   and Reject buttons, not a hub ask.
3. **Approve.** The web page also offers narrowing: a smaller profile from the allowed list, an
   earlier expiry. The name cannot be changed (§4). Approving rechecks everything in §4 against
   the configuration of that moment.
4. **Redeem.** The next poll creates the grant, in the grant store, and returns the token
   (`vst_<grant id>_<secret>`) with `Cache-Control: no-store`. The secret stays in memory for two
   minutes so a poll whose response was lost can fetch it again with the same `device_code`; after
   that, or after a successful re-fetch, it is dropped and further polls get `expired_token`. An
   approved request keeps a two-minute redemption window even if its ten minutes run out.
   `vulcan hub pair` writes the token atomically (temporary file, rename, mode 0600) and never
   prints it. It refuses an existing token file; only a renewal (`--replace`, §7) replaces that
   grant's own token file, atomically.
5. **Audit.** Only claimed requests leave a durable trace: a request-log line (the MCP request-log
   schema with `method = "pair.approved" | "pair.rejected" | "pair.redeemed"`, the approver, the
   grant name, profile, vault, narrowing) and, for `pair.redeemed`, the grant store's own record.
   No hub events. Unclaimed, refused and over-limit requests touch only in-memory counters, so the
   endpoint cannot grow any stream or log. Codes, `device_code`, tokens and their hashes are never
   logged.

Poll errors: `authorization_pending`, `slow_down` (polling faster than the interval),
`access_denied`, `expired_token`. A refused request gets 400 `invalid_request` or 429. `/pair`
takes only `application/json` and applies the listener's Origin policy, so a web page in Eric's
browser cannot start one. A daemon restart drops every pending request; the requester sees
`expired_token` and asks again.

## 4. What may be requested

Pairing is **off unless the device turns it on**, in the remote's entry in `daemon.toml`
(device-local, like `bind`), never in the synced vault config, so no clone's commit can open an
endpoint on Citadel:

```toml
[[mcp_remote]]
id = "grimoire"
# bind, public_url, authentication, vaults …
[mcp_remote.pairing]
enabled = true
profiles = ["agent", "researcher"]   # what pairing may hand out
max_expiry = "1y"                    # 90d when unset
```

On a vault's opt-in the same table is inline:
`mcp_remote = { bind = "…", pairing = { enabled = true, profiles = ["agent"] } }`.

- **Profiles:** one of `profiles`, within the remote's ceiling. A listed profile that allows
  `urgent`, admin tools (`admin_tools = true`), `address = "all"` or host execution is dropped
  from pairing with a `vulcan doctor` diagnostic, not a config error, so a later commit that widens
  a profile switches pairing for it off instead of breaking the vault config. Authority beyond
  that still takes `create-token` by an operator.
- **Vault:** one the remote exposes.
- **Name:** the grant-name alphabet and length (agent-hub §3). Refused when any grant in the store,
  active or revoked, has or had that name, or when `grant:<name>` appears among `[hub.roles]`
  holders: roles and addresses follow grant names (`caller_roles`, address resolution to the
  newest active grant of a name), so a fresh request must never take over an expired grant's name
  and its roles. Renewal (§7) keeps its own name.
- **No roles.** Roles are in the synced vault config; a paired grant joins one by a commit.
- **Limits:** at most 5 pending requests per remote and 10 requests an hour per source address,
  both in memory. Behind a proxy, the source address is the forwarded one only from a configured
  trusted proxy (§9); until then the per-address limit is effectively per remote.

## 5. Who approves

A human in the vault's `operator` role, signed in on the web app with that human's IndieAuth `me`. The grant records the approving
human as its approver, and its subject stays the remote's identity as today. When the role holds
no human, pairing is unavailable and `vulcan doctor` says so. Agents cannot approve through
pairing. (Someone with a shell on the hub's device can act as Eric anyway, as with `create-token`.)

## 6. Phishing resistance

The attack on device flows is getting someone to approve a request they did not start. With the
pull model the approver only ever acts on a code he typed in, and the page then shows:

- **What the hub saw:** when the request came, its source address when known (§9), the vault.
- **What is asked:** name, profile, expiry, in the page's own chrome.
- **What the requester says:** its host label, limited to the grant-name alphabet and shown apart,
  marked self-declared, so it cannot imitate the lines above.

A code read off one's own terminal is safe. A **relayed** code (a sprite's code that its starting
agent passes on) is only as trustworthy as the relayer: whoever supplies the code chooses which
request Eric approves. Sponsored pairing closes that gap:

- **Sponsor:** `vulcan hub pair --sponsor <grant>` names an agent grant. The request is not
  claimable until the sponsor confirms it with an authenticated hub call (`pair_confirm`, giving
  the code) within the ten minutes, and the page then shows "sponsored by grant:grimoire-agent
  (confirmed)". A sprite started by an agent pairs with that agent as sponsor; an attacker's
  request then needs the sponsor's token, not just Eric's typing.
- Without a sponsor, the page says "not sponsored: approve only a code you read yourself".

## 7. Renewal

`vulcan hub pair --replace` sends the request **authenticated with the current token** (Bearer).
The grant to replace is exactly the grant that authenticated, and it must be a service token
(never an OAuth grant). Renewal is possible only in the last 30 days before expiry, keeps the
name, and cannot widen profile or vault. The page reads "Renew `gandalf-agent` (unchanged: profile
`agent`, 1 year)" and shows where the old grant was last used next to where the request came
from, so a thief renewing a stolen token from elsewhere stands out. Approving is one entry of the
code, never automatic (§11). Redemption performs the existing `--replace` rebind (read state,
subscriptions, asks carried over, hub-attention §3.1), recorded with the approving human as `by`,
and revokes the old token; the two-minute re-fetch window of §3 covers a lost response.

## 8. Relation to other token paths

- **Gandalf's vaulted tokens:** services deployed by Ansible keep `create-token` plus the vault;
  their token must survive a host rebuild without a person. Pairing is for agents and sprites.
- **NTF.6 `token create --forward`:** separate and unchanged (REST tokens, no profile, made once
  per device). A later slice could reuse the claim page for them; not part of this design.

## 9. Changes

- **Address plumbing** (real work, first): `McpHttpRequest` carries no peer address today. Pass
  the peer address through the listener and codec, and add a device-local `trusted_proxies` list
  so `X-Forwarded-For` is read only from those.
- **Renewal orchestration:** the `--replace` rebind (`replaced_connection`, `bind_replacement`,
  `undo_binding`) lives in `vulcan-cli/src/commands/mcp_remote.rs` and records `cli@<device>`.
  Move it into daemon or app code with a `by` argument; the CLI and pairing both call it.
- **Grant store** (`vulcan-daemon/src/mcp_state.rs`): `create_service_token` gains the
  approver, the "name ever used" check, and a "replaces must be a service token" check.
- **Daemon:** the pending store (memory), `/pair`, `/pair/token`, `/app/pair` claim and approve
  routes, limits, `pair_confirm` for sponsors.
- **Web app:** the Pair page (code entry, request card, narrowing).
- **CLI:** `vulcan hub pair [--replace] [--sponsor]`; `[hub.remote] token_file` beside
  `token_env` (the hub config denies unknown fields, so older readers of a vault that uses it
  fail: note it in the upgrade notes).
- **Docs:** `docs/guide/mcp*.md`, `docs/guide/agent-hub.md`, the agent-hub skill, the renewal
  runbook in Grimoire.
- **Unavailable** where the vault's hub is a `[hub.remote]` or disabled for sponsor confirmation,
  and on a remote without pairing enabled; `vulcan hub pair` says which.

## 10. Tests

- The state machine: pending, slow_down, denied, expired, approved-then-expired (redeemable for
  two minutes), redeemed, re-fetch within and after the window, restart drops pending.
- Approval rechecks configuration changes made while pending; narrowing never widens.
- Names: a revoked grant's name, a role holder's name and a duplicate are refused.
- Renewal: only with the replaced grant's own token, only service tokens, only in the window,
  never wider; the rebind carries the principal and records the approver.
- Limits: per remote, per address (with and without a trusted proxy), wrong-code lockout; none of
  them writes anything durable.
- Secrets: tokens and codes never appear in output, logs, request-log lines or hub streams; the
  token file is written atomically with mode 0600.
- Sponsors: an unconfirmed sponsored request cannot be claimed; a confirmation by another grant
  does not count.

## 11. Decisions

Eric, 2027-01-02, relayed by the Grimoire agent:

1. **Build it.**
2. **Approvers:** the `operator` role.
3. **Renewal:** one approval, never automatic.
4. **Profiles on Grimoire:** `agent` and `researcher`. If Citadel's `agent` profile carries one
   of the capabilities §4 excludes, pairing refuses it and this needs a second look.

Changed after the decision, by the review: the approver **types the code** on the web app's Pair
page (the only path; Telegram was removed) instead of tapping a pushed ask; pairing is enabled per
device in `daemon.toml`, not in the vault config; renewal in the last 30 days only; sponsored
pairing for relayed codes.

Eric confirmed the pull model on 2027-01-02: the web Pair page now, and later a `pair` command on
a chat platform once one carries hub delivery again (the same claim step, from a chat mapped to an
operator human).
