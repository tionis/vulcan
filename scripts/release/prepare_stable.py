#!/usr/bin/env python3
"""Prepare a stable release commit, or check that one is consistent.

    prepare_stable.py X.Y.Z                 bump the working tree to X.Y.Z
    prepare_stable.py --check-consistency   every version reference names the
                                            workspace version (holds between
                                            releases; a unit test runs it)
    prepare_stable.py --check --tag vX.Y.Z  the tagged tree is a finished
                                            release of X.Y.Z (release.yml's gate)

The bump edits the workspace version, the internal `vulcan-*` dependency
entries of every workspace member, Cargo.lock (through `cargo update -w`), the
composite snapshot's version line, the install example in
docs/installation.md and the changelog's `## Unreleased` heading. It commits,
tags and runs no gates: those stay deliberate. See docs/design/release-flow.md
and docs/release-checklist.md.

Standard library only.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import glob
import pathlib
import re
import subprocess
import sys
import tomllib
from typing import Callable, Sequence


REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]

SNAPSHOT = pathlib.Path("vulcan-cli/tests/snapshots/commands_composite.json")
INSTALLATION = pathlib.Path("docs/installation.md")
CHANGELOG = pathlib.Path("CHANGELOG.md")
CARGO_LOCK = pathlib.Path("Cargo.lock")

PRE_ALPHA = (
    "Vulcan is still pre-alpha: keep independent backups and review mutations with `--dry-run`."
)
PLACEHOLDER_MARKER = "TODO(release)"
PLACEHOLDER = (
    f"{PLACEHOLDER_MARKER}: write the intro paragraph: what this release brings, upgrade notes "
    "and the main fixes."
)

DEPENDENCY_KINDS = ("dependencies", "dev-dependencies", "build-dependencies")
VERSION_RE = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
TAG_RE = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
HEADER_RE = re.compile(r"^\s*\[([^\[\]]+)\]\s*(#.*)?$")
DEP_LINE_RE = re.compile(
    r'^(?P<head>\s*(?P<name>vulcan-[A-Za-z0-9_-]+)\s*=\s*\{.*?\bversion\s*=\s*")'
    r'(?P<version>[^"]*)'
    r'(?P<tail>".*)$'
)
SNAPSHOT_RE = re.compile(r'^(    "name": "vulcan",\n    "version": ")([^"]+)(")$', re.MULTILINE)
INSTALL_URL_RE = re.compile(
    r"(raw\.githubusercontent\.com/tionis/vulcan/v)([0-9]+\.[0-9]+\.[0-9]+)(/scripts/install\.sh)"
)
INSTALL_VERSION_RE = re.compile(r"(sh -s -- --version )([0-9]+\.[0-9]+\.[0-9]+)( --dry-run)")
# The Windows example names the version twice (`-DryRun`, then `-AddToPath`).
INSTALL_PS_RE = re.compile(r"(\.\\install\.ps1 -Version )([0-9]+\.[0-9]+\.[0-9]+)( -)")
INSTALL_PS_COUNT = 2
RELEASED_HEADING_RE = re.compile(r"^## (\S+) — (\d{4}-\d{2}-\d{2})$")
WORKSPACE_VERSION_RE = re.compile(r'^(version\s*=\s*")([^"]*)(".*)$')


class ReleaseError(Exception):
    """A refusal or a failed check; the message says what to fix."""


Runner = Callable[[Sequence[str], pathlib.Path], subprocess.CompletedProcess]


def default_runner(command: Sequence[str], cwd: pathlib.Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        list(command), cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
    )


def parse_version(text: str) -> tuple[int, int, int]:
    match = VERSION_RE.fullmatch(text)
    if match is None:
        raise ReleaseError(f"not a plain X.Y.Z version: {text!r}")
    return tuple(int(part) for part in match.groups())  # type: ignore[return-value]


# --- the workspace -----------------------------------------------------------


@dataclasses.dataclass(frozen=True)
class InternalDep:
    manifest: pathlib.Path
    table: str
    name: str
    version: str


def load_toml(path: pathlib.Path) -> dict:
    with path.open("rb") as handle:
        return tomllib.load(handle)


def workspace_version(root: pathlib.Path) -> str:
    return load_toml(root / "Cargo.toml")["workspace"]["package"]["version"]


def member_manifests(root: pathlib.Path) -> list[pathlib.Path]:
    workspace = load_toml(root / "Cargo.toml")["workspace"]
    excluded = {(root / item).resolve() for item in workspace.get("exclude", [])}
    manifests = []
    for pattern in workspace.get("members", []):
        for directory in sorted(glob.glob(str(root / pattern))):
            path = pathlib.Path(directory).resolve()
            if path in excluded or not (path / "Cargo.toml").is_file():
                continue
            manifests.append(path / "Cargo.toml")
    if not manifests:
        raise ReleaseError("the workspace Cargo.toml lists no members")
    return manifests


def dependency_tables(manifest: dict) -> list[tuple[str, dict]]:
    tables = [(kind, manifest[kind]) for kind in DEPENDENCY_KINDS if kind in manifest]
    for target, target_table in manifest.get("target", {}).items():
        for kind in DEPENDENCY_KINDS:
            if kind in target_table:
                tables.append((f"target.'{target}'.{kind}", target_table[kind]))
    return tables


def internal_deps(root: pathlib.Path) -> list[InternalDep]:
    """Every `vulcan-*` dependency with both `path` and `version`, per table."""
    found = []
    for manifest_path in member_manifests(root):
        manifest = load_toml(manifest_path)
        for table_name, table in dependency_tables(manifest):
            for name, spec in table.items():
                if (
                    name.startswith("vulcan-")
                    and isinstance(spec, dict)
                    and "path" in spec
                    and "version" in spec
                ):
                    found.append(
                        InternalDep(
                            manifest_path.relative_to(root.resolve()),
                            table_name,
                            name,
                            spec["version"],
                        )
                    )
    return found


def workspace_package_names(root: pathlib.Path) -> set[str]:
    return {load_toml(path)["package"]["name"] for path in member_manifests(root)}


def is_dependency_header(header: str) -> bool:
    header = header.strip()
    if header in DEPENDENCY_KINDS:
        return True
    return header.startswith("target.") and any(
        header.endswith("." + kind) for kind in DEPENDENCY_KINDS
    )


# --- edits -------------------------------------------------------------------


def rewrite_workspace_version(text: str, new: str) -> str:
    lines = text.splitlines(keepends=True)
    section = None
    edited = 0
    for index, line in enumerate(lines):
        header = HEADER_RE.match(line)
        if header:
            section = header.group(1).strip()
            continue
        if section == "workspace.package":
            match = WORKSPACE_VERSION_RE.match(line.rstrip("\r\n"))
            if match:
                ending = line[len(line.rstrip("\r\n")) :]
                lines[index] = f"{match.group(1)}{new}{match.group(3)}{ending}"
                edited += 1
    if edited != 1:
        raise ReleaseError(
            f"expected one version line in [workspace.package] of Cargo.toml, found {edited}"
        )
    return "".join(lines)


def rewrite_manifest_deps(text: str, new: str) -> tuple[str, int]:
    """Rewrite the version of single-line `vulcan-*` inline tables that also have a path."""
    lines = text.splitlines(keepends=True)
    in_dependencies = False
    edited = 0
    for index, line in enumerate(lines):
        header = HEADER_RE.match(line)
        if header:
            in_dependencies = is_dependency_header(header.group(1))
            continue
        if not in_dependencies:
            continue
        body = line.rstrip("\r\n")
        match = DEP_LINE_RE.match(body)
        if match is None or not re.search(r"\bpath\s*=", body):
            continue
        ending = line[len(body) :]
        lines[index] = f"{match.group('head')}{new}{match.group('tail')}{ending}"
        edited += 1
    return "".join(lines), edited


def replace_exactly_once(
    text: str, pattern: re.Pattern, new: str, what: str, count: int = 1
) -> str:
    matches = list(pattern.finditer(text))
    if len(matches) != count:
        expected = "exactly one" if count == 1 else f"exactly {count}"
        raise ReleaseError(f"expected {expected} {what}, found {len(matches)}")
    return pattern.sub(lambda match: f"{match.group(1)}{new}{match.group(3)}", text)


def changelog_top_section(text: str) -> tuple[str, str]:
    """The first `## ` heading and the text up to the next one."""
    lines = text.splitlines()
    for index, line in enumerate(lines):
        if line.startswith("## "):
            body = []
            for following in lines[index + 1 :]:
                if following.startswith("## "):
                    break
                body.append(following)
            return line, "\n".join(body)
        if line.strip() and not line.startswith("# "):
            break
    raise ReleaseError("CHANGELOG.md does not start with a `## ` section after its title")


def rewrite_changelog(text: str, new: str, today: datetime.date) -> str:
    heading, body = changelog_top_section(text)
    if heading != "## Unreleased":
        raise ReleaseError(f"CHANGELOG.md's top section is {heading!r}, not `## Unreleased`")
    if not body.strip():
        raise ReleaseError("CHANGELOG.md's `## Unreleased` section is empty")
    replacement = f"## {new} — {today.isoformat()}\n\n{PLACEHOLDER}\n{PRE_ALPHA}\n"
    return text.replace("## Unreleased\n", replacement, 1)


def lock_versions(lock_text: str) -> list[tuple[str, str]]:
    return [
        (package["name"], package.get("version", ""))
        for package in tomllib.loads(lock_text).get("package", [])
    ]


def check_lock_diff(before: str, after: str, members: set[str], new: str) -> None:
    """Cargo.lock may change only workspace packages' version lines, to `new`."""
    before_lines, after_lines = before.splitlines(), after.splitlines()
    if len(before_lines) != len(after_lines):
        raise ReleaseError("cargo update changed Cargo.lock beyond workspace versions")
    for old_line, new_line in zip(before_lines, after_lines):
        if old_line != new_line and not (
            old_line.startswith("version = ") and new_line.startswith("version = ")
        ):
            raise ReleaseError(
                f"cargo update changed Cargo.lock beyond workspace versions: {new_line!r}"
            )
    old_packages, new_packages = lock_versions(before), lock_versions(after)
    if [name for name, _ in old_packages] != [name for name, _ in new_packages]:
        raise ReleaseError("cargo update changed Cargo.lock's package list")
    for (name, old_version), (_, new_version) in zip(old_packages, new_packages):
        if name in members:
            if new_version != new:
                raise ReleaseError(f"Cargo.lock names {name} {new_version}, expected {new}")
        elif old_version != new_version:
            raise ReleaseError(f"cargo update moved {name} from {old_version} to {new_version}")


def cargo_update(root: pathlib.Path, runner: Runner) -> None:
    result = runner(["cargo", "update", "-w", "--offline"], root)
    if result.returncode == 0:
        return
    result = runner(["cargo", "update", "-w"], root)
    if result.returncode != 0:
        raise ReleaseError(f"cargo update -w failed:\n{result.stderr}")


# --- refusals ----------------------------------------------------------------


def git(root: pathlib.Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(root), *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if result.returncode != 0:
        raise ReleaseError(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout.strip()


def require_clean_main(root: pathlib.Path) -> None:
    if git(root, "status", "--porcelain"):
        raise ReleaseError("the working tree is not clean; prepare a release from a clean worktree")
    head = git(root, "rev-parse", "HEAD")
    try:
        upstream = git(root, "rev-parse", "--verify", "origin/main^{commit}")
    except ReleaseError as error:
        raise ReleaseError("origin/main is unknown; run `git fetch origin` first") from error
    if head != upstream:
        raise ReleaseError(
            f"HEAD ({head[:12]}) is not origin/main ({upstream[:12]}); "
            "run `git fetch origin` and start from origin/main"
        )


# --- the bump ----------------------------------------------------------------


def bump(
    root: pathlib.Path,
    new: str,
    *,
    runner: Runner = default_runner,
    today: datetime.date | None = None,
    check_git: bool = True,
) -> list[pathlib.Path]:
    """Bump the working tree at `root` to `new`; return the changed files."""
    root = root.resolve()
    today = today or datetime.datetime.now(datetime.timezone.utc).date()
    if check_git:
        require_clean_main(root)
    old = workspace_version(root)
    if parse_version(new) <= parse_version(old):
        raise ReleaseError(f"{new} is not greater than the workspace version {old}")

    # Read and compute every edit before writing anything.
    changelog = rewrite_changelog((root / CHANGELOG).read_text(encoding="utf-8"), new, today)
    snapshot = replace_exactly_once(
        (root / SNAPSHOT).read_text(encoding="utf-8"),
        SNAPSHOT_RE,
        new,
        f"top-level vulcan version line in {SNAPSHOT}",
    )
    installation = (root / INSTALLATION).read_text(encoding="utf-8")
    installation = replace_exactly_once(
        installation, INSTALL_URL_RE, new, f"install.sh URL in {INSTALLATION}"
    )
    installation = replace_exactly_once(
        installation, INSTALL_VERSION_RE, new, f"`--version` install example in {INSTALLATION}"
    )
    installation = replace_exactly_once(
        installation,
        INSTALL_PS_RE,
        new,
        f"`install.ps1 -Version` examples in {INSTALLATION}",
        INSTALL_PS_COUNT,
    )
    root_manifest = rewrite_workspace_version(
        (root / "Cargo.toml").read_text(encoding="utf-8"), new
    )
    expected = internal_deps(root)
    manifests: dict[pathlib.Path, str] = {}
    edited_total = 0
    for relative in sorted({dep.manifest for dep in expected}):
        text, edited = rewrite_manifest_deps((root / relative).read_text(encoding="utf-8"), new)
        manifests[relative] = text
        edited_total += edited
    if edited_total != len(expected):
        raise ReleaseError(
            f"rewrote {edited_total} internal dependency lines but the manifests declare "
            f"{len(expected)}; every `vulcan-*` entry with path and version must be a "
            "single-line inline table"
        )

    try:
        return _write_bump(
            root, new, root_manifest, manifests, expected, snapshot, installation, changelog, runner
        )
    except ReleaseError as error:
        raise ReleaseError(
            f"{error}\n(the working tree is partly edited; `git checkout -- .` restores it)"
        ) from error


def _write_bump(
    root: pathlib.Path,
    new: str,
    root_manifest: str,
    manifests: dict[pathlib.Path, str],
    expected: list[InternalDep],
    snapshot: str,
    installation: str,
    changelog: str,
    runner: Runner,
) -> list[pathlib.Path]:
    changed = [pathlib.Path("Cargo.toml")]
    (root / "Cargo.toml").write_text(root_manifest, encoding="utf-8")
    for relative, text in manifests.items():
        (root / relative).write_text(text, encoding="utf-8")
        changed.append(relative)

    stale = [dep for dep in internal_deps(root) if dep.version != new]
    if stale or len(internal_deps(root)) != len(expected):
        raise ReleaseError(
            "internal dependencies still name another version after the rewrite: "
            + ", ".join(f"{dep.manifest} [{dep.table}] {dep.name} {dep.version}" for dep in stale)
        )
    if workspace_version(root) != new:
        raise ReleaseError("the workspace version did not change")

    lock_before = (root / CARGO_LOCK).read_text(encoding="utf-8")
    cargo_update(root, runner)
    check_lock_diff(
        lock_before,
        (root / CARGO_LOCK).read_text(encoding="utf-8"),
        workspace_package_names(root),
        new,
    )
    changed.append(CARGO_LOCK)

    (root / SNAPSHOT).write_text(snapshot, encoding="utf-8")
    (root / INSTALLATION).write_text(installation, encoding="utf-8")
    (root / CHANGELOG).write_text(changelog, encoding="utf-8")
    changed += [SNAPSHOT, INSTALLATION, CHANGELOG]
    return changed


# --- the checks --------------------------------------------------------------


def consistency_problems(root: pathlib.Path) -> list[str]:
    root = root.resolve()
    version = workspace_version(root)
    problems = []
    for dep in internal_deps(root):
        if dep.version != version:
            problems.append(
                f"{dep.manifest} [{dep.table}] {dep.name} names {dep.version}, "
                f"the workspace is {version}"
            )
    members = workspace_package_names(root)
    lock_path = root / CARGO_LOCK
    if lock_path.is_file():
        for name, locked in lock_versions(lock_path.read_text(encoding="utf-8")):
            if name in members and locked != version:
                problems.append(f"Cargo.lock names {name} {locked}, the workspace is {version}")
    snapshot = SNAPSHOT_RE.findall((root / SNAPSHOT).read_text(encoding="utf-8"))
    if len(snapshot) != 1:
        problems.append(f"expected one top-level vulcan version line in {SNAPSHOT}")
    elif snapshot[0][1] != version:
        problems.append(f"{SNAPSHOT} names {snapshot[0][1]}, the workspace is {version}")
    installation = (root / INSTALLATION).read_text(encoding="utf-8")
    for pattern, what, count in (
        (INSTALL_URL_RE, "install.sh URL", 1),
        (INSTALL_VERSION_RE, "`--version` install example", 1),
        (INSTALL_PS_RE, "`install.ps1 -Version` example", INSTALL_PS_COUNT),
    ):
        found = pattern.findall(installation)
        if len(found) != count:
            problems.append(f"expected {count} {what} in {INSTALLATION}, found {len(found)}")
            continue
        for match in found:
            if match[1] != version:
                problems.append(
                    f"the {what} in {INSTALLATION} names {match[1]}, the workspace is {version}"
                )
                break
    try:
        heading, _ = changelog_top_section((root / CHANGELOG).read_text(encoding="utf-8"))
    except ReleaseError as error:
        problems.append(str(error))
    else:
        released = RELEASED_HEADING_RE.match(heading)
        if heading != "## Unreleased" and not (released and released.group(1) == version):
            problems.append(
                f"CHANGELOG.md's top section is {heading!r}; expected `## Unreleased` "
                f"or `## {version} — <date>`"
            )
    return problems


def release_problems(root: pathlib.Path, tag: str) -> list[str]:
    root = root.resolve()
    if TAG_RE.fullmatch(tag) is None:
        return [f"{tag!r} is not a stable release tag vX.Y.Z"]
    tag_version = tag[1:]
    version = workspace_version(root)
    problems = []
    if tag_version != version:
        problems.append(f"the tag names {tag_version}, the workspace is {version}")
    problems += consistency_problems(root)
    try:
        heading, body = changelog_top_section((root / CHANGELOG).read_text(encoding="utf-8"))
    except ReleaseError:
        return problems
    released = RELEASED_HEADING_RE.match(heading)
    if not (released and released.group(1) == tag_version):
        problems.append(
            f"CHANGELOG.md's top section is {heading!r}, not `## {tag_version} — <date>`"
        )
    else:
        try:
            datetime.date.fromisoformat(released.group(2))
        except ValueError:
            problems.append(f"CHANGELOG.md's release date {released.group(2)!r} is not a date")
    if PLACEHOLDER_MARKER in body:
        problems.append(f"CHANGELOG.md's top section still has the {PLACEHOLDER_MARKER} paragraph")
    if PRE_ALPHA not in body:
        problems.append("CHANGELOG.md's top section lacks the pre-alpha sentence")
    return problems


# --- command line ------------------------------------------------------------


NEXT_STEPS = """\
Next:
  1. Replace the {marker} paragraph at the top of CHANGELOG.md with the release's intro.
  2. Review `git diff`, then run the gates (docs/release-checklist.md).
  3. Commit as `release: Vulcan {version}`, push, then tag and push the tag:
       git -c tag.gpgSign=false tag -a v{version} -m "Vulcan {version}"
       git push origin v{version}
  4. After release.yml succeeds, from this clone:
       scripts/release/sign_stable_release.py --tag v{version}
"""


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("version", nargs="?", help="the new X.Y.Z (bump mode)")
    parser.add_argument("--check-consistency", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--tag", help="the release tag vX.Y.Z (with --check)")
    parser.add_argument("--repo", type=pathlib.Path, default=REPO_ROOT)
    args = parser.parse_args(argv)

    modes = sum([bool(args.version), args.check_consistency, args.check])
    if modes != 1:
        parser.error("give exactly one of: a version, --check-consistency, --check --tag vX.Y.Z")
    if args.check != bool(args.tag):
        parser.error("--tag goes with --check")

    try:
        if args.version:
            changed = bump(args.repo, args.version)
            print(f"Prepared Vulcan {args.version}. Changed:")
            for path in changed:
                print(f"  {path.as_posix()}")
            print(NEXT_STEPS.format(marker=PLACEHOLDER_MARKER, version=args.version), end="")
            return 0
        problems = (
            consistency_problems(args.repo)
            if args.check_consistency
            else release_problems(args.repo, args.tag)
        )
    except ReleaseError as error:
        print(f"prepare_stable: {error}", file=sys.stderr)
        return 1
    if problems:
        for problem in problems:
            print(f"prepare_stable: {problem}", file=sys.stderr)
        return 1
    print("consistent" if args.check_consistency else f"{args.tag} is a consistent release")
    return 0


if __name__ == "__main__":
    sys.exit(main())
