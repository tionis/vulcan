# Stable releases signed in CI with their own key

Status: accepted, 2027-01-01, after one adversarial review (§11); Eric answered the open questions
the same day (§12). Slices 1 (trust), 2 (signer CI mode) and 3 (workflow and environment) are
implemented; slice 4 (docs) is open. Eric asked (2027-01-01) for CI to sign stable releases, with a key of its own: if stable signing moves away from GitHub, the CI
key is dropped and releases are signed with the operator's local key again, without touching the
keys that stay. This supersedes the out-of-scope note in [`release-flow.md`](release-flow.md) §2
(2026-12-30: no combined local-and-CI workflow; the standby key was to keep a later move cheap).

The update-channel contract of [`update-channels.md`](../specs/update-channels.md) does not change:
one descriptor per release, envelope signatures, clients that accept any one signature from a key
they trust for the channel. What changes is who holds a stable key and where the approval happens.
That spec's stable signing section is rewritten in slice 1 (§10).

## 1. Decisions

- **A new key, only for CI.** `stable-ci-2027-01`, an Ed25519 key that exists only as a GitHub
  Actions secret. It signs stable releases and nothing else. Neither `stable-2026-10` (the card)
  nor `stable-2026-12` (the offline standby) ever goes to CI. Both keep their present roles: the
  card is the operator's local signer, the standby is the recovery path if the card is lost.
- **One signer per release.** CI signs alone with `stable-ci-2027-01`. The operator may still sign
  a release locally with the card instead (§6); there is no dual signing in the normal path.
- **Approval is a GitHub environment review.** The signing job runs in a protected environment
  whose only required reviewer is Eric. Approving the deployment replaces the `[y/N]` prompt and the
  card touch. Pushing a tag alone never signs anything.
- **Leaving is a trust removal.** To move stable signing off GitHub: delete the secret and the
  environment, sign the next release with the card, and remove `stable-ci-2027-01` from the trusted
  keys in that same release (§7). No other key changes.
- **One recovery copy of the CI key, in the operator's Bitwarden.** It exists so the secret can be
  set again without a new key, for example after a repository rename or when the environment has to
  be recreated. There is no copy in Grimoire. If both copies are lost, the operator signs with the
  card and, if CI signing should continue, generates a successor key, trusted from the next
  release.
- **Rotation without an overlap release.** `update-channels.md` rotates stable keys through an
  overlap release carrying both signatures. Adding or removing the CI key needs none: the card key
  stays trusted throughout and signs the release that changes the trust list.

## 2. The key

| | |
|---|---|
| key ID | `stable-ci-2027-01` |
| algorithm | `ed25519` (raw Ed25519 over the payload, as `main-2026-09` signs) |
| channel | `stable` only |
| created by | Eric (`openssl genpkey -algorithm ed25519`); agents never see the private key |
| custody | GitHub secret `VULCAN_STABLE_CI_SIGNING_KEY_PEM` in the `stable-release-signing` environment of tionis/vulcan; recovery copy in the operator's Bitwarden only |
| trusted from | v0.7.1, if its public key is on `main` before the 0.7.1 release commit |

`ed25519` rather than `sshsig-ed25519`: the rolling signer already signs from a PEM file in CI and
no ssh-agent is needed on a runner. The Rust client accepts either algorithm for any trusted key
(`verify_signatures` in `vulcan-app/src/update.rs`). The Python side does not yet: it pins
`sshsig-ed25519` for every stable key (`STABLE_KEYS` in `sign_stable_release.py`, used by the
signer, by `verify_descriptor_signatures` and by `apt_repository.py`). §5 fixes that.

**Timing.** The key is only useful once clients trust it. Adding it before 0.7.1 is cut costs
nothing: 0.7.1 is signed by the card as usual, its binaries trust the CI key, and 0.7.2 can be the
first CI-signed release. Added later, the first release that trusts it is again card-signed.

**Clients that skip 0.7.1.** The client fetches only `releases/latest/download/…`. A client on
0.7.0 or older does not trust the CI key, so once `latest` is CI-signed its `vulcan update` fails
verification and it needs one checksummed manual installation; it cannot step through an older
release. This is the same cost `stable-2026-09`'s retirement had. Accepting it is deliberate
(pre-alpha). Signing every release with both CI and card for a transition period would avoid it but
needs the card and defeats the point.

## 3. The workflow

A new workflow, `.github/workflows/sign-stable-release.yml`, with two jobs and
`concurrency: { group: stable-release-signing, cancel-in-progress: false }`, so an automatic run
and a manual rerun never sign at the same time.

**Trigger.** `workflow_run` on `Release` completing, and `workflow_dispatch` with a `tag` input for
reruns and for releases whose first attempt failed. Both run the workflow file and the signer code
from `main`, never from the tag: a `workflow_run` job runs in the default branch's context, and the
environment's branch policy admits only `main`.

**Job `validate`** (no environment, no secret; `permissions: contents: read, actions: read`).
Runs `sign_stable_release.py --ci --validate-only`, which needs no key file (§5). For a
`workflow_run` event it requires event `push`, conclusion `success` and a head branch that is a
`vX.Y.Z` tag. For both triggers it resolves the tag through the API and requires: an annotated tag
`vX.Y.Z`, a commit with the subject `release: Vulcan X.Y.Z` on `main`'s first-parent history, and a
successful `release.yml` run for that tag. It prints the approval summary (§4) to the job summary
and exposes it as a job output; if the release is already signed by a trusted key it says so and
`sign` is skipped.

**Job `sign`** (`needs: validate`, `environment: stable-release-signing`;
`permissions: contents: write, actions: write`). GitHub holds it until Eric approves; the approval
page links the run, whose `validate` summary is what he approves. After approval it materialises
the secret into a mode-0600 file under `$RUNNER_TEMP` that a trap deletes, and runs
`sign_stable_release.py --ci --signing-key <file> --approved-summary '<job output>'`. The signer
recomputes the summary and refuses unless it equals the approved one (nothing moved while the job
waited), signs once, uploads the descriptor, promotes the release to `latest`, dispatches the stable
apt and container workflows (`actions: write` lets `GITHUB_TOKEN` dispatch them) and waits for the
public descriptor, as the local signer does.

**Environment `stable-release-signing`.**

- required reviewers: Eric; "prevent self-review" off (Eric's token pushes the tags)
- deployment branches: `main` only
- secret: `VULCAN_STABLE_CI_SIGNING_KEY_PEM`, nothing else
- a pending approval expires after 30 days; a stale release is signed by a `workflow_dispatch` rerun

## 4. The approval summary

Today's `release_summary` holds the tag, commit, version, archive count, the linux-x86_64 SHA256
and the current `latest` tag; the in-process recheck covers the rest. Across two jobs that is not
enough, so CI mode's summary also holds the tag object ID, the commit subject, and the name, size
and SHA256 of every release asset the descriptor covers. Because it includes `latest_tag`, an
approval fails if another release was promoted while it waited; the operator reruns.

## 5. Signer changes

`sign_stable_release.py` gains a CI mode; the local mode stays as it is, including having no
`--yes`.

- `StableKey` gains an `algorithm` field: `sshsig-ed25519` for the card and standby keys,
  `ed25519` for `stable-ci-2027-01` (`first_version (0, 7, 1)`). `STABLE_KEYS` and the signer's
  `expected_keys` are derived from it, so verification (the signer's already-signed check and
  `apt_repository.py`) accepts all three keys with their own algorithms.
- The keys a mode may **sign** with are separate from the keys that may **verify**: local mode
  signs only with `sshsig-ed25519` keys through ssh-agent, CI mode only with `ed25519` key files.
  Verification always uses the full ring, so a local run after a CI signature reports
  `already_signed` and a CI run after a local signature does the same.
- `--ci` replaces the terminal prompt by `--approved-summary`: the signer recomputes the summary
  after its own checks and refuses unless it equals the approved one. There is no local-tag check
  (CI has no independent clone); the tag checks of §3 are done in Python, not in workflow shell.
- `--validate-only` checks key IDs against the ring without a key file and runs every check up to
  the summary; it never signs.
- `--signing-key <pem>` selects the file signer, as in `sign_rolling_release.py`.
- The report gains `signed_by: "ci"` or `"operator"` and, in CI mode, the run URL.

`vulcan-cli/src/commands/update.rs` gains the `("stable-ci-2027-01", "stable", "<raw key>")`
entry; its test then expects four keys.

## 6. Signing locally still works

The card path is unchanged: `sign_stable_release.py --tag vX.Y.Z` from the clone that created the
tag. The operator uses it when CI is unavailable, for the trust-bootstrap release 0.7.1, and after
leaving GitHub. If both paths race, the concurrency group serialises CI runs, and whichever signer
comes second finds the release already signed by a trusted key and stops (the existing
`approved_already_signed` check); it never re-signs. If the CI run for a tag is still pending when
the operator signs locally, the operator rejects the pending deployment.

## 7. Leaving GitHub, or rotating the CI key

1. Delete the `stable-release-signing` environment (its secret goes with it) and the workflow.
2. Remove `stable-ci-2027-01` from `TRUSTED_UPDATE_KEYS` and `STABLE_KEY_RING`, and record the
   removal in the spec's stable trust history.
3. Cut the next release and sign it locally with the card.

Clients that update past that release no longer trust the CI key. Clients that do not update
still do; a leaked CI key could sign a descriptor for them, but the descriptor URL is
`github.com/tionis/vulcan/releases/latest`, so using it also needs write access to that
repository's releases. If the descriptor URL itself moves off GitHub, the last release published
on GitHub (which carries the new URL) must stay `latest` there, or old clients strand. To rotate
rather than leave, add the successor key in step 2 instead of only removing the old one.

## 8. Threat model, honestly

- **Outsiders** need a tag push and Eric's approval. Forks and pull requests cannot reach the
  environment; its branch policy admits only `main`.
- **Someone with write access** (which today means Eric and the agents that push as him) can push
  a tag and open a pending deployment, but not approve it.
- **Agents hold Eric's admin `gh` token.** With it they could approve a pending deployment, drop the
  reviewer rule, replace the secret, or change the workflow on `main` before an approved run. The
  environment review therefore stops accidents and outsiders, not a compromised agent on Eric's
  machine. This is the exposure the rolling key has today and fits Eric's stance on his own agents.
  Mitigation: auto-mode deny rules for `gh api */pending_deployments*` and `gh api */environments*`,
  and the standing rule that agents never approve deployments or change environments.
- **A compromised GitHub Actions or a malicious action in the workflow** can read the secret. The
  workflow uses only pinned first-party actions plus the repository's own Python, like the
  rolling signer, and the secret is materialised only in `sign`, after approval.
- **Compared with the card**, the gain is convenience (no card, no workstation), the loss is that
  GitHub and Eric's token become sufficient to sign a stable release. Leaving (§7) bounds it.

## 9. Tests

- Key ring: the CI key's algorithm is `ed25519`; `check_key_trust` refuses it alone for v0.7.0 and
  accepts it for v0.7.1; local mode refuses to sign with it and CI mode refuses the card keys.
- Verification: a stable descriptor signed only by the CI key verifies in the signer's
  already-signed check and in `apt_repository.py`; a local run after a CI signature reports
  `already_signed` (and the reverse).
- `--validate-only` succeeds with no key file present and never signs.
- CI tag checks: a lightweight tag, a wrong subject, a commit off `main`'s first parent, a tag that
  is not `vX.Y.Z`, a `workflow_run` with event other than `push` or a failed conclusion, and no
  successful `release.yml` run are each refused.
- Approved summary: a difference in any field (tag object, commit, subject, one asset digest,
  `latest_tag`) is refused; a match signs once; package dispatch happens after promotion.
- Client: four trusted keys; a descriptor signed only by the CI key verifies on `stable` and fails
  on `main`.
- Workflow: `actionlint`, and a `workflow_dispatch` on an already-signed tag, which must end in
  `validate` with "already signed".

## 10. Slices

1. **Trust (before 0.7.1).** Eric generates the key and sends the public key. One commit adds it
   to `TRUSTED_UPDATE_KEYS`, adds `algorithm` to `StableKey` with the new key, fixes the Python
   verification paths (§5, first two points, with their tests), and rewrites the stable signing
   section of `update-channels.md` (the CI key and its custody, the end of "no Actions secret or
   unattended stable signer", rotation without overlap, the standby no longer described as the path
   to CI) and `release-flow.md`'s out-of-scope note.
2. **Signer CI mode**: `--ci`, `--validate-only`, `--approved-summary`, the extended summary, the
   tag checks, with their tests.
3. **Workflow and environment.** Eric creates the environment, its reviewer rule and the secret
   (settings and secret changes are his). Then the workflow commit.
4. **Docs.** `docs/release-checklist.md` gets the CI path as the default and the card path as the
   fallback; Grimoire's Secrets.md gets a row for the key: working copy the GitHub secret, recovery copy in
   Bitwarden only, restored with `gh secret set VULCAN_STABLE_CI_SIGNING_KEY_PEM --env
   stable-release-signing`.

Slice 1 must land before 0.7.1 is cut. The first CI-signed release is 0.7.2 at the earliest.

## 11. Review record

One adversarial review (2027-01-01). Fixed in this revision: the Python side pinned
`sshsig-ed25519` for every stable key, so a CI signature would have failed the signer's own checks
and the apt publisher (§2, §5); a `ci` flag that filtered the key ring would have broken the
already-signed race handling (§5, §6); the validate job's dry run needed a private key it does not
have (`--validate-only`); permissions and concurrency were unspecified (§3); the claimed escape
hatch for clients that skip 0.7.1 does not exist (§2); the approval summary lacked most digests and
the tag object (§4); self-review prevention would block Eric (§3); the CI tag checks had no tests
(§9); the threat model understated what Eric's token allows (§8); existing specs that contradict
this were not scheduled for rewriting (§10); leaving GitHub could strand old clients (§7).

## 12. Decisions by Eric (2027-01-01)

- The key is named `stable-ci-2027-01`.
- It gets one recovery copy, in his Bitwarden (§1), for re-setting the secret after a repository
  rename or a recreated environment.
- Clients that skip 0.7.1 needing one manual installation is accepted (§2).
