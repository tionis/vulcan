# Stable release flow: fewer steps, fewer ways to get it wrong

Status: implemented (slices 1–3 of §5, 2026-12-30); drafted 2026-12-30 and revised after one
adversarial review (§6). Eric asked (2026-12-30) to fix and rework the release
workflows so they run as smoothly as possible, after v0.7.0's stable apt and container images were
not published until a manual run. The trust model does not change: stable releases stay signed by
the operator on their own machine, and the update-channel contract of
[`update-channels.md`](../specs/update-channels.md) stays as it is.

## 1. How a stable release runs today

1. **Prepare.** By hand, in a clean worktree: replace `version = "X.Y.Z"` in the workspace
   `Cargo.toml` and in six crates' internal dependency entries, run `cargo update -w`, bump the
   version line in `vulcan-cli/tests/snapshots/commands_composite.json`, bump the install example
   in `docs/installation.md`, rename `## Unreleased` in `CHANGELOG.md` to `## X.Y.Z — <date>` and
   write its intro paragraph, then run the gates and commit the ten edited files plus `Cargo.lock` as
   `release: Vulcan X.Y.Z`.
2. **Tag.** Ask other sessions to hold `main`, push the commit, create the annotated tag
   (`git -c tag.gpgSign=false tag -a vX.Y.Z -m "Vulcan X.Y.Z"`) and push it. `release.yml` runs
   the gate, builds every archive and package, smoke-tests them and creates the release with
   `make_latest: false` and an unsigned descriptor.
3. **Sign.** After the workflow succeeds, the operator resolves the tag's full commit ID by hand
   and runs `sign_stable_release.py --tag … --expected-commit … --ssh-signing-key …` twice: with
   `--dry-run` (which also signs, so the card prompts) and without. Only the second run publishes
   the signature and promotes the release to `latest`.
4. **Check.** By hand: `releases/latest` names the tag, the descriptor carries one signature,
   the SHA256 of the archives other projects pin matches `SHA256SUMS` and a fresh download.
5. **Publish the rest.** Nothing. The stable apt repository and the stable container image are
   built only by the daily schedule of `apt-repository.yml` and `container-image.yml` (both
   channels) or by `workflow_dispatch -f channel=stable`. Rolling publication follows the rolling
   signer through `workflow_run`; stable signing happens on a workstation, so no event follows it.

## 2. What went wrong or was slow

| # | Problem | Seen |
|---|---|---|
| P1 | Stable apt and container wait up to a day after signing, or for a manual dispatch. | v0.7.0 |
| P2 | The dry run and the real run are the same command but for one flag; forgetting to drop `--dry-run` leaves the release unsigned and not `latest`. The report says `action: would_sign`, which is easy to miss. | v0.6.2 |
| P3 | Every signing asks the card twice (dry run, real run). | every release |
| P4 | The operator types or pastes a 40-character commit ID. | every release |
| P5 | Preparation edits ten files by pattern and is easy to get subtly wrong. The gate's `cargo test --workspace --locked` catches a stale `Cargo.lock`, the snapshot and, on minor bumps, stale internal dependencies; it does not catch internal dependencies left behind on a patch bump (the caret requirement `"0.7.0"` accepts 0.7.1), the install example or the changelog. | every release |
| P6 | The post-signing checks (latest, signature count, hashes) are manual. | every release |
| P7 | The signer can only sign with `stable-2026-10`; moving to the standby `stable-2026-12` (trusted by clients from the first release after commit 050e45d2, expected 0.7.1) needs a code change at the worst possible moment. | standby key, 2026-12-30 |
| P8 | Adding a target broke the scheduled revalidation of older stable releases. Fixed by `TARGETS_SINCE` (5c6aeda6); recorded so the rework keeps it. | v0.6.2 |
| P9 | `docs/release-checklist.md` mixes what CI already enforces with manual certification, still says "six advertised targets" (there are eight archives) and describes the two-run signing. | — |

Out of scope: publishing the Homebrew formula and WinGet manifests the release already builds
(no tap or upstream submission exists yet), moving stable signing into CI (Eric decided against a
combined workflow on 2026-12-30; on 2027-01-01 he asked for CI signing with a key of its own,
designed in [`ci-stable-signing.md`](ci-stable-signing.md)), and the rolling
flow, which runs unattended and has not caused trouble.

## 3. The new flow

Two operator commands, each one invocation:

```sh
scripts/release/prepare_stable.py 0.7.1        # in a clean worktree at origin/main
# … write the intro paragraph, review, run the gates, commit, push, tag, push the tag …
scripts/release/sign_stable_release.py --tag v0.7.1
```

### 3.1 `prepare_stable.py <version>`

New, standard-library-only script. Refuses to run unless the working tree is clean, `HEAD` equals
`origin/main` (after the caller's fetch), the version is a plain `X.Y.Z` greater than the
workspace version, and `CHANGELOG.md` starts with a non-empty `## Unreleased` section. It then:

- rewrites the workspace version and every internal dependency entry of the workspace members
  (not `fuzz/`, which is excluded and versionless). `tomllib` only reads, so edits are textual:
  the script parses each manifest, finds every `vulcan-*` dependency with both `path` and
  `version` in `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]` and their
  `[target.'…'.*]` forms (a crate may appear in two tables, as `vulcan-app` does in
  `vulcan-lsp`), rewrites only those lines, then reparses and asserts that every such entry now
  names the new version. Versionless path dependencies (`vulcan-test-support`) are left alone,
  and no other entry is touched even if its version string equals the old one;
- runs `cargo update -w --offline` (falling back to without `--offline`) and asserts that the
  `Cargo.lock` diff changes only workspace packages' `version` lines;
- updates the composite snapshot's version line and the install example in
  `docs/installation.md`, each by an exact, asserted match;
- renames `## Unreleased` to `## X.Y.Z — <today, UTC>` and inserts an intro placeholder
  paragraph ending in the fixed pre-alpha sentence;
- prints the changed files and the next steps, and changes nothing else (no commit, no gates, no
  tag: those stay deliberate).

Two read-only modes:

- `--check-consistency`, run by a unit test on every push (`ci.yml` runs the release tests): every
  internal dependency, the snapshot and the install example name the workspace version, and the
  changelog's top section is either `## Unreleased` or `## <workspace version> — <date>`. This
  holds between releases, so it catches drift without turning `main` red.
- `--check --tag vX.Y.Z`, run by `release.yml`'s gate: the consistency checks, plus the tag is a
  plain `vX.Y.Z` equal to the workspace version (a pre-release tag such as `v1.0.0-rc.1` now fails
  here instead of building and then being refused by the signer), the changelog's top section is
  `## X.Y.Z — <any date>` (never compared with today, so tags pushed after UTC midnight and reruns
  pass) and no placeholder is left. The step runs right after "Validate release version", before
  the Rust toolchain is installed, guarded on `github.ref_type == 'tag'`; `release.yml` runs only
  for `v*` tag pushes, so rolling builds and branch pushes never reach it.

### 3.2 `sign_stable_release.py --tag vX.Y.Z`

The signer keeps every check it has (exact tag form, successful `release.yml` tag run for the
commit, canonical artifact validation, race recheck, readback, propagation polling, never moving
`latest` backwards). `sign_published_release` is restructured into validate → summary and prompt
→ recheck → sign → upload, with the race recheck after the prompt, since the pause widens the
window it guards. Changes:

1. **Commit from the local tag (P4).** `--expected-commit` becomes optional. Without it, the
   signer runs `git -C <the script's repository>` to read the local annotated tag `vX.Y.Z`
   (refusing a lightweight or missing tag) and requires that:
   - GitHub's tag **object** ID equals the local one, not only the peeled commit;
   - the commit's subject is `release: Vulcan X.Y.Z`;
   - the commit is on the local `origin/main` first-parent history.

   The summary shows the tag object, commit and subject. This is independent of GitHub only in
   the clone that created the tag, since fetches copy tags from GitHub. The signer cannot tell
   the difference, so the checklist says to sign from that clone or to pass `--expected-commit`
   from an independent source. If both are present, `--expected-commit` must agree with the
   local tag.
2. **One run, one card prompt (P2, P3).** Existing signatures are detected by verifying them
   against the pinned stable keys (`ssh-keygen -Y verify`, as `apt_repository.verified_descriptor_commit`
   already does), not by re-signing and comparing. So `already_signed`, and repairing a missed
   promotion, need neither the card nor the prompt. Otherwise the signer validates everything and
   prints a summary to the terminal: tag, tag object, commit, subject, version, archive count,
   the linux-x86_64 SHA256 and the current `latest`. It then asks `Sign and publish vX.Y.Z?
   [y/N]` on `/dev/tty`, signs once and publishes. Stdout stays the JSON report. Without a
   terminal it refuses: there is no `--yes`, because stable signing stays approval-gated with no
   unattended path (update-channels.md). `--dry-run` validates and prints the same summary but
   never calls the signer, so the card is never asked. Its report says `action: would_sign` and
   its last line on the terminal reads `NOT SIGNED — dry run`.
3. **Key choice (P7).** `--key-id` selects one of the stable keys the signer knows, each with its
   pinned public key: `stable-2026-10` (the default) or `stable-2026-12`. It may be given twice,
   so an overlap release can carry both signatures; `signed_envelope` already takes several
   signers.
   - **Key file:** the SSH public key path defaults to
     `~/.config/vulcan/release-signing/<key-id>.pub`, so `--ssh-signing-key` is only needed for
     another location. The private half is in `ssh-agent` (card or loaded file), as today.
   - **Versions:** each key records the first version whose clients trust it (`stable-2026-12`:
     the first release containing 050e45d2). The signer refuses to sign a release with a key
     that's younger than that version unless an older trusted key signs too. Clients that don't
     trust the key would fail verification.
   - **Publishers:** the apt and container publishers import `STABLE_KEYS`, so adding
     `stable-2026-12` there also lets them accept releases it signs. That's intended.
4. **Post-signing checks in the report (P6).** After publishing, the report adds the
   `releases/latest` tag as read back, the descriptor's signature key IDs, and every artifact's
   SHA256 from the validated manifest, so the hashes handed to other projects come from the
   signer's own verified download.
5. **Start stable apt and container publication (P1).** When this run promoted the tag to
   `latest`, or found it already `latest` (`already_signed`), the signer dispatches
   `apt-repository.yml` and `container-image.yml` with `channel=stable` and `--ref main`.
   - **Timing:** it dispatches right after promotion and before waiting for the public
     descriptor. Both publishers read `latest` through the API, not the CDN, so a slow CDN or the
     600 s propagation timeout cannot skip the dispatch.
   - **Older tags:** dispatching is skipped when an older tag was re-signed and `latest` didn't
     move.
   - **Reporting:** the dispatch API returns no run ID, so the report names the two workflows and
     a `gh run list --workflow … --event workflow_dispatch -L1` hint, not a guessed URL.
   - **Failures:** a dispatch failure never undoes the signature. The report names the two
     commands to run, notes that a fine-grained `GH_TOKEN` needs Actions write permission, and
     the signer exits non-zero.
   - **Opt-out:** `--no-publish-packages` skips the dispatch.

   The daily scheduled runs stay as the safety net and as the revalidation of older releases
   (P8).

### 3.3 The checklist

`docs/release-checklist.md` is rewritten in three parts: **Prepare and tag** (the commands of §3,
the gates), **Sign and publish** (one signer run; what its report must show; that apt and the
container image are dispatched), and **Manual certification** (the platform checks no CI covers:
Android in Termux, aarch64 Linux on hardware, macOS LaunchAgent, Windows installer, upgrade and
rollback). Facts it repeats from the code (target count, key IDs) are corrected or replaced by a
pointer to where the code states them.

## 4. Tests

The stable publish path has no end-to-end test today. Slice 1 first gives the signer an injectable
GitHub and run layer (one object with the calls `sign_published_release` makes) instead of
patching functions one by one.

- `prepare_stable.py`: a fixture workspace (temporary directory with a workspace `Cargo.toml`,
  members with internal dependencies in normal, dev and `cfg` target tables, one crate in two
  tables, a versionless path dev-dependency, an unrelated dependency whose version equals the old
  one, the snapshot line, the install example and a changelog), with `cargo update` injected:
  the bump, each refusal (dirty tree, lower version, missing or empty Unreleased),
  `--check-consistency` passing on `## Unreleased` and on a released section, `--check --tag`
  passing with a date other than today and failing on each single missed file, on a placeholder
  and on a pre-release tag. A test runs `--check-consistency` against the repository itself.
- `sign_stable_release.py`, with the local tag resolver, the terminal and the dispatcher injected:
  - **Prompt:** refuses without a terminal; `n` signs nothing; the race recheck runs after the
    prompt.
  - **Dry run:** `--dry-run` never calls the signer and reports `would_sign`.
  - **Already signed:** an existing valid signature is reported `already_signed` without calling
    the signer, and a missed promotion is repaired without it.
  - **Keys:** `--key-id stable-2026-12` checks against its pinned key and refuses a mismatching
    public key file; signing a version older than the key's first trusting version is refused
    unless `stable-2026-10` signs too.
  - **Local tag:** a lightweight local tag, a different tag object, a wrong subject, or a commit
    off `origin/main` are each refused.
  - **Dispatch:** both workflows are dispatched after a promotion and on `already_signed`, but
    not after a dry run or when an older tag was re-signed; dispatch still happens when the
    public-descriptor wait times out; a dispatch failure keeps the signature and exits non-zero.
- The existing test that pins `STABLE_KEYS` to one entry is updated with the new key.

## 5. Slices

1. **Signer (P1–P4, P6, P7).** The changes of §3.2 with their tests; update-channels.md's signing
   section (the two-run commands and "the dry run also signs") and the checklist's signing step.
   Needs the standby-key commit (050e45d2) on `main` first.
2. **Preparation (P5).** `prepare_stable.py` with `--check`, its tests, the gate step in
   `release.yml`.
3. **Checklist (P9).** The rewrite of §3.3.

Each slice is one commit, gated as usual (`python3 -m unittest discover -s
scripts/release/tests`, plus the Rust gates where the release workflow or docs tests are touched).

## 6. Review record

One adversarial review against the code (2026-12-30) found:

- **The standby-key claim was wrong.** The draft said clients already trust `stable-2026-12`;
  they only will from the first release with 050e45d2. Hence the first trusting version and the
  repeatable `--key-id` in §3.2(3).
- **A self-check of `--check` would fail between releases.** Hence the two modes in §3.1.
- **"`--dry-run` never signs" broke already-signed detection,** which compared a fresh signature.
  Hence verifying existing signatures in §3.2(2).
- **The local-tag check compared GitHub with GitHub in other clones.** Hence the tag object,
  subject and first-parent checks, and the caveat in §3.2(1).
- **Dispatch had gaps:** older tags, the propagation timeout, run IDs and token scope. All are
  covered in §3.2(5).
- **`--yes` weakened the approval gate and is gone.**
- **Smaller points:** edge cases in rewriting manifests, the justification for `--check` (P5),
  the gate placement, the `Cargo.lock` guard and the end-to-end test layer.
