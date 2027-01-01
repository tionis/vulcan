# Vulcan update channels

Status: version 1, implemented for portable Vulcan archives.

This contract separates *which release stream a user follows* from the forge, package registry, or
installer used to deliver it. The canonical streams are:

- `stable`: immutable, version-tagged releases. This is the default channel for ordinary builds
  and the future default for package registries.
- `main`: one replace-in-place development prerelease built from the newest eligible `main`
  commit. It is opt-in, may disappear or be replaced, and is not a supported rollback boundary.

Additional channels require a new client release. Remote metadata cannot invent a channel or lower
the client's local trust policy.

## Discovery

The canonical descriptors are named `vulcan-update-channel.json`:

| Channel | Descriptor |
| --- | --- |
| `stable` | `https://github.com/tionis/vulcan/releases/latest/download/vulcan-update-channel.json` |
| `main` | `https://github.com/tionis/vulcan/releases/download/rolling-main/vulcan-update-channel.json` |

A client may use an explicit HTTPS descriptor URL for mirrors and tests, but still supplies the
expected channel independently. Redirects remain HTTPS and are bounded.

## Signed envelope

The descriptor is a strict JSON object. Unknown fields are rejected by the reference client.

```json
{
  "schema_version": 1,
  "payload": "<base64 of the exact UTF-8 payload bytes>",
  "signatures": [
    {
      "algorithm": "ed25519",
      "key_id": "release-2026",
      "signature": "<base64 Ed25519 signature over the decoded payload bytes>"
    }
  ]
}
```

Signatures cover the decoded payload bytes directly. Consumers must not parse, reserialize, or
otherwise canonicalize those bytes before verification. Publishers currently emit compact JSON
with lexicographically sorted keys, but that encoding is a publisher rule rather than part of
signature verification. Multiple signatures permit an overlap window during key rotation. A
signature is trusted only when both its `key_id` and Ed25519 public key match a key compiled into or
otherwise configured by the client.

Two signature algorithms exist, both over Ed25519 keys:

- `ed25519`: `signature` is the base64 raw 64-byte Ed25519 signature over the payload bytes.
- `sshsig-ed25519`: `signature` is the base64 binary (de-armored) blob that
  `ssh-keygen -Y sign -n vulcan-update@tionis.dev` emits for the payload bytes, as specified by
  OpenSSH's `PROTOCOL.sshsig`. The client requires signature version 1, the exact namespace
  `vulcan-update@tionis.dev`, an empty reserved field, the `sha512` message hash, an `ssh-ed25519`
  key equal to the trusted key, and no trailing bytes. This lets a key that never leaves a
  smartcard sign through `ssh-agent`, and the namespace keeps signatures that key makes for other
  purposes (such as Git commits) from authorizing updates.

Unknown algorithms are ignored, so an envelope can carry signatures that older clients skip.

The decoded version-1 payload is:

```json
{
  "schema_version": 1,
  "product": "vulcan",
  "channel": "stable",
  "version": "0.2.1",
  "source_commit": "<40 hexadecimal characters>",
  "published_at": "2026-08-31T20:00:00Z",
  "prerelease": false,
  "artifacts": [
    {
      "target": "x86_64-unknown-linux-gnu",
      "kind": "archive",
      "format": "tar.gz",
      "url": "https://example.invalid/vulcan-0.2.1-x86_64-unknown-linux-gnu.tar.gz",
      "sha256": "<64 hexadecimal characters>",
      "size": 123456,
      "top_level_directory": "vulcan-0.2.1-x86_64-unknown-linux-gnu"
    }
  ]
}
```

The payload contains exactly one portable `archive` record for each supported target. Version 1
supports `tar.gz` and ZIP archives. Artifact URLs use HTTPS, and the declared size, SHA-256 digest,
top-level directory, target, and exact executable member are verified before replacement. Metadata,
archives, and extracted executables have independent size bounds.

## Client policy

`vulcan self-update` is only for a manually installed portable executable. Package-managed installs
must use their package manager so its database and packaged files remain coherent.

The client performs these checks in order:

1. fetch a bounded envelope over HTTPS;
2. verify an Ed25519 signature against local trusted keys when signatures are required;
3. validate product, schema, expected channel, semantic version, source commit, and exact target;
4. require the available semantic version to be newer than the running build;
5. download the bounded archive and verify its exact size and SHA-256 digest;
6. extract only the expected regular-file executable within a bounded expanded tar stream; and
7. acquire a same-directory update lock, stage and sync a new file, preserve executable
   permissions, and replace the running path with rollback on installation failure.

An explicit `--allow-downgrade` is required to reinstall the same version or move backwards. This
also makes replayed older signed metadata non-mutating by default. `--dry-run` downloads and verifies
the complete artifact but does not change the executable. A daemon using the old process image must
be restarted after a successful update.

`--allow-unsigned` is a local, explicit checksum-only exception. It does not become part of channel
metadata and cannot be requested by a server. HTTPS and SHA-256 protect transport and detect damaged
bytes, but without a trusted signature they do not authenticate a compromised forge or publisher.

## Publication and package registries

Stable release versions use the workspace semantic version. A rolling build increments the next
patch position and appends `-dev.<UTC date>.<workflow run>.g<commit prefix>`, for example
`0.1.1-dev.20260831.412.g0123abcd`. Its binary, archives, Debian version, manifest, descriptor, and
release title derive from that one version.

The rolling workflow is scheduled twice a day (GitHub starts scheduled runs hours late on busy days,
and the second run catches a day whose first one found nothing publishable). Its gate
(`scripts/release/rolling_gate.py`) walks back along first-parent `main` from the run's head, at
most 50 commits, to the newest commit whose push CI concluded `success`: push CI on the newest
commit of a busy `main` is usually still running when the schedule fires, and a push of several
commits runs CI only on the last one. It never selects a commit whose CI failed, is still running,
or is missing, and it stops at the commit the signed or staged descriptor already names, so it never
publishes an older build. When nothing newer is publishable the run ends successfully as a skip and
says why in its summary. A manual dispatch can `force` a republish of the published commit and can
`dry_run` the gate, which reports its choice and builds nothing. The gate uploads its decision as
the `rolling-release-gate` artifact for the signing workflow. The workflow reuses the canonical builders and
one fixed `rolling-main` prerelease/tag, uploads the replacement before pruning superseded assets,
and does not repeat the complete test suite. The `rolling-main` tag is created once and then left
immutable: the workflow only replaces that release's assets in place, so ordinary Git fetches never
need a forced tag update and mirrors never observe a moved ref. The tag name deliberately differs
from the `main` branch name so it cannot collide with the source branch. Because the fixed tag no
longer names a build commit, the signing workflow anchors the release to the exact source commit
instead. Once the replacement release is published successfully, the workflow removes the historical
`refs/tags/main` ref if it still exists; it never removes that ref before the replacement is
available.

Future Homebrew, WinGet, APT, or other registries should map their stable/default stream to `stable`
and expose `main` only through an explicit development opt-in. Registries consume the same artifact
manifest and channel meaning, but their native package manager remains responsible for update and
rollback. They must not invoke portable self-replacement behind the package manager.

### APT repositories

`scripts/release/apt_repository.py`, run by the `Apt repository` workflow, keeps two flat APT
repositories (`Suites: ./`) in fixed prereleases: `apt-rolling` (channel `main`) and `apt-stable`
(channel `stable`). Both releases stay prereleases so `releases/latest`, which the stable update
channel resolves, never points at them. Rolling is published after the rolling signing workflow
succeeds; stable is published from `releases/latest` by a daily run (and on dispatch), because a
stable release becomes latest only after the operator signs it.

Before a build is added, the publisher downloads the whole source release, verifies every signature
on its canonical update descriptor against the channel's compiled keys (Ed25519 for `main`, SSHSIG
for `stable`), and runs the signers' `validate_downloaded_release` with the descriptor's source
commit, which checks every asset, the `.deb` files included, against the release manifest. Each
repository keeps the five newest versions per architecture. Uploads go pool first, then the
indexes, then pruned packages are deleted, so an index never names a missing package. There is no
`Valid-Until`, so an interrupted publisher never makes hosts refuse a repository; the indexes are
replaced in place, and GitHub may serve a stale copy briefly, which `apt update` reports as a hash
mismatch until the next run.

The repository metadata is signed with a dedicated OpenPGP Ed25519 key, never with an update-channel
key: fingerprint `DA3C7472159A52B7F96396E71D565740204F2633`, pinned in the publisher, public half
at `packaging/apt/vulcan-archive-keyring.asc` and as an asset of each repository release. The
private half is the `VULCAN_APT_SIGNING_KEY` secret in the `apt-repository-signing` Actions
environment (deployments from `main` only); the operator keeps an encrypted recovery copy. To
rotate, publish the new public key in `packaging/apt/` next to the old one for at least one
unattended-upgrades cycle, sign the metadata with both keys (`InRelease` accepts several
signatures), then drop the old key. A lost or compromised key means a new key and a manual key
replacement on every host.

The packages carry no maintainer scripts (`package_deb.py` writes only `control`, which a release
test asserts), so an APT upgrade never starts, restarts or enables a service.

### Container images

The `Container image` workflow builds `ghcr.io/tionis/vulcan` with the same triggers as the APT
repositories. `scripts/release/container_image.py` runs the APT publisher's checks on the source
release and puts its two `.deb` files and `packaging/container/Containerfile` into the build
context; buildx installs the package of each target architecture on Debian slim, so an image
contains exactly a checked release package. Rolling builds are tagged with their version and
`rolling`; stable releases with their version, `<major>.<minor>` and `latest`. A version whose tag
already exists is not rebuilt, so the daily run only picks up a newly signed stable release.

## Current signing state

The first dedicated rolling-channel identity was created on 2026-09-01. Its public identity is:

- key ID: `main-2026-09`
- raw Ed25519 public key (base64): `6gbtjy5nGZoT8kFAfYELB5x73S34kjv+/tPn8XEjrg0=`
- SHA-256 fingerprint of the raw 32-byte public key:
  `5486dec9f64d452becdcf091dca0e51ade004baf089cc31ece7ba180d8c7b7f3`
- authority: `main` only; it must never authorize `stable` metadata

The operational private key is stored as the `VULCAN_MAIN_UPDATE_SIGNING_KEY_PEM` secret in the
dedicated GitHub Actions environment `rolling-release-signing`. No plaintext copy is kept on a
workstation (the operator copy was destroyed on 2027-01-01); to sign locally, restore it from a
recovery copy for that run only. The recovery copies are Grimoire's
`secrets/vulcan/update-main-2026-09.pem.gpg`, gpg-encrypted to the operator's key and listed in
Grimoire's `wiki/Infrastructure/Secrets.md`, and a second copy in the operator's Bitwarden.
Private material must never enter this repository, ordinary repository-level secrets, build logs,
or workflow artifacts.

Release builds now embed the public identity in a channel-scoped trusted-key ring. A key is eligible
only for its compiled channel, so `main-2026-09` cannot authorize `stable` even when a cryptographic
signature is otherwise valid. Multiple entries and envelope signatures allow bounded overlap during
future rotations.

The rolling build workflow never publishes an unsigned descriptor under the client-facing name. It
stages its checksum-only envelope as `vulcan-update-channel.unsigned.json` beside the previous
build, whose signed `vulcan-update-channel.json` and referenced archives it deliberately keeps:
GitHub can continue resolving a release download name to a replaced asset for minutes, so a client
reading the old descriptor during the handoff must still find its archives. The next build prunes
that retained generation. The gate also treats a staged descriptor for the same commit as already
built, because only the signer (not a rebuild) can complete it. Its successful completion triggers the separate `sign-rolling-release.yml` workflow, whose only signing job uses
the protected `rolling-release-signing` environment. The job reads the triggering run's
`rolling-release-gate` decision and ends without signing when that run published nothing. Otherwise
it checks out the rolling run's head, requires the selected source commit on its first-parent
history, materializes the environment secret into a mode-restricted ephemeral runner file, invokes
`scripts/release/sign_rolling_release.py --expected-commit <source> --rolling-run-commit <head>`,
and deletes that file when the step exits. A manual dispatch with an explicit full commit ID (and,
for a build of an older commit, the rolling run's head) provides an idempotent repair path.

The signer fails closed unless push CI succeeded for the exact commit supplied as
`--expected-commit` (the published `source_commit`) and the rolling workflow succeeded for
`--rolling-run-commit` (the triggering run's `head_sha`, the same commit unless the gate walked
back). Because `rolling-main` is a fixed channel pointer rather than a
per-build tag, the signer no longer requires the tag to name that commit; it ties the descriptor to
the expected commit and the successful workflow runs instead. It downloads the complete published
release and independently checks the release inventory, canonical manifest, exact
six-archive/two-Debian artifact set, sizes, SHA-256 hashes, `SHA256SUMS`, rolling version, source
commit, channel, timestamp, URLs, layouts, and canonical unsigned staged payload. It then rechecks
the release for races, publishes the signed `vulcan-update-channel.json`, reads the uploaded bytes
back through the API, removes the staged envelope, and polls the public
`releases/download/rolling-main/vulcan-update-channel.json` URL that clients use until it serves the
signed bytes. Failing to converge within ten minutes fails the workflow even though the signature
was published, so origin-side download-path lag stays visible. This check observes only the
runner's own CDN edge: clients behind other edges were observed receiving the previous descriptor
for about a minute after the signer had converged. That lag is benign by construction, because
the previous descriptor is signed and its archives are retained until the following build. An already-valid signature is an inexpensive
idempotent no-op that also removes a leftover staged envelope; any other existing signature fails
closed. No developer workstation,
resident process, or systemd timer participates in the normal rolling release path.

The current stable-channel identity was added on 2026-10-04:

- key ID: `stable-2026-10`
- algorithm: `sshsig-ed25519`
- raw Ed25519 public key (base64): `dk91fcu3uqtH5h0q/FWJ/qjlBb65wGojrngIuiusEU4=`
- OpenSSH public key:
  `ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHZPdX3Lt7qrR+YdKvxVif6o5QW+ucBqI654CLorrBFO`
- OpenSSH fingerprint: `SHA256:HYpEy7eKcHkSUuL1y4ADmFk89G0zkkI0jfVXucG/juQ`
- SHA-256 fingerprint of the raw 32-byte public key:
  `d468ccf04842c27b6c1f2234534c51d425f7b6b68ebf7689a1b05a73303806b6`
- custody: the operator's OpenPGP card, exposed to `ssh-agent` by `gpg-agent`; no private key file
  exists. The signer passes the public key file to `ssh-keygen -Y sign -f`, and the card prompts for
  its PIN or touch.
- recovery: the operator keeps an offline copy of the key, so a lost or broken card is replaced
  by loading that copy onto a new card rather than by a trust reset
- authority: `stable` only; it must never authorize `main` metadata

A standby stable identity was added on 2026-12-30 and is trusted by every release from `v0.7.1`
on. It is the recovery path if `stable-2026-10` is lost, and stable signing can move to it (to
another forge or a new card) without an overlap release:

- key ID: `stable-2026-12`
- algorithm: `sshsig-ed25519`
- raw Ed25519 public key (base64): `mvt0ADRpBCDMEs3vZzTFu1/4a4Tj3lFXiOWETH86DL0=`
- OpenSSH public key:
  `ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJr7dAA0aQQgzBLN72c0xbtf+GuE495RV4jlhEx/Ogy9`
- OpenSSH fingerprint: `SHA256:BvuNE+ctjGlnzG6QPf6UMD59DCBJVIyGNo7NtdgmU60`
- SHA-256 fingerprint of the raw 32-byte public key:
  `fc7cd7498f38b3222b2138f0f6ebd061df9203240213e44199381b6ef38775ff`
- custody: offline only. No working copy exists; the recovery copies are Grimoire's
  `secrets/vulcan/update-stable-2026-12.key.gpg` (gpg-encrypted to the operator's key, listed in
  Grimoire's `wiki/Infrastructure/Secrets.md`) and a second copy in the operator's Bitwarden. The
  OpenSSH key itself has no passphrase.
- authority: `stable` only; it signs nothing until the operator moves stable signing to it with
  `sign_stable_release.py --key-id stable-2026-12`. The signer refuses it as the only signer of a
  release older than `v0.7.1`, whose clients do not trust it.

A CI stable identity was added on 2027-01-01 and is trusted by every release from `v0.7.1` on, for
signing stable releases in GitHub Actions ([design](../design/ci-stable-signing.md)):

- key ID: `stable-ci-2027-01`
- algorithm: `ed25519` (raw Ed25519 over the payload, from a PEM file)
- raw Ed25519 public key (base64): `73gaNsVnwBgNpzB0YI1wNIK701lbtQU0U+RcfPvr39k=`
- SHA-256 fingerprint of the raw 32-byte public key:
  `b5094be4ad42173347f0af503b7f8f5fecf54f25bfb48fe2d66f5865b6a63348`
- custody: the GitHub secret `VULCAN_STABLE_CI_SIGNING_KEY_PEM` in tionis/vulcan's
  `stable-release-signing` environment, whose deployments need the operator's approval; one
  recovery copy in the operator's Bitwarden, for setting the secret again. No other copy exists.
- authority: `stable` only. It signs only in CI: the local signer refuses it, and it never signs
  beside another key. The signer refuses it as the only signer of a release older than `v0.7.1`.
- leaving: to stop signing in CI, delete the environment and its secret, remove this key from the
  trusted keys, and sign that release locally with `stable-2026-10`. No overlap release is needed,
  because `stable-2026-10` stays trusted throughout. If the channel URL itself leaves GitHub, the
  last release published there must stay `latest` so older clients find the new URL.

Stable signing is approval-gated rather than scheduled. Locally the operator approves at the
signer's prompt; the CI signing workflow (`.github/workflows/sign-stable-release.yml`) signs only
after the operator approves its environment deployment. There is no service, timer, or unattended
stable signer.

After a version-tag workflow succeeds, the operator runs the signer once, from the clone that
created and pushed the tag:

```sh
python scripts/release/sign_stable_release.py --tag v<version>
```

The signer requires the non-prerelease tag to be exactly `v<version>`. It reads the commit from the
local annotated tag and refuses a lightweight or missing tag, a tag whose commit subject is not
`release: Vulcan <version>`, a commit off the local `origin/main` first-parent history, and a GitHub
tag whose annotated tag object differs from the local one. The local tag is independent of GitHub
only in the clone that created it, since fetching copies tags from GitHub; elsewhere, pass
`--expected-commit <full-40-character-commit>` from an independent source, which must then agree
with any local tag. The signer then verifies the successful `release.yml` tag run for that commit,
downloads and validates the complete release with the same canonical artifact checks as the rolling
signer, and prints a summary on the terminal (tag, tag object, commit, subject, version, archive
count, the `x86_64-unknown-linux-gnu` archive's SHA-256, and the current `latest`). It asks
`Sign and publish v<version>? [y/N]` on `/dev/tty`; stdout carries only the JSON report. Without a
terminal it refuses: there is no `--yes` and no unattended path. After a yes it rechecks the release
for races (the pause widens the window), signs once, replaces only the descriptor, and verifies API
readback.

The version-tag workflow creates the release with `make_latest: false`, so `releases/latest`, which
the stable channel URL resolves through, keeps pointing at the previous signed release until the
signer promotes the new one. Promotion happens only after the signature is published and never moves
`latest` to an older version than the current one. When the run promoted the tag, or found it
already `latest`, the signer dispatches `apt-repository.yml` and `container-image.yml` with
`channel=stable` on `main`, before it polls the client-facing
`releases/latest/download/vulcan-update-channel.json` URL until it serves the signed bytes; both
publishers read `latest` through the API, so a slow CDN cannot hold them back. The report names the
two workflows and how to find their runs (the dispatch API returns no run ID), the read-back
`latest` tag, the descriptor's signature key IDs, and every artifact's SHA-256 from the validated
manifest, so hashes handed to other projects come from the signer's own verified download. A failed
dispatch or a propagation timeout keeps the signature, is named in the report with the commands to
run instead (a fine-grained `GH_TOKEN` needs Actions write permission to dispatch), and makes the
signer exit non-zero. `--no-publish-packages` skips the dispatch; the daily scheduled runs of both
workflows remain the safety net and revalidate older releases.

An existing signature is detected by verifying it against the pinned stable keys, not by signing
again, so rerunning the signer on an already-signed release (`already_signed`) needs neither the
card nor the prompt and completes a missed promotion and the dispatch. Any other existing signature
fails closed. `--dry-run` validates and prints the same summary, ending in `NOT SIGNED — dry run`,
but never calls the signer, so the card is not asked; its report says `would_sign`.

`--key-id` selects the signing key, `stable-2026-10` by default or `stable-2026-12`, and may be given
twice so an overlap release carries both signatures; `stable-ci-2027-01` is refused locally. The signer knows each key's pinned public key
and the first release whose clients trust it, and refuses to sign unless at least one of the chosen
keys is trusted by the release being signed. The SSH public key is read from
`~/.config/vulcan/release-signing/<key-id>.pub` unless `--ssh-signing-key` names another file (once
per `--key-id`, in order); `ssh-agent` (here `gpg-agent` for the card) holds the private half and
must be able to prompt for the PIN on the operator's terminal. Verification, in the signer's
already-signed check and in the apt repository and container image publishers, accepts a stable
release signed by any of the three stable keys, each with its own algorithm, so a local run after a
CI signature reports `already_signed`.

CI mode (`--ci`) runs only where `GITHUB_ACTIONS=true` and signs only with `ed25519` keys held as
PEM files (`stable-ci-2027-01`); it refuses the agent-held keys, while verification still uses every
stable key, so a CI run after a card signature reports `already_signed` and never signs again. It
has no local tag check: it reads the tag through the GitHub API and requires an annotated `vX.Y.Z`
tag whose commit has the subject `release: Vulcan X.Y.Z` and is on `main`'s first-parent history,
and the successful `release.yml` push run for the tag. In a `workflow_run` job it takes the tag from
the event and requires a successful `push` run on a `vX.Y.Z` tag. `--ci --validate-only` needs no key
file, runs every check, never signs, and puts the approval summary in the report's
`approval_summary`: the local summary plus the tag object, the commit subject, and the name, size and
SHA-256 of every manifest artifact. `--ci --signing-key <pem> --approved-summary '<json>'` recomputes
that summary and refuses before signing unless it equals the approved one, so a moved tag, a
replaced asset or another release promoted meanwhile fails the approval. Its report carries
`mode: "ci"` and the run's `run_url`; every report carries `signed_by`, `ci` or `operator` for the
signature this run made or found.

The `v0.1.0` release predates this descriptor contract, so there is no older stable descriptor to
retrofit or sign.

Rotation uses an overlap release whose envelope carries signatures from both the retiring and new
stable keys while clients embed both public keys. A later out-of-band release removes the retiring
key. Adding or removing a key while another trusted key keeps signing, as with the CI key, needs no
overlap release.

Stable trust history:

- `stable-2026-09` (raw Ed25519 `sOrBt76ruZ2kSR+4glX9k/ZjSoS1YSvmK9yMSVCiWpE=`, created 2026-09-02,
  file-held) was the first stable identity. `v0.2.1` was its trust bootstrap; older binaries needed
  one checksummed manual installation.
- `v0.3.0` embedded both keys and its descriptor carried both signatures, so every `v0.2.1` binary
  could self-update into trusting `stable-2026-10`.
- The release after `v0.3.0` stops embedding `stable-2026-09` and is signed only with
  `stable-2026-10`. Binaries older than `v0.3.0` can no longer verify the stable channel and need one
  checksummed manual installation. The retired private key and its SOPS recovery copy are then
  destroyed (the last operator copy on 2027-01-01).
- `v0.7.1` adds the standby `stable-2026-12` and the CI key `stable-ci-2027-01`. Clients older than
  `v0.7.1` trust neither; once a release signed only by the CI key is `latest`, they need one
  checksummed manual installation (accepted, 2027-01-01).

If a stable private key is lost before an overlap, or suspected compromised, stop signing with it,
remove its trust in a manually verified release, install that release through checksums/packages,
and resume with a new identity. A compromised key cannot securely authorize its own revocation.
