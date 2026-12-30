from __future__ import annotations

import contextlib
import datetime
import importlib.util
import io
import pathlib
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest


SCRIPT_ROOT = pathlib.Path(__file__).resolve().parents[1]
REPO_ROOT = SCRIPT_ROOT.parents[1]

spec = importlib.util.spec_from_file_location("prepare_stable", SCRIPT_ROOT / "prepare_stable.py")
prepare = importlib.util.module_from_spec(spec)
assert spec.loader is not None
sys.modules["prepare_stable"] = prepare
spec.loader.exec_module(prepare)

TODAY = datetime.date(2027, 1, 5)
PRE_ALPHA = prepare.PRE_ALPHA

ROOT_MANIFEST = """\
[workspace]
members = ["alpha", "beta", "support"]
exclude = ["fuzz"]
resolver = "2"

[workspace.package]
version = "1.4.2"
edition = "2021"

[workspace.dependencies]
serde = "1.4.2"
"""

ALPHA_MANIFEST = """\
[package]
name = "vulcan-alpha"
version.workspace = true

[dependencies]
serde = { version = "1.4.2" }
vulcan-beta = { path = "../beta", version = "1.4.2", default-features = false }
vulcan-registry = "1.4.2"

[target.'cfg(windows)'.dependencies]
vulcan-beta = { path = "../beta", version = "1.4.2" }

[dev-dependencies]
vulcan-support = { path = "../support" }
"""

BETA_MANIFEST = """\
[package]
name = "vulcan-beta"
version.workspace = true

[dependencies]
vulcan-support = { path = "../support", version = "1.4.2", optional = true }

[build-dependencies]
vulcan-support = { path = "../support", version = "1.4.2" }

[dev-dependencies]
vulcan-alpha = { path = "../alpha", version = "1.4.2", features = ["x"] }
"""

SUPPORT_MANIFEST = """\
[package]
name = "vulcan-support"
version.workspace = true
"""

FUZZ_MANIFEST = """\
[package]
name = "vulcan-fuzz"
version = "0.0.0"

[dependencies]
vulcan-alpha = { path = "../alpha", version = "1.4.2" }
"""

LOCK = """\
version = 4

[[package]]
name = "serde"
version = "1.4.2"

[[package]]
name = "vulcan-alpha"
version = "1.4.2"
dependencies = [
 "vulcan-beta",
]

[[package]]
name = "vulcan-beta"
version = "1.4.2"

[[package]]
name = "vulcan-support"
version = "1.4.2"
"""

SNAPSHOT = """\
{
  "commands": {
    "args": [],
    "name": "vulcan",
    "version": "1.4.2"
  },
  "other": {
    "nested": {
      "name": "vulcan",
      "version": "9.9.9"
    }
  }
}
"""

INSTALLATION = """\
# Installation

```sh
curl -fsSL https://raw.githubusercontent.com/tionis/vulcan/v<version>/scripts/install.sh | \\
  sh -s -- --version <version> --dry-run
```

## Checksum-verifying installers

```sh
curl -fsSL https://raw.githubusercontent.com/tionis/vulcan/v1.4.2/scripts/install.sh | \\
  sh -s -- --version 1.4.2 --dry-run
```

```powershell
.\\install.ps1 -Version 1.4.2 -DryRun
.\\install.ps1 -Version 1.4.2 -AddToPath
```
"""

CHANGELOG_UNRELEASED = """\
# Changelog

## Unreleased

### Highlights

- Something new.

## 1.4.2 — 2026-12-01

The previous release.
"""


def released_changelog(version: str, date: str = "2026-12-29", intro: str | None = None) -> str:
    intro = intro if intro is not None else f"Vulcan {version} brings things.\n{PRE_ALPHA}"
    return CHANGELOG_UNRELEASED.replace("## Unreleased\n", f"## {version} — {date}\n\n{intro}\n", 1)


def git(root: pathlib.Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(root), *args],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    ).stdout.strip()


class FakeCargo:
    """Stands in for `cargo update -w`: moves workspace packages in Cargo.lock."""

    def __init__(self, offline_fails: bool = False, extra_change: bool = False) -> None:
        self.calls: list[list[str]] = []
        self.offline_fails = offline_fails
        self.extra_change = extra_change

    def __call__(self, command, cwd):
        self.calls.append(list(command))
        if self.offline_fails and "--offline" in command:
            return subprocess.CompletedProcess(command, 101, "", "offline: no index")
        version = prepare.workspace_version(cwd)
        members = prepare.workspace_package_names(cwd)
        lock = cwd / "Cargo.lock"
        out, current = [], None
        for line in lock.read_text(encoding="utf-8").splitlines(keepends=True):
            name = re.match(r'name = "([^"]+)"', line)
            if name:
                current = name.group(1)
            if line.startswith("version = ") and current in members:
                line = f'version = "{version}"\n'
            elif self.extra_change and line.startswith("version = ") and current == "serde":
                line = 'version = "1.5.0"\n'
            out.append(line)
        lock.write_text("".join(out), encoding="utf-8")
        return subprocess.CompletedProcess(command, 0, "", "")


class Fixture:
    def __init__(self, changelog: str = CHANGELOG_UNRELEASED) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self._tmp.name)
        files = {
            "Cargo.toml": ROOT_MANIFEST,
            "alpha/Cargo.toml": ALPHA_MANIFEST,
            "beta/Cargo.toml": BETA_MANIFEST,
            "support/Cargo.toml": SUPPORT_MANIFEST,
            "fuzz/Cargo.toml": FUZZ_MANIFEST,
            "Cargo.lock": LOCK,
            "vulcan-cli/tests/snapshots/commands_composite.json": SNAPSHOT,
            "docs/installation.md": INSTALLATION,
            "CHANGELOG.md": changelog,
        }
        for relative, content in files.items():
            self.write(relative, content)
        git(self.root, "init", "-q", "-b", "main")
        git(self.root, "add", "-A")
        git(
            self.root,
            "-c", "user.name=Test",
            "-c", "user.email=test@example.invalid",
            "-c", "commit.gpgSign=false",
            "commit", "-q", "-m", "init",
        )
        git(self.root, "update-ref", "refs/remotes/origin/main", "HEAD")

    def write(self, relative: str, content: str) -> None:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def read(self, relative: str) -> str:
        return (self.root / relative).read_text(encoding="utf-8")

    def close(self) -> None:
        self._tmp.cleanup()


class FixtureTest(unittest.TestCase):
    changelog = CHANGELOG_UNRELEASED

    def setUp(self) -> None:
        self.fixture = Fixture(self.changelog)
        self.addCleanup(self.fixture.close)
        self.root = self.fixture.root

    def bump(self, version: str = "1.4.3", cargo: FakeCargo | None = None):
        return prepare.bump(self.root, version, runner=cargo or FakeCargo(), today=TODAY)

    def finish_changelog(self) -> None:
        text = self.fixture.read("CHANGELOG.md")
        self.fixture.write(
            "CHANGELOG.md", text.replace(prepare.PLACEHOLDER, "Vulcan 1.4.3 fixes things.")
        )


class BumpTest(FixtureTest):
    def test_bump_rewrites_every_release_file(self) -> None:
        cargo = FakeCargo()
        changed = self.bump(cargo=cargo)

        self.assertEqual(
            sorted(path.as_posix() for path in changed),
            sorted(
                [
                    "Cargo.toml",
                    "alpha/Cargo.toml",
                    "beta/Cargo.toml",
                    "Cargo.lock",
                    "vulcan-cli/tests/snapshots/commands_composite.json",
                    "docs/installation.md",
                    "CHANGELOG.md",
                ]
            ),
        )
        self.assertEqual(cargo.calls, [["cargo", "update", "-w", "--offline"]])
        self.assertEqual(prepare.workspace_version(self.root), "1.4.3")
        self.assertIn('serde = "1.4.2"', self.fixture.read("Cargo.toml"))

        alpha = self.fixture.read("alpha/Cargo.toml")
        self.assertEqual(
            alpha,
            ALPHA_MANIFEST.replace(
                'vulcan-beta = { path = "../beta", version = "1.4.2"',
                'vulcan-beta = { path = "../beta", version = "1.4.3"',
            ),
        )
        # Unrelated entries with the old version string stay as they were.
        self.assertIn('serde = { version = "1.4.2" }', alpha)
        self.assertIn('vulcan-registry = "1.4.2"', alpha)
        self.assertIn('vulcan-support = { path = "../support" }', alpha)
        self.assertNotIn("1.4.2", self.fixture.read("beta/Cargo.toml"))
        self.assertEqual(self.fixture.read("fuzz/Cargo.toml"), FUZZ_MANIFEST)
        self.assertTrue(all(dep.version == "1.4.3" for dep in prepare.internal_deps(self.root)))
        self.assertEqual(len(prepare.internal_deps(self.root)), 5)

        lock = prepare.lock_versions(self.fixture.read("Cargo.lock"))
        self.assertIn(("serde", "1.4.2"), lock)
        self.assertIn(("vulcan-support", "1.4.3"), lock)

        snapshot = self.fixture.read("vulcan-cli/tests/snapshots/commands_composite.json")
        self.assertIn('"name": "vulcan",\n    "version": "1.4.3"', snapshot)
        self.assertIn('"version": "9.9.9"', snapshot)

        installation = self.fixture.read("docs/installation.md")
        self.assertIn("tionis/vulcan/v1.4.3/scripts/install.sh", installation)
        self.assertIn("--version 1.4.3 --dry-run", installation)
        self.assertIn("install.ps1 -Version 1.4.3 -DryRun", installation)
        self.assertIn("install.ps1 -Version 1.4.3 -AddToPath", installation)
        self.assertIn("tionis/vulcan/v<version>/scripts/install.sh", installation)

        changelog = self.fixture.read("CHANGELOG.md")
        self.assertTrue(
            changelog.startswith(
                "# Changelog\n\n## 1.4.3 — 2027-01-05\n\n"
                f"{prepare.PLACEHOLDER}\n{PRE_ALPHA}\n\n### Highlights\n"
            ),
            changelog,
        )
        self.assertIn("## 1.4.2 — 2026-12-01", changelog)

        # Consistent right after the bump; a finished release once the intro is written.
        self.assertEqual(prepare.consistency_problems(self.root), [])
        self.assertTrue(
            any("TODO(release)" in problem for problem in prepare.release_problems(self.root, "v1.4.3"))
        )
        self.finish_changelog()
        self.assertEqual(prepare.release_problems(self.root, "v1.4.3"), [])

    def test_bump_falls_back_to_online_cargo_update(self) -> None:
        cargo = FakeCargo(offline_fails=True)
        self.bump(cargo=cargo)
        self.assertEqual(
            cargo.calls,
            [["cargo", "update", "-w", "--offline"], ["cargo", "update", "-w"]],
        )

    def test_bump_refuses_a_lock_change_beyond_workspace_versions(self) -> None:
        with self.assertRaisesRegex(prepare.ReleaseError, "serde"):
            self.bump(cargo=FakeCargo(extra_change=True))

    def test_refuses_a_dirty_tree(self) -> None:
        self.fixture.write("stray.txt", "x")
        with self.assertRaisesRegex(prepare.ReleaseError, "not clean"):
            self.bump()

    def test_refuses_head_other_than_origin_main(self) -> None:
        git(self.root, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.fixture.write("CHANGELOG.md", CHANGELOG_UNRELEASED + "\nmore\n")
        git(self.root, "add", "CHANGELOG.md")
        git(
            self.root,
            "-c", "user.name=Test",
            "-c", "user.email=test@example.invalid",
            "-c", "commit.gpgSign=false",
            "commit", "-q", "-m", "ahead",
        )
        with self.assertRaisesRegex(prepare.ReleaseError, "is not origin/main"):
            self.bump()

    def test_refuses_a_version_not_above_the_workspace(self) -> None:
        for version in ("1.4.2", "1.4.1", "1.3.9"):
            with self.subTest(version=version):
                with self.assertRaisesRegex(prepare.ReleaseError, "not greater"):
                    self.bump(version)
        self.assertEqual(git(self.root, "status", "--porcelain"), "")

    def test_refuses_a_version_that_is_not_plain(self) -> None:
        for version in ("1.5.0-rc.1", "v1.5.0", "1.5"):
            with self.subTest(version=version):
                with self.assertRaisesRegex(prepare.ReleaseError, "plain X.Y.Z"):
                    self.bump(version)

    def test_refuses_a_missing_unreleased_section(self) -> None:
        self.fixture.write("CHANGELOG.md", released_changelog("1.4.2"))
        with self.assertRaisesRegex(prepare.ReleaseError, "not `## Unreleased`"):
            prepare.bump(self.root, "1.4.3", runner=FakeCargo(), today=TODAY, check_git=False)
        self.assertEqual(self.fixture.read("Cargo.toml"), ROOT_MANIFEST)

    def test_refuses_an_empty_unreleased_section(self) -> None:
        self.fixture.write(
            "CHANGELOG.md", "# Changelog\n\n## Unreleased\n\n\n## 1.4.2 — 2026-12-01\n\nOld.\n"
        )
        with self.assertRaisesRegex(prepare.ReleaseError, "is empty"):
            prepare.bump(self.root, "1.4.3", runner=FakeCargo(), today=TODAY, check_git=False)
        self.assertEqual(self.fixture.read("Cargo.toml"), ROOT_MANIFEST)

    def test_refuses_an_internal_dependency_it_cannot_rewrite(self) -> None:
        self.fixture.write(
            "support/Cargo.toml",
            SUPPORT_MANIFEST
            + '\n[dependencies.vulcan-alpha]\npath = "../alpha"\nversion = "1.4.2"\n',
        )
        with self.assertRaisesRegex(prepare.ReleaseError, "single-line inline table"):
            prepare.bump(self.root, "1.4.3", runner=FakeCargo(), today=TODAY, check_git=False)
        self.assertEqual(self.fixture.read("Cargo.toml"), ROOT_MANIFEST)


class ConsistencyTest(FixtureTest):
    def test_passes_on_unreleased(self) -> None:
        self.assertEqual(prepare.consistency_problems(self.root), [])

    def test_passes_on_a_released_section(self) -> None:
        self.fixture.write("CHANGELOG.md", released_changelog("1.4.2"))
        self.assertEqual(prepare.consistency_problems(self.root), [])

    def test_fails_on_another_released_version(self) -> None:
        self.fixture.write("CHANGELOG.md", released_changelog("1.4.1"))
        problems = prepare.consistency_problems(self.root)
        self.assertEqual(len(problems), 1)
        self.assertIn("CHANGELOG.md", problems[0])

    def test_fails_on_each_drifted_file(self) -> None:
        drifts = {
            "beta/Cargo.toml": ('version = "1.4.2", features', 'version = "1.4.1", features'),
            "Cargo.lock": ('name = "vulcan-beta"\nversion = "1.4.2"', 'name = "vulcan-beta"\nversion = "1.4.1"'),
            "vulcan-cli/tests/snapshots/commands_composite.json": ('"version": "1.4.2"', '"version": "1.4.1"'),
            "docs/installation.md": ("--version 1.4.2", "--version 1.4.1"),
            "docs/installation.md (install.ps1)": ("-Version 1.4.2 -AddToPath", "-Version 1.4.1 -AddToPath"),
        }
        for label, (old, new) in drifts.items():
            relative = label.split(" ")[0]
            with self.subTest(file=label):
                original = self.fixture.read(relative)
                self.assertIn(old, original)
                self.fixture.write(relative, original.replace(old, new, 1))
                try:
                    problems = prepare.consistency_problems(self.root)
                    self.assertEqual(len(problems), 1, problems)
                finally:
                    self.fixture.write(relative, original)

    def test_command_line_exit_codes(self) -> None:
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(
                prepare.main(["--check-consistency", "--repo", str(self.root)]), 0
            )
        self.fixture.write("docs/installation.md", INSTALLATION.replace("v1.4.2", "v1.4.0"))
        with contextlib.redirect_stderr(io.StringIO()) as stderr:
            self.assertEqual(
                prepare.main(["--check-consistency", "--repo", str(self.root)]), 1
            )
        self.assertIn("install.sh URL", stderr.getvalue())


class ReleaseCheckTest(FixtureTest):
    def setUp(self) -> None:
        super().setUp()
        self.bump()
        self.finish_changelog()

    def test_passes_with_a_date_other_than_today(self) -> None:
        text = self.fixture.read("CHANGELOG.md").replace("2027-01-05", "2026-11-11")
        self.fixture.write("CHANGELOG.md", text)
        self.assertEqual(prepare.release_problems(self.root, "v1.4.3"), [])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(
                prepare.main(["--check", "--tag", "v1.4.3", "--repo", str(self.root)]), 0
            )

    def test_fails_on_each_single_missed_file(self) -> None:
        misses = {
            "Cargo.toml": ('version = "1.4.3"', 'version = "1.4.2"'),
            "alpha/Cargo.toml": ('version = "1.4.3" }', 'version = "1.4.2" }'),
            "beta/Cargo.toml": ('version = "1.4.3", optional', 'version = "1.4.2", optional'),
            "Cargo.lock": ('name = "vulcan-alpha"\nversion = "1.4.3"', 'name = "vulcan-alpha"\nversion = "1.4.2"'),
            "vulcan-cli/tests/snapshots/commands_composite.json": ('"version": "1.4.3"', '"version": "1.4.2"'),
            "docs/installation.md (URL)": ("vulcan/v1.4.3/", "vulcan/v1.4.2/"),
            "docs/installation.md (--version)": ("--version 1.4.3", "--version 1.4.2"),
            "docs/installation.md (install.ps1)": ("-Version 1.4.3 -DryRun", "-Version 1.4.2 -DryRun"),
            "CHANGELOG.md": ("## 1.4.3 — 2027-01-05", "## Unreleased"),
        }
        for label, (old, new) in misses.items():
            relative = label.split(" ")[0]
            with self.subTest(file=label):
                original = self.fixture.read(relative)
                self.assertIn(old, original)
                self.fixture.write(relative, original.replace(old, new, 1))
                try:
                    self.assertNotEqual(prepare.release_problems(self.root, "v1.4.3"), [])
                    with contextlib.redirect_stderr(io.StringIO()):
                        self.assertEqual(
                            prepare.main(
                                ["--check", "--tag", "v1.4.3", "--repo", str(self.root)]
                            ),
                            1,
                        )
                finally:
                    self.fixture.write(relative, original)
        self.assertEqual(prepare.release_problems(self.root, "v1.4.3"), [])

    def test_fails_on_the_placeholder(self) -> None:
        text = self.fixture.read("CHANGELOG.md").replace(
            "Vulcan 1.4.3 fixes things.", prepare.PLACEHOLDER
        )
        self.fixture.write("CHANGELOG.md", text)
        problems = prepare.release_problems(self.root, "v1.4.3")
        self.assertEqual(len(problems), 1)
        self.assertIn("TODO(release)", problems[0])

    def test_fails_without_the_pre_alpha_sentence(self) -> None:
        self.fixture.write("CHANGELOG.md", self.fixture.read("CHANGELOG.md").replace(PRE_ALPHA, ""))
        problems = prepare.release_problems(self.root, "v1.4.3")
        self.assertEqual(len(problems), 1)
        self.assertIn("pre-alpha", problems[0])

    def test_fails_on_a_pre_release_or_malformed_tag(self) -> None:
        for tag in ("v1.4.3-rc.1", "1.4.3", "v1.4", "v01.4.3"):
            with self.subTest(tag=tag):
                problems = prepare.release_problems(self.root, tag)
                self.assertEqual(len(problems), 1)
                self.assertIn("not a stable release tag", problems[0])

    def test_fails_on_a_tag_for_another_version(self) -> None:
        problems = prepare.release_problems(self.root, "v1.4.4")
        self.assertTrue(any("the workspace is 1.4.3" in problem for problem in problems))

    def test_check_needs_a_tag(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            prepare.main(["--check", "--repo", str(self.root)])


class RepositoryConsistencyTest(unittest.TestCase):
    def test_repository_is_consistent(self) -> None:
        problems = prepare.consistency_problems(REPO_ROOT)
        self.assertEqual(problems, [], textwrap.indent("\n".join(problems), "  "))

    def test_repository_declares_internal_dependencies(self) -> None:
        deps = prepare.internal_deps(REPO_ROOT)
        self.assertGreater(len(deps), 0)
        self.assertFalse(any(dep.manifest.parts[0] == "fuzz" for dep in deps))
        # Every declared entry is one the bump can rewrite.
        rewritable = 0
        for manifest in sorted({dep.manifest for dep in deps}):
            _, edited = prepare.rewrite_manifest_deps(
                (REPO_ROOT / manifest).read_text(encoding="utf-8"), "99.0.0"
            )
            rewritable += edited
        self.assertEqual(rewritable, len(deps))


    def test_release_workflow_gates_on_the_release_check(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        gate = workflow[workflow.index("  gate:") : workflow.index("  assets:")]
        step = gate[gate.index("- name: Check release consistency") :]
        step = step[: step.index("- name:", 1)]
        self.assertIn("if: github.ref_type == 'tag'", step)
        self.assertIn(
            'python scripts/release/prepare_stable.py --check --tag "$GITHUB_REF_NAME"', step
        )
        self.assertLess(
            gate.index("- name: Validate release version"),
            gate.index("- name: Check release consistency"),
        )
        self.assertLess(
            gate.index("- name: Check release consistency"),
            gate.index("- name: Install pinned Rust"),
        )


if __name__ == "__main__":
    unittest.main()
