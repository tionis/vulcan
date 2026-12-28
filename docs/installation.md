# Installing Vulcan

Vulcan is distributed as versioned, checksummed archives. Installing the CLI does not register a
wiki or enable the synchronization daemon. Git 2.38 or newer must be installed separately for the
current Git sync backend.

## Direct archive

Download the archive for your platform together with `SHA256SUMS`, verify its SHA-256 digest, and
extract it. Each archive has one top-level directory containing `vulcan` (`vulcan.exe` on Windows),
shell completions, the `vulcan(1)` man page, README, installation notes, and license files.

The supported target names are:

- `aarch64-linux-android` (Termux on 64-bit ARM Android)
- `x86_64-unknown-linux-gnu`
- `aarch64-unknown-linux-gnu`
- `x86_64-unknown-linux-musl` (static, for musl systems such as Alpine)
- `aarch64-unknown-linux-musl` (static, for musl systems such as Alpine)
- `x86_64-apple-darwin`
- `aarch64-apple-darwin`
- `x86_64-pc-windows-msvc`

The Windows target requires Windows 11 24H2 (build 26100) or later. Its single console-subsystem
executable embeds the Windows detached console-allocation policy: commands launched from an existing
terminal retain ordinary CLI output and blocking behavior, while launches by Task Scheduler do not
allocate a transient terminal window.

Place the executable in a stable path on `PATH`, such as `~/.local/bin/vulcan`. A stable path matters
when a native daemon service refers to it across upgrades. Replace the executable atomically, then
run `vulcan daemon install` again after an upgrade to refresh the native service definition.

Registered directories default to the `knowledge` profile. Add `--profile files-only` to either
`sync clone` or `vault clone` to manage a full Git working tree without Markdown indexing or
knowledge-specific services. Existing directories can be registered with
`vulcan vault add <id> <path> --profile files-only`; add `--no-sync` when no file-tree backend is
wanted. Files-only daemon sync has conservative Git-state checks, but does not support unattended
management of active development checkouts and does not promise a complete repository or LFS backup.

### Alpine and other musl systems

The `-unknown-linux-musl` archives hold a statically linked executable with no shared-library
dependencies, so it runs on Alpine Linux and in other musl containers, where the glibc build does
not run even under `gcompat`. It has the same features as the glibc build, including QuickJS,
OAuth, vectors, and web support. The POSIX installer selects it where the system C library is musl
(it asks `ldd --version`) and the glibc build elsewhere; pass `--libc musl` or `--libc gnu`, or set
`VULCAN_INSTALL_LIBC`, to choose explicitly. The static build also runs on glibc systems. A musl
binary's `vulcan self-update` keeps to the musl archive. There is no Debian package of the musl
build.

Building it from source on Linux needs the musl C toolchain (`musl-tools` on Debian and Ubuntu)
on a host of the target's architecture:

```sh
rustup target add x86_64-unknown-linux-musl
CC_x86_64_unknown_linux_musl=musl-gcc \
CFLAGS_x86_64_unknown_linux_musl='-Du_int8_t=uint8_t -Du_int16_t=uint16_t -Du_int64_t=uint64_t' \
  cargo build --release --locked --target x86_64-unknown-linux-musl -p vulcan-cli
```

The `CFLAGS` work around the bundled `sqlite-vec` source, which uses the BSD `u_int8_t` type names
without including the header that declares them on musl. Use the `aarch64` names on arm64, where
`RUSTFLAGS='-Cllvm-args=--vectorize-slp=false'` also avoids a known rustc crash.
`scripts/release/setup_musl.sh` is what the release workflows run.

### Android and Termux

Install Termux, then install Git and grant shared-storage access:

```sh
pkg install git
termux-setup-storage
```

The POSIX installer detects Termux and selects the Android/Bionic archive rather than the
incompatible GNU/Linux arm64 archive. It also installs to Termux's existing `$PREFIX` by default,
so no additional `PATH` setup is needed. The Android archive retains the default QuickJS, OAuth,
vector, and web features; it is not a reduced sync-only build. Preview and then apply an explicit
release version:

```sh
curl -fsSL https://raw.githubusercontent.com/tionis/vulcan/v<version>/scripts/install.sh | \
  sh -s -- --version <version> --dry-run
curl -fsSL https://raw.githubusercontent.com/tionis/vulcan/v<version>/scripts/install.sh | \
  sh -s -- --version <version>
```

Then preview the complete detached layout without spelling out platform or private Git paths:

```sh
vulcan sync clone <remote> /storage/emulated/0/Documents/<vault> --dry-run
```

Vulcan keeps its rebuildable SQLite cache, vault write lock, mdbase recovery state, and
integration/Outline mappings in Termux-private state. Keep Termux installed while any workflow
may need recovery or remote identity mappings. After
upgrading an existing shared-storage vault, run `vulcan scan` to build the private cache; an older
`.vulcan/cache.db` is left in place but is no longer used on Android.

See the [Git synchronization guide](guide/git-sync.md) before applying the clone or enabling the
optional Termux:API scheduler. Termux:API is not needed for one-shot `sync` commands. Android
release candidates remain subject to the documented real-device certification gate.

Scheduled, finite `vulcan sync run` jobs are the normal Termux setup because Android may stop a
long-running background daemon. Install the Termux:API companion app and run `pkg install
termux-api` before using the optional scheduler or native notifications. A managed scheduled job
posts a high-priority notification for non-network failures and applies the configured network
failure notification policy to transient network errors. A later successful run removes it. If a daemon is deliberately kept running, enabling
`vulcan daemon config set-notifications --desktop true` delivers its sync-attention alerts through
`termux-notification`. Delivery remains best-effort and requires the Termux:API companion app and
`termux-api` package; a missing helper never changes the retained sync result.

Building the full CLI from source in Termux requires Clang so `rquickjs` can generate the Android
bindings. LLVM's SLP vectorizer is disabled because it has been observed to crash rustc during the
large optimized `vulcan-core` build on AArch64:

```sh
pkg install clang
RUSTFLAGS='-Cllvm-args=--vectorize-slp=false' \
  cargo build --release --locked -p vulcan-cli \
  --no-default-features \
  --features 'oauth,vectors,web,rquickjs/bindgen'
./scripts/release/smoke_android_termux.sh target/release/vulcan
```

### Update channels and portable self-update

Portable/manual installations can follow one of two update channels:

- `stable` is the default immutable release stream.
- `main` is an explicitly selected rolling development prerelease. It is replaced in place and is
  not a supported rollback boundary.

Check without changing the executable, then download, verify, and preview the complete update:

```sh
vulcan self-update check
vulcan self-update apply --dry-run
vulcan self-update apply
```

The updater requires HTTPS, validates the channel and target, requires a newer semantic version,
verifies signed metadata against trusted keys, checks the archive's exact size and SHA-256 digest,
and atomically replaces the running executable. `--allow-downgrade` is the explicit exception for a
reinstall or rollback. Restart a running daemon after applying an update.

Current builds embed the separate, hardware-held `stable-2026-10` identity with stable-only
authority. It replaced `stable-2026-09`: `v0.3.0` was signed with both keys and trusts both, and
later stable releases are signed only with `stable-2026-10`. A binary older than `v0.3.0` cannot
authenticate those releases; update it to `v0.3.0` first, or install the current release from a
manually verified checksum/archive or package. Do not normalize `--allow-unsigned` as the stable
update path.

Rolling descriptors are signed by the dedicated `main-2026-09` identity after the automated build
completes. Release binaries embed its public key with `main`-only authority, so a portable binary
can opt into the authenticated rolling stream without weakening stable-channel trust:

```sh
vulcan self-update check --channel main
vulcan self-update apply --channel main --dry-run
vulcan self-update apply --channel main
```

A binary built before the `main-2026-09` public key was embedded cannot verify that signature. Give
that old binary one explicitly accepted `--allow-unsigned` bootstrap update or install a checksummed
current archive manually; subsequent rolling updates verify normally. A new rolling build is
offered only after the hosted signing workflow publishes its signed descriptor; until then, and
while GitHub's download path catches up, clients keep seeing the previous signed build. If a client
reports that channel metadata "carries no signatures yet", retry in a few minutes instead of
normalizing `--allow-unsigned` as the ongoing update path.

A binary built locally from a Git checkout (`cargo build` or `cargo install --path vulcan-cli`)
reports a version shaped like the rolling builds, `0.4.1-dev.<commit date>.0.g<commit>`. It sorts
above published builds from earlier days and below any published build from the same day or later,
so a scheduled `self-update run` leaves a newer local build alone and replaces it once `main`
publishes a build at least as new. A build from a source archive without Git history reports the
plain package version.

The fixed rolling release page and direct assets are at
`https://github.com/tionis/vulcan/releases/tag/rolling-main`. The `rolling-main` tag is created once
and never moved; each build replaces the release assets in place. The channel is checked twice a
day, publishes the newest `main` commit whose push CI passed when it is newer than the current build,
and keeps one prerelease instead of accumulating nightly releases.

The browser can download any archive or Debian package from that page. With GitHub CLI, for example:

```sh
gh release download rolling-main --repo tionis/vulcan \
  --pattern 'vulcan-*-x86_64-unknown-linux-gnu.tar.gz' --pattern SHA256SUMS
gh release download rolling-main --repo tionis/vulcan \
  --pattern 'vulcan_*-1_amd64.deb' --pattern SHA256SUMS
```

Select the corresponding target/architecture pattern on macOS, Windows, or arm64 Linux, then verify
the downloaded entry in `SHA256SUMS` before installing it.

#### Unattended portable updates

Manually installed portable binaries can install a user-scoped job that checks for and applies a
trusted update without requiring a vault or a running daemon. Do not use this scheduler for an APT,
Homebrew, WinGet, or other package-managed installation; the package manager must remain the only
owner of those files.

Preview the complete scheduler definition first, then install it. Desktop schedules use local time:

```sh
vulcan self-update schedule install \
  --at 03:00 \
  --notify-on-failure \
  --dry-run

vulcan self-update schedule install \
  --at 03:00 \
  --notify-on-failure
```

The default channel is the channel selected by the installed binary, normally `stable`. Select the
rolling development stream explicitly when that is intended:

```sh
vulcan self-update schedule install --channel main --at 04:30 --dry-run
vulcan self-update schedule install --channel main --at 04:30
```

An HTTPS descriptor override can be retained with `--channel-url`, but it does not weaken channel
identity or signature verification. Unattended installation rejects `--allow-unsigned`, and it has
no downgrade override. Resolve signing or version-policy failures instead of weakening the job.

The native projection depends on the host:

| Platform | Scheduler | Timing behavior |
| --- | --- | --- |
| Linux | Paired `systemd --user` oneshot and timer units | Daily at `--at`, with persistence after a missed run and up to 15 minutes of randomized delay |
| macOS | Per-user calendar-triggered LaunchAgent | Daily at `--at` in the logged-in user's local time |
| Windows | SID-scoped, least-privilege Task Scheduler task | Daily at `--at`; starts when next available after a missed run |
| Android/Termux | Persisted `termux-job-scheduler` job | Approximate periodic interval from `--android-period-hours`; Android does not guarantee an exact wall-clock time |

For Android, configure the interval instead of relying on `--at`:

```sh
vulcan self-update schedule install \
  --android-period-hours 24 \
  --notify-on-failure \
  --dry-run
vulcan self-update schedule install \
  --android-period-hours 24 \
  --notify-on-failure
```

Android accepts intervals from 1 through 168 hours, while the operating system may defer or
coalesce execution for battery and background-policy reasons. The job requires the same Termux:API
integration as other Termux scheduled work and requests battery-not-low, storage-not-low, and
reboot-persistent behavior.

Inspect the retained schedule at any time. JSON output includes the platform, selected channel,
timing, notification preference, managed definition paths, and exact argument-vector plan:

```sh
vulcan self-update schedule show
vulcan --output json self-update schedule show
```

Each scheduled invocation performs a normal signed update check. If no newer version exists, it
leaves the daemon untouched. When an update is available, Vulcan downloads and verifies the entire
archive before inspecting daemon state. A responsive running daemon receives the ordinary graceful
shutdown, including its bounded final-sync work, immediately before replacement. After a successful
replacement Vulcan repairs and starts an installed native daemon service, or restarts the detached
daemon when no service was installed. It also attempts that restoration if binary replacement
fails. A daemon that was already stopped remains stopped, and an unresponsive runtime record blocks
replacement rather than risking two overlapping daemon lifecycles.

`--notify-on-failure` makes a best-effort call to the native user notification helper after a failed
cycle (`notify-send`, `osascript`, `msg.exe`, or `termux-notification`, depending on the platform).
Notification-delivery failure does not hide or replace the updater error. No credentials or expanded
secrets are written into scheduler definitions; Linux and macOS definitions preserve the non-secret
XDG config and state roots active during installation.

To diagnose a failure, run one cycle interactively and inspect the original error:

```sh
vulcan self-update run
vulcan --output json self-update run
```

On Linux, logs are available through
`journalctl --user -u vulcan-update.service`. macOS writes `update.log` and `update.error.log` below
the Vulcan user-state directory. Windows exposes task status and history through Task Scheduler, and
Termux exposes the registered job through its JobScheduler integration.

Preview removal before deleting only the scheduler projection. This does not remove the Vulcan
binary, daemon service, registrations, credentials, vaults, or synchronization state:

```sh
vulcan self-update schedule uninstall --dry-run
vulcan self-update schedule uninstall
```

Do not use `self-update` for an APT, Homebrew, WinGet, or other package-managed installation. Use the
package manager so its ownership database, auxiliary files, updates, and removal remain coherent.
The complete protocol and future registry mapping are specified in
[`docs/specs/update-channels.md`](specs/update-channels.md).

## Debian package

GitHub releases also contain `vulcan_<version>-1_amd64.deb` and
`vulcan_<version>-1_arm64.deb`. Download the package for the architecture reported by
`dpkg --print-architecture` together with `SHA256SUMS`, verify the exact package entry, and install
it through APT so dependencies are checked:

```sh
grep ' vulcan_<version>-1_amd64.deb$' SHA256SUMS | sha256sum -c -
sudo apt install ./vulcan_<version>-1_amd64.deb
```

The package installs `vulcan` at `/usr/bin/vulcan` plus the man page, Bash/Fish/Zsh completions,
documentation, and licenses. It depends on Git and the standard GNU/Linux runtime libraries. It
does not register a wiki or install/start the user daemon service; review `vulcan daemon install
--dry-run` separately when background synchronization is wanted.

`sudo apt remove vulcan` removes only packaged files and preserves user configuration, registered
wikis, credentials, journals, conflicts, and vault content.

### APT repository

Signed APT repositories let `apt upgrade` and unattended-upgrades keep Vulcan current. Each channel
is a flat repository in a GitHub release:

| Channel | Repository | Contents |
|---|---|---|
| `rolling` | `https://github.com/tionis/vulcan/releases/download/apt-rolling/` | builds of `main`, once the rolling signing workflow has signed them |
| `stable` | `https://github.com/tionis/vulcan/releases/download/apt-stable/` | tagged releases, once the operator has signed them |

Both carry amd64 and arm64 packages and keep the five newest builds, so `apt install
vulcan=<version>` can roll back. A build enters a repository only after its update descriptor's
signature is verified against the channel's compiled key and every release asset matches the
release manifest. The repository metadata (`InRelease`, `Release.gpg`) is signed with a dedicated
OpenPGP key, fingerprint `DA3C 7472 159A 52B7 F963  96E7 1D56 5740 204F 2633`, published at
`https://raw.githubusercontent.com/tionis/vulcan/main/packaging/apt/vulcan-archive-keyring.asc`
and as `vulcan-archive-keyring.asc` in each repository release. Install the key as
`/etc/apt/keyrings/vulcan-archive-keyring.asc` (check its fingerprint with `gpg --show-keys`) and
add `/etc/apt/sources.list.d/vulcan.sources`:

```text
Types: deb
URIs: https://github.com/tionis/vulcan/releases/download/apt-rolling/
Suites: ./
Signed-By: /etc/apt/keyrings/vulcan-archive-keyring.asc
```

Then `apt update` and `apt install vulcan`. For unattended-upgrades, allow the origin, for example
in `/etc/apt/apt.conf.d/52vulcan-upgrades`:
`Unattended-Upgrade::Origins-Pattern { "origin=Vulcan"; };`.

The package has no maintainer scripts: an upgrade replaces the files and starts, restarts or
enables nothing, so a service that runs Vulcan (`vulcan daemon install` or your own unit) keeps the
old executable until it is restarted, for example by needrestart or a dpkg hook.

GitHub may briefly serve a replaced index file after a new build is published; `apt update` then
reports a hash mismatch for that run and succeeds on the next one.

## Container image

`ghcr.io/tionis/vulcan` is Debian slim with the release's own Debian package installed, for amd64
and arm64. It is built from the same checked packages as the APT repositories:

| Tag | Contents |
|---|---|
| `rolling`, `<rolling version>` | builds of `main`, once the rolling signing workflow has signed them |
| `latest`, `<major>.<minor>`, `<version>` | tagged releases, once the operator has signed them |

The image runs `vulcan daemon start` in the foreground as user `vulcan` (uid and gid 10001), with
`tini` as PID 1 to reap the Git and SSH processes sync starts. `HOME` is `/data`, the image's one
volume: device configuration (`/data/.config/vulcan/daemon.toml`), daemon state, vaults, SSH keys
and the Git identity all live there. Any other command runs in place of the daemon:

```sh
docker volume create vulcan
docker run --rm -v vulcan:/data --entrypoint git ghcr.io/tionis/vulcan:rolling \
  config --global user.email vulcan@example.org        # commits need an author
docker run --rm -v vulcan:/data ghcr.io/tionis/vulcan:rolling daemon apply --no-service
docker run -d --name vulcan -v vulcan:/data -p 8765:8765 ghcr.io/tionis/vulcan:rolling
docker exec vulcan vulcan daemon status
```

Write `daemon.toml` into the volume first (see the [device configuration
guide](guide/device-config.md)); `daemon apply --no-service` clones its vaults and stores their
identities without touching a service, which the container runtime supervises instead. The
daemon's own API stays on loopback inside the container, so `docker exec` reaches it and nothing
outside does. To serve clients outside the container, declare an MCP
remote with `bind = "0.0.0.0:8765"` and its authentication, and publish that port. A bind-mounted
host directory must be writable by uid 10001, or run the container with `--user` matching its
owner. Upgrade by pulling a newer tag and recreating the container; the daemon stops cleanly on the
container runtime's stop signal.

## Checksum-verifying installers

The POSIX installer supports Linux and macOS and defaults to `~/.local`:

```sh
curl -fsSL https://raw.githubusercontent.com/tionis/vulcan/v0.6.2/scripts/install.sh | \
  sh -s -- --version 0.6.2 --dry-run
```

Review the plan, remove `--dry-run`, and ensure `~/.local/bin` is on `PATH`. Pass an explicit
`--prefix`; for example `--prefix /usr/local`, only when a system-wide installation is intended and
the invoking user has the required permission.

On Windows, download `scripts/install.ps1` from the matching tag and review:

```powershell
.\install.ps1 -Version 0.2.1 -DryRun
.\install.ps1 -Version 0.2.1 -AddToPath
```

The default Windows prefix is `%LOCALAPPDATA%\Programs\Vulcan`. `-AddToPath` is explicit because it
changes the persistent user environment. Both installers validate OS/architecture and SHA-256 before
replacing the executable, and neither writes daemon configuration or starts a service.

Each release also contains generated Homebrew formula and WinGet portable-manifest publication
inputs from the same verified artifact manifest. They are not yet published to a tap or the central
WinGet repository. The prospective Homebrew formula supports Linux and macOS and defines an optional
service using Homebrew's stable `opt_bin` path.

## Daemon service

Review and install the user service explicitly:

```sh
vulcan daemon install --dry-run
vulcan daemon install
vulcan daemon status
```

Linux uses `systemd --user`, macOS uses a LaunchAgent in `~/Library/LaunchAgents`, and Windows uses
a Task Scheduler logon task bound to the current user SID. The Windows task uses the current
interactive token at least privilege, stores no password, and does not require an Administrator
terminal. Installation starts it immediately through Task Scheduler; subsequent logons launch the
daemon through its detached background path. On the supported Windows 11 24H2 or newer baseline,
the executable's console-allocation manifest prevents even a transient terminal window from being
created. Git subprocesses launched by background synchronization also use Windows' no-window
process creation mode, including helpers they spawn. No second launcher executable is installed.

`vulcan daemon stop`, foreground Ctrl-C, and graceful service-manager termination enqueue one last
sync for every active Git-backed wiki before workers exit. The daemon waits up to 30 seconds and
then cooperatively cancels unfinished final jobs; Linux and macOS service definitions allow a
40-second stop window for cleanup. Re-run `vulcan daemon install` after upgrading so an older native
service definition receives these stop settings. Paused and non-Git registrations remain excluded.
After a suspend that does not offer a usable pre-sleep event, the daemon detects the clock gap and
syncs immediately after resume. Abrupt power loss, forced process termination, unavailable network,
and an OS that kills user processes without a grace period cannot guarantee remote publication.

To remove only the service projection:

```sh
vulcan daemon uninstall --dry-run
vulcan daemon uninstall
```

Service removal and package removal preserve registered wikis, vault files, credentials, journals,
conflict records, and other device state. Remove those separately only when you deliberately want to
discard them.

Optional daemon-provider secrets may be stored as literal `NAME=value` records in
`$XDG_CONFIG_HOME/vulcan/daemon.env` (normally `~/.config/vulcan/daemon.env`). On Linux and macOS,
set mode `0600`. Inherited environment variables take precedence. The file does not support shell
expansion or commands.

## Development fallback

From a source checkout with the pinned Rust toolchain installed:

```sh
cargo install --locked --path vulcan-cli
```

This builds the current checkout and is intended as a development or fallback installation path.

## Upgrade, rollback, and removal

For a portable installation, use `vulcan self-update apply` once signed channels are available, or
run the same installer with the new version. The executable is staged and replaced at its stable
path. Then preview and refresh the native service so it cannot retain an obsolete executable path:

```sh
vulcan daemon install --dry-run
vulcan daemon install
vulcan daemon status
```

To roll back, run the installer with the prior supported version and refresh the service again. To
remove Vulcan, first run `vulcan daemon uninstall`, then remove the installed binary, man page, and
completion files from the selected prefix (or uninstall through the package manager). A portable
self-update installation may also leave a hidden `.<binary>.vulcan-update.lock` and, on platforms
that lock a running executable, a reported `.<binary>.vulcan-update-backup-<id>` beside the binary;
remove those only after every Vulcan process has stopped. This preserves all user and vault state by
design.

Release archives are currently checksum-verifiable but unsigned. Production macOS notarization,
Developer-ID signing, Windows Authenticode signing, and signed provenance remain separate release
gates; contributor builds must not be represented as signed production releases.
