# Release checklist

A stable release takes one operator command, `scripts/release/prepare_stable.py`, a reviewed
commit and a tag, and then one approval: CI signs the release once the operator approves the
`stable-release-signing` deployment. Signing locally with the card
(`scripts/release/sign_stable_release.py`) stays the fallback. The designs are
[`docs/design/release-flow.md`](design/release-flow.md) and
[`docs/design/ci-stable-signing.md`](design/ci-stable-signing.md); the update-channel contract and
the stable keys are in [`docs/specs/update-channels.md`](specs/update-channels.md).

What CI enforces is not repeated here as a manual step: the version-tag workflow
(`.github/workflows/release.yml`) refuses an inconsistent release before it builds, runs the
locked workspace tests, builds every archive and Debian package, smoke-tests the native and
static builds, checks every artifact's hash and the exact artifact set while writing the
manifest and `SHA256SUMS`, and publishes only when all of that passed; the stable signer then
validates the published release against that manifest again. The expected artifacts are
`EXPECTED_ARTIFACTS` in `scripts/release/manifest.py`, the archive targets and formats
`TARGET_FORMATS` (with `TARGETS_SINCE`) in `scripts/release/update_channel.py`, and the Debian
packages are built for the `-unknown-linux-gnu` targets by `scripts/release/package_deb.py`.

## Prepare and tag

- [ ] In a clean worktree at a freshly fetched `origin/main`, with a non-empty `## Unreleased`
  section in `CHANGELOG.md`, run `scripts/release/prepare_stable.py X.Y.Z`. It bumps the
  workspace version, every internal `vulcan-*` dependency, `Cargo.lock`, the composite snapshot
  and the install example in `docs/installation.md`, and dates the changelog section; it does not
  commit, tag or run the gates. It refuses a dirty tree, a `HEAD` other than `origin/main`, a
  version not above the current one, and a missing or empty `## Unreleased`.
- [ ] Replace the `TODO(release)` paragraph at the top of the new changelog section with the
  release's intro; keep its last sentence, the pre-alpha warning.
- [ ] Review `git diff`, then run the gates: `cargo fmt --all`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo clippy --workspace --all-targets --no-default-features -- -D warnings`,
  `cargo test --workspace`, and `python3 -m unittest discover -s scripts/release/tests`.
  `scripts/release/prepare_stable.py --check --tag vX.Y.Z` runs the release workflow's
  consistency check locally.
- [ ] Commit as `release: Vulcan X.Y.Z` (the signer requires this subject). Ask other sessions to
  hold `main`, push the commit, then create and push the annotated tag:
  `git -c tag.gpgSign=false tag -a vX.Y.Z -m "Vulcan X.Y.Z"` and `git push origin vX.Y.Z`.
- [ ] Wait for the tag's `Release` workflow to succeed. It creates the GitHub release with
  `make_latest: false` and an unsigned update-channel descriptor; nothing is signed or `latest`
  until the next part.

## Sign and publish in CI (default from v0.7.2)

CI signs with `stable-ci-2027-01`, which clients trust from v0.7.1; v0.7.1 itself is signed with
the card (next section).

- [ ] When the tag's `Release` workflow succeeds, `Sign stable release`
  (`.github/workflows/sign-stable-release.yml`) starts on its own; for a release whose first
  attempt failed, or an approval that expired after 30 days, start it with
  `gh workflow run sign-stable-release.yml -f tag=vX.Y.Z`.
- [ ] Open the run. The `validate` job's summary lists the tag, tag object, commit,
  `release: Vulcan X.Y.Z` subject, version, current `latest`, and every artifact's size and
  SHA-256. Check it, then approve the pending `stable-release-signing` deployment (only the
  operator can; agents never approve it). If `validate` reports the release already signed, there
  is nothing to approve.
- [ ] The `sign` job refuses unless the release still matches the approved summary; after a
  refusal, rerun the workflow and approve the new summary. On success its report (in the job
  log, summarised in the job summary) must show `action: signed`, `latest_tag` equal to the new
  tag, `signature_key_ids` `["stable-ci-2027-01"]` and `package_publication.status: dispatched`.
  Follow the stable `apt-repository.yml` and `container-image.yml` runs until both succeed.
- [ ] Hand other projects the hashes from the report's `artifacts`.
- [ ] Never approve a run whose summary you did not check against the tag you pushed, and never
  sign the same release locally while its CI run is pending: reject the pending deployment first.
  Either signer finds the other's signature and stops without signing again.

## Sign and publish locally (fallback, and v0.7.1)

- [ ] Run `scripts/release/sign_stable_release.py --tag vX.Y.Z` once, from the clone that created
  and pushed the tag: it reads the commit from the local annotated tag and checks it against
  GitHub's tag object, the release subject and `origin/main`'s first-parent history. In any other
  clone the local tag came from GitHub, so add `--expected-commit <full commit ID>` from a source
  independent of GitHub. `--dry-run` validates and prints the same summary without signing.
- [ ] Check the summary it prints (tag, tag object, commit, `release: Vulcan X.Y.Z` subject,
  version, archive count, the linux-x86_64 SHA-256 and the current `latest`), answer `y` at the
  one prompt, and confirm on the card. `--key-id` selects another stable key and may be given
  twice for an overlap release; the keys, and the first version whose clients trust each, are in
  `docs/specs/update-channels.md`.
- [ ] Require in the JSON report: `action` `signed` (or `already_signed` on a rerun), a reported
  `public_propagation_seconds`, `latest_tag` equal to the new tag, the expected
  `signature_key_ids`, and `package_publication.status: dispatched`. The signer has then started
  the stable APT repository (`apt-repository.yml`) and container image (`container-image.yml`)
  workflows with `channel=stable`; follow them with the report's `find_runs` commands until both
  succeed.
- [ ] Hand other projects the hashes from the report's `artifacts`, which come from the signer's
  own verified download.
- [ ] A non-zero exit after signing keeps the signature and names what to rerun (for example the
  `run_instead` dispatch commands; a fine-grained `GH_TOKEN` needs the Actions write permission).
  Rerunning the signer is safe: it detects the existing signature without the card. Never copy
  the card key or the standby key into Actions; only `stable-ci-2027-01` lives there.

## Manual certification

No CI covers these. Describe a release as certified on a platform only after its check passed.

- [ ] From a post-bootstrap portable build, run `vulcan self-update check` without
  `--allow-unsigned` and require `signature_verified: true` with `verified_key_id` naming the key
  that signed. Binaries older than `v0.3.0` do not trust `stable-2026-10`; update them to
  `v0.3.0` first or install the checksummed archive or package.
- [ ] Inspect both Debian packages with `dpkg-deb --info` and `dpkg-deb --contents`. On a clean
  amd64 Debian-family environment, install through `apt`, verify the binary, man page and
  completions, confirm no daemon service was enabled implicitly, upgrade once, and remove the
  package while preserving user and vault state. Inspect the arm64 package metadata even when
  native hardware is unavailable.
- [ ] Validate the aarch64 Linux (glibc) archive on native hardware or a declared emulator before
  describing it as exercised rather than cross-compiled: CI builds it without a smoke test.
- [ ] Install the Android/Bionic archive in Termux on a real aarch64 Android device. Verify the
  installer selects `aarch64-linux-android`, run `scripts/release/smoke_android_termux.sh
  "$(command -v vulcan)"` from the matching source tag to exercise QuickJS, vectors, and sync
  diagnostics, then exercise `sync clone`, status, push/pull, conflict review, detached recovery,
  path portability, symlink/link-file behavior, scheduling, and uninstall-loss recovery before
  describing the release as Android-certified. The cross-build's ELF/QuickJS linkage check is not
  a substitute for this runtime gate.
- [ ] On Alpine, confirm `install.sh --dry-run` selects the `-unknown-linux-musl` archive (CI
  smoke-tests the musl binaries themselves in an Alpine container).
- [ ] Test `vulcan --version`, a direct vault command, `sync doctor`, and `daemon install --dry-run`
  from each extracted native archive you certify.
- [ ] From a disposable portable prefix, run `self-update check` and `self-update apply --dry-run`,
  verify that signature and downgrade failures are closed by default, then apply an upgrade and
  refresh the daemon service. Never exercise portable replacement against a package-managed path.
- [ ] Upgrade from the prior supported version in the same prefix, refresh the daemon service,
  check authenticated status, then roll back and repeat. Confirm registry, credential, journal,
  conflict, and vault state are preserved.
- [ ] Check download links and both installers (`scripts/install.sh`, `scripts/install.ps1`) in
  dry-run and applied modes. Verify PATH behavior and removal on a clean Windows machine.
- [ ] Validate the LaunchAgent on macOS: install, bootstrap, authenticated status, graceful stop,
  restart after failure, reinstall, upgrade-path preservation, bootout, and uninstall.
- [ ] Apply notarization, Developer-ID, Authenticode, SBOM, provenance, or further release
  signatures only when their configured identities and verification steps are available. Clearly
  label unsigned builds.

## Rolling `main` prerelease

The rolling channel runs unattended (`rolling-release.yml`, then `sign-rolling-release.yml`). When
checking it, confirm the gate selected the newest first-parent `main` commit with successful push
CI (its run summary lists every commit it walked past and why), the embedded version uses the
documented `-dev.<date>.<run>.g<commit>` form, the fixed release was updated only after all
target and package smoke checks passed, the new descriptor was staged as
`vulcan-update-channel.unsigned.json`, and pruning removed only assets outside the new build and
the previous signed generation. A no-change scheduled run must not build or publish artifacts; it
succeeds as a skip, and its signing run signs nothing. Confirm the hosted signing workflow reports
`signed` or `already_signed` for the same commit, its readback matches,
`public_propagation_seconds` is reported, the staged envelope is gone, and
`vulcan self-update check --channel main` verifies `main-2026-09` without `--allow-unsigned` from a
post-bootstrap portable build. The normal path must not depend on a developer workstation timer.

The release job checks that every artifact of the build reached the release at its local size
before it prunes, and that the release holds exactly the new build, the previous signed
generation, and the signed descriptor afterwards. When either check fails, or the apt workflow
reports that the rolling release carries more than one Vulcan manifest, rerun the failed jobs of
that Rolling main release run (`gh run rerun <run-id> --failed`): the rerun uploads the missing
assets and prunes the superseded ones, and signing and apt follow.
