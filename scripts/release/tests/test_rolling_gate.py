from __future__ import annotations

import base64
import datetime
import importlib.util
import json
import os
import pathlib
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest


SCRIPT_ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPT_ROOT))

spec = importlib.util.spec_from_file_location("rolling_gate", SCRIPT_ROOT / "rolling_gate.py")
gate = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(gate)

SUCCESS = gate.CiRun("completed", "success")
RUNNING = gate.CiRun("in_progress", "")
FAILED = gate.CiRun("completed", "failure")
SIGNED = "vulcan-update-channel.json"
STAGED = "vulcan-update-channel.unsigned.json"


def commit(letter: str) -> str:
    return letter * 40


class RollingGateDecisionTest(unittest.TestCase):
    def test_publishes_head_when_its_ci_succeeded(self) -> None:
        decision = gate.decide(
            [commit("a"), commit("b")],
            {commit("a"): SUCCESS, commit("b"): SUCCESS},
            {commit("b"): SIGNED},
        )
        self.assertTrue(decision.publish)
        self.assertEqual(decision.source_commit, commit("a"))

    def test_walks_past_running_failed_and_missing_ci(self) -> None:
        decision = gate.decide(
            [commit("a"), commit("b"), commit("c"), commit("d"), commit("e")],
            {
                commit("a"): RUNNING,
                commit("b"): FAILED,
                commit("d"): SUCCESS,
                commit("e"): SUCCESS,
            },
            {commit("e"): SIGNED},
        )
        self.assertTrue(decision.publish)
        self.assertEqual(decision.source_commit, commit("d"))
        self.assertEqual(
            decision.examined,
            [
                (commit("a"), "push CI in_progress"),
                (commit("b"), "push CI failure"),
                (commit("c"), "no push CI run"),
                (commit("d"), "push CI success"),
            ],
        )

    def test_skips_when_the_newest_green_commit_is_already_published(self) -> None:
        for descriptor in (SIGNED, STAGED):
            decision = gate.decide(
                [commit("a"), commit("b")],
                {commit("a"): RUNNING, commit("b"): SUCCESS},
                {commit("b"): descriptor},
            )
            self.assertFalse(decision.publish)
            self.assertIsNone(decision.source_commit)
            self.assertIn(f"{descriptor} already names {commit('b')}", decision.reason)

    def test_never_walks_past_the_published_build(self) -> None:
        decision = gate.decide(
            [commit("a"), commit("b"), commit("c")],
            {commit("a"): RUNNING, commit("b"): FAILED, commit("c"): SUCCESS},
            {commit("b"): STAGED},
        )
        self.assertFalse(decision.publish)
        self.assertEqual(decision.examined[-1], (commit("b"), f"already published ({STAGED})"))

    def test_skips_when_no_commit_in_reach_succeeded(self) -> None:
        decision = gate.decide(
            [commit("a"), commit("b")],
            {commit("a"): RUNNING, commit("b"): FAILED},
            {},
        )
        self.assertFalse(decision.publish)
        self.assertIn("none of the newest 2", decision.reason)

    def test_force_republishes_the_published_commit_only_when_it_is_green(self) -> None:
        decision = gate.decide(
            [commit("a"), commit("b")],
            {commit("a"): RUNNING, commit("b"): SUCCESS},
            {commit("b"): SIGNED},
            force=True,
        )
        self.assertTrue(decision.publish)
        self.assertEqual(decision.source_commit, commit("b"))

        decision = gate.decide(
            [commit("a"), commit("b"), commit("c")],
            {commit("b"): FAILED, commit("c"): SUCCESS},
            {commit("b"): SIGNED},
            force=True,
        )
        self.assertFalse(decision.publish)

    def test_uses_the_newest_push_run_on_main_per_commit(self) -> None:
        runs = [
            {"headSha": commit("a"), "event": "push", "headBranch": "main",
             "status": "completed", "conclusion": "failure"},
            {"headSha": commit("a"), "event": "push", "headBranch": "main",
             "status": "completed", "conclusion": "success"},
            {"headSha": commit("b"), "event": "pull_request", "headBranch": "main",
             "status": "completed", "conclusion": "success"},
            {"headSha": commit("c"), "event": "push", "headBranch": "task/x",
             "status": "completed", "conclusion": "success"},
        ]
        self.assertEqual(gate.latest_push_ci_runs(runs), {commit("a"): FAILED})
        with self.assertRaisesRegex(ValueError, "malformed"):
            gate.latest_push_ci_runs({"runs": []})

    def test_version_comes_from_the_selected_commit(self) -> None:
        version = gate.rolling_version(
            '[workspace.package]\nversion = "0.4.2"\n',
            "77",
            "0123abcd" + "0" * 32,
            datetime.date(2026, 12, 27),
        )
        self.assertEqual(version, "0.4.3-dev.20261227.77.g0123abcd")


FAKE_GH = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, pathlib, shutil, sys
    arguments = sys.argv[1:]
    fixtures = pathlib.Path(os.environ["FAKE_GH_FIXTURES"])
    if arguments[:2] == ["run", "list"]:
        print((fixtures / "runs.json").read_text())
    elif arguments[:2] == ["release", "download"]:
        name = arguments[arguments.index("--pattern") + 1]
        directory = arguments[arguments.index("--dir") + 1]
        if not (fixtures / name).exists():
            sys.exit("release asset not found")
        shutil.copy(fixtures / name, pathlib.Path(directory) / name)
    else:
        sys.exit(f"unexpected gh call: {arguments}")
    """
)


class RollingGateCommandTest(unittest.TestCase):
    """Runs the gate against a real Git history and a fake `gh`, publishing nothing."""

    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        root = pathlib.Path(self.temporary.name)
        self.repo = root / "repo"
        self.fixtures = root / "fixtures"
        bin_directory = root / "bin"
        for directory in (self.repo, self.fixtures, bin_directory):
            directory.mkdir()
        fake = bin_directory / "gh"
        fake.write_text(FAKE_GH, encoding="utf-8")
        fake.chmod(fake.stat().st_mode | stat.S_IEXEC)
        self.env = {
            **os.environ,
            "PATH": f"{bin_directory}{os.pathsep}{os.environ['PATH']}",
            "FAKE_GH_FIXTURES": str(self.fixtures),
            "GIT_AUTHOR_NAME": "Test",
            "GIT_AUTHOR_EMAIL": "test@example.invalid",
            "GIT_COMMITTER_NAME": "Test",
            "GIT_COMMITTER_EMAIL": "test@example.invalid",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        self.git("init", "-q", "-b", "main")
        self.commits = []
        for version in ("0.3.0", "0.4.0", "0.5.0"):
            (self.repo / "Cargo.toml").write_text(
                f'[workspace.package]\nversion = "{version}"\n', encoding="utf-8"
            )
            self.git("add", "Cargo.toml")
            self.git("commit", "-q", "-m", version)
            self.commits.insert(0, self.git("rev-parse", "HEAD").strip())

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def git(self, *arguments: str) -> str:
        return subprocess.run(
            ["git", *arguments], cwd=self.repo, env=self.env, check=True,
            capture_output=True, text=True,
        ).stdout

    def ci(self, runs: dict[str, str]) -> None:
        (self.fixtures / "runs.json").write_text(
            json.dumps(
                [
                    {"headSha": sha, "event": "push", "headBranch": "main",
                     "status": "completed" if state != "in_progress" else state,
                     "conclusion": "" if state == "in_progress" else state}
                    for sha, state in runs.items()
                ]
            ),
            encoding="utf-8",
        )

    def descriptor(self, name: str, source_commit: str) -> None:
        payload = base64.b64encode(json.dumps({"source_commit": source_commit}).encode()).decode()
        (self.fixtures / name).write_text(
            json.dumps({"payload": payload, "signatures": []}), encoding="utf-8"
        )

    def gate(self, *extra: str) -> tuple[dict[str, str], dict, str]:
        output = self.repo.parent / "output"
        summary = self.repo.parent / "summary"
        decision = self.repo.parent / "decision.json"
        for path in (output, summary):
            path.write_text("", encoding="utf-8")
        subprocess.run(
            [
                sys.executable, str(SCRIPT_ROOT / "rolling_gate.py"),
                "--run-number", "41",
                "--github-output", str(output),
                "--summary", str(summary),
                "--decision", str(decision),
                *extra,
            ],
            cwd=self.repo, env=self.env, check=True, capture_output=True, text=True,
        )
        outputs = dict(
            line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines()
        )
        return outputs, json.loads(decision.read_text(encoding="utf-8")), summary.read_text(
            encoding="utf-8"
        )

    def test_busy_main_publishes_the_newest_green_commit_with_its_own_version(self) -> None:
        head, middle, oldest = self.commits
        self.ci({head: "in_progress", middle: "success", oldest: "success"})
        self.descriptor(SIGNED, oldest)
        outputs, decision, summary = self.gate()
        self.assertEqual(outputs["publish"], "true")
        self.assertEqual(outputs["source_commit"], middle)
        self.assertRegex(outputs["version"], rf"^0\.4\.1-dev\.[0-9]{{8}}\.41\.g{middle[:8]}$")
        self.assertRegex(outputs["published_at"], r"^[0-9-]{10}T[0-9:]{8}Z$")
        self.assertEqual(decision, {
            "publish": True,
            "source_commit": middle,
            "reason": f"{middle} is the newest main commit with successful push CI",
        })
        self.assertIn(f"publishes `{middle}`", summary)
        self.assertIn(f"| `{head[:12]}` | push CI in_progress |", summary)

    def test_nothing_newer_ends_as_a_skip(self) -> None:
        head, middle, _ = self.commits
        self.ci({head: "failure", middle: "success"})
        self.descriptor(SIGNED, middle)
        outputs, decision, summary = self.gate()
        self.assertEqual(outputs, {"publish": "false"})
        self.assertFalse(decision["publish"])
        self.assertIsNone(decision["source_commit"])
        self.assertIn("skipped", summary)

    def test_a_staged_build_counts_as_published(self) -> None:
        head, middle, oldest = self.commits
        self.ci({head: "success", middle: "success", oldest: "success"})
        self.descriptor(SIGNED, oldest)
        self.descriptor(STAGED, head)
        outputs, _, _ = self.gate()
        self.assertEqual(outputs, {"publish": "false"})

    def test_dry_run_reports_the_choice_without_publishing(self) -> None:
        head = self.commits[0]
        self.ci({head: "success"})
        outputs, decision, summary = self.gate("--dry-run")
        self.assertEqual(outputs["publish"], "false")
        self.assertEqual(outputs["source_commit"], head)
        self.assertFalse(decision["publish"])
        self.assertIn(f"would publish `{head}`", summary)

    def test_depth_bounds_the_walk(self) -> None:
        head, middle, oldest = self.commits
        self.ci({head: "in_progress", middle: "failure", oldest: "success"})
        outputs, decision, _ = self.gate("--depth", "2")
        self.assertEqual(outputs, {"publish": "false"})
        self.assertIn("none of the newest 2", decision["reason"])


if __name__ == "__main__":
    unittest.main()
