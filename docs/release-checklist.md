# Release checklist

Use this checklist before creating a version tag. A tag triggers publication only after the locked
workspace test gate and every archive build succeed.

- [ ] Update the workspace version and changelog/release notes; confirm the tag is exactly `v<version>`.
- [ ] Run `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, and `python3 -m unittest discover -s scripts/release/tests -v`.
- [ ] Build release assets and one local archive with `scripts/release/generate_assets.py` and
  `scripts/release/package.py`; inspect the stable top-level directory, binary mode, completions,
  man page, install notes, README, and both license files.
- [ ] Confirm the release manifest contains exactly the six advertised targets and that
  `SHA256SUMS` verifies every archive and both Debian packages.
- [ ] Decode `vulcan-update-channel.json`, verify its exact payload signature against a documented
  trusted key, and confirm the stable channel, version, source commit, timestamp, six archive URLs,
  sizes, hashes, formats, and top-level directories match the canonical manifest.
- [ ] After the version-tag workflow succeeds, independently resolve the immutable tag to its full
  commit ID. Run `scripts/release/sign_stable_release.py` first with `--dry-run`, then without it,
  supplying that exact `--tag`, `--expected-commit`, and `--ssh-signing-key` with the public key
  of the card-held `stable-2026-10` identity. Require
  `signed` or `already_signed` plus exact readback and a reported `public_propagation_seconds`;
  never copy the private key into Actions. The release stays out of `latest` until this step
  promotes it, so the stable channel never serves its unsigned descriptor; confirm GitHub now
  shows it as the latest release.
- [ ] From a post-bootstrap portable build, run `vulcan self-update check` without
  `--allow-unsigned` and require `signature_verified: true` with
  `verified_key_id: stable-2026-10`. Binaries older than `v0.3.0` do not trust that key; update
  them to `v0.3.0` first or install the checksummed archive/package.
- [ ] Inspect both Debian packages with `dpkg-deb --info` and `dpkg-deb --contents`. On a clean
  amd64 Debian-family environment, install through `apt`, verify the binary/man page/completions,
  confirm no daemon service was enabled implicitly, upgrade once, and remove the package while
  preserving user and vault state. Inspect the arm64 package metadata even when native hardware is
  unavailable.
- [ ] Confirm native archive smoke tests pass on x86_64 Linux, x86_64 macOS, aarch64 macOS, and
  x86_64 Windows. Manually validate aarch64 Linux on native hardware or a declared emulator before
  describing that artifact as exercised rather than cross-compiled.
- [ ] Confirm both musl builds passed their Alpine container smoke test
  (`scripts/release/smoke_alpine.sh`) in the release run, and that `install.sh --dry-run` on Alpine
  selects the `-unknown-linux-musl` archive.
- [ ] Install the Android/Bionic archive in Termux on a real aarch64 Android device. Verify the
  installer selects `aarch64-linux-android`, run `scripts/release/smoke_android_termux.sh
  "$(command -v vulcan)"` from the matching source tag to exercise QuickJS, vectors, and sync
  diagnostics, then exercise `sync clone`, status, push/pull, conflict review, detached recovery,
  path portability, symlink/link-file behavior, scheduling, and uninstall-loss recovery before
  describing the release as Android-certified. The cross-build's ELF/QuickJS linkage check is not
  a substitute for this runtime gate.
- [ ] Test `vulcan --version`, a direct vault command, `sync doctor`, and `daemon install --dry-run`
  from each extracted native archive.
- [ ] From a disposable portable prefix, run `self-update check` and `self-update apply --dry-run`,
  verify signature and downgrade failures are closed by default, then apply an upgrade and refresh
  the daemon service. Never exercise portable replacement against a package-managed path.
- [ ] Upgrade from the prior supported version in the same prefix, refresh the daemon service, check
  authenticated status, then roll back and repeat. Confirm registry, credential, journal, conflict,
  and vault state are preserved.
- [ ] Check download links and both installers in dry-run and applied modes. Verify PATH behavior and
  removal on a clean Windows runner.
- [ ] Validate the LaunchAgent on macOS: install, bootstrap, authenticated status, graceful stop,
  restart after failure, reinstall, upgrade-path preservation, bootout, and uninstall.
- [ ] Apply notarization, Developer-ID, Authenticode, SBOM, provenance, or release signatures only
  when their configured identities and verification steps are available. Clearly label unsigned
  builds.

For the bounded rolling `main` prerelease, confirm the gate selected the newest first-parent `main`
commit with successful push CI (its run summary lists every commit it walked past and why), the embedded version uses the documented `-dev.<date>.<run>.g<commit>` form, the fixed
release was updated only after all target/package smoke checks passed, the new descriptor was
staged as `vulcan-update-channel.unsigned.json`, and pruning removed only assets outside the new
build and the previous signed generation. A no-change scheduled run must not build or publish
artifacts; it succeeds as a skip, and its signing run signs nothing. Confirm the separate hosted signing workflow reports `signed` or `already_signed` for the
same commit, its readback matches, `public_propagation_seconds` is reported, the staged envelope is
gone, and
`vulcan self-update check --channel main` verifies `main-2026-09` without `--allow-unsigned` from a
post-bootstrap portable build. The normal path must not depend on a developer workstation timer.
