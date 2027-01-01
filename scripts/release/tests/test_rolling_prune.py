from __future__ import annotations

import base64
import contextlib
import importlib.util
import io
import json
import pathlib
import sys
import tempfile
import unittest


SCRIPT_ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPT_ROOT))

spec = importlib.util.spec_from_file_location("rolling_prune", SCRIPT_ROOT / "rolling_prune.py")
prune = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(prune)

REPO = "tionis/vulcan"
BASE_URL = "https://github.com/tionis/vulcan/releases/download/rolling-main"
SIGNED = "vulcan-update-channel.json"
OLD = "vulcan-0.1.0-dev.1-x86_64-unknown-linux-gnu.tar.gz"
OLDER = "vulcan-0.1.0-dev.0-x86_64-unknown-linux-gnu.tar.gz"
NEW = "vulcan-0.1.0-dev.2-x86_64-unknown-linux-gnu.tar.gz"
NEW_ARM = "vulcan-0.1.0-dev.2-aarch64-unknown-linux-gnu.tar.gz"
NEW_DEB = "vulcan_0.1.0~dev.2_amd64.deb"


def descriptor(*names: str) -> bytes:
    payload = {"artifacts": [{"url": f"{BASE_URL}/{name}"} for name in names]}
    return json.dumps(
        {"payload": base64.b64encode(json.dumps(payload).encode()).decode()}
    ).encode()


class FakeGitHub:
    """A release behind `gh api`, with scripted failures per request path."""

    def __init__(self, assets: list[tuple[str, int]], contents: dict[str, bytes] | None = None):
        self.assets = []
        for index, (name, size) in enumerate(assets, start=1):
            asset = {"id": index, "name": name, "label": "", "size": size, "state": "uploaded"}
            # GitHub renames `~`, softprops keeps the original as the label.
            if "~" in name:
                asset["name"] = name.replace("~", ".")
                asset["label"] = name
            self.assets.append(asset)
        self.contents = contents or {}
        self.failures: dict[str, list[Exception | bytes]] = {}
        self.calls: list[list[str]] = []
        self.deleted: list[int] = []

    def fail(self, fragment: str, *outcomes: Exception | bytes) -> None:
        self.failures[fragment] = list(outcomes)

    def __call__(self, arguments: list[str]) -> bytes:
        self.calls.append(arguments)
        path = arguments[-1]
        for fragment, outcomes in self.failures.items():
            if fragment in path and outcomes:
                outcome = outcomes.pop(0)
                if isinstance(outcome, Exception):
                    raise outcome
                return outcome
        if "--method" in arguments:
            asset_id = int(path.rsplit("/", 1)[1])
            before = len(self.assets)
            self.assets = [asset for asset in self.assets if asset["id"] != asset_id]
            if len(self.assets) == before:
                raise prune.GhError("HTTP 404: Not Found", not_found=True)
            self.deleted.append(asset_id)
            return b""
        if path.endswith("/releases/tags/rolling-main"):
            return json.dumps({"id": 7, "tag_name": "rolling-main"}).encode()
        if "/releases/7/assets?" in path:
            query = dict(part.split("=") for part in path.split("?", 1)[1].split("&"))
            size, page = int(query["per_page"]), int(query["page"])
            return json.dumps(self.assets[(page - 1) * size : page * size]).encode()
        if "/releases/assets/" in path:
            asset_id = int(path.rsplit("/", 1)[1])
            name = next(asset["name"] for asset in self.assets if asset["id"] == asset_id)
            return self.contents[name]
        raise AssertionError(f"unexpected gh call {arguments}")

    def names(self) -> set[str]:
        return {asset["label"] or asset["name"] for asset in self.assets}


class RollingPruneTest(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name)
        self.addCleanup(self.temporary.cleanup)
        self.artifacts = self.root / "artifacts"
        self.artifacts.mkdir()
        self.scratch = self.root / "scratch"
        self.scratch.mkdir()
        for name, size in [(NEW, 3), (NEW_ARM, 4), (NEW_DEB, 5)]:
            (self.artifacts / name).write_bytes(b"x" * size)
        self.sleeps: list[float] = []
        self.log = io.StringIO()
        self.enterContext(contextlib.redirect_stderr(self.log))

    def api(self, github: FakeGitHub) -> prune.ReleaseAssets:
        return prune.ReleaseAssets(REPO, "rolling-main", runner=github, sleep=self.sleeps.append)

    def local(self) -> dict[str, int]:
        return prune.local_artifacts(self.artifacts)

    def current(self) -> list[tuple[str, int]]:
        return [(NEW, 3), (NEW_ARM, 4), (NEW_DEB, 5)]

    def test_prune_keeps_the_signed_generation_and_checks_the_exact_set(self) -> None:
        github = FakeGitHub(
            [(SIGNED, 10), (OLD, 2), (OLDER, 2), *self.current()],
            {SIGNED: descriptor(OLD)},
        )
        doomed = prune.prune(self.api(github), self.local(), BASE_URL, self.scratch)
        self.assertEqual([name for _, name in doomed], [OLDER])
        self.assertEqual(github.names(), {SIGNED, OLD, NEW, NEW_ARM, NEW_DEB})

    def test_list_reads_every_page(self) -> None:
        extra = [(f"old-{index}.tar.gz", 1) for index in range(prune.PAGE_SIZE + 20)]
        github = FakeGitHub([*extra, *self.current()])
        assets = self.api(github).list()
        self.assertEqual(len(assets), prune.PAGE_SIZE + 23)
        doomed = prune.prune(self.api(github), self.local(), BASE_URL, self.scratch)
        self.assertEqual(len(doomed), prune.PAGE_SIZE + 20)
        self.assertEqual(github.names(), {NEW, NEW_ARM, NEW_DEB})

    def test_truncated_json_is_retried(self) -> None:
        github = FakeGitHub([(OLD, 2), *self.current()])
        github.fail("/assets?", b'[{"id": 1, "na', prune.GhError("HTTP 502: Bad Gateway"))
        prune.prune(self.api(github), self.local(), BASE_URL, self.scratch)
        self.assertEqual(github.names(), {NEW, NEW_ARM, NEW_DEB})
        self.assertEqual(self.sleeps, [2.0, 4.0])

    def test_an_unreadable_asset_list_deletes_nothing(self) -> None:
        github = FakeGitHub([(OLD, 2), *self.current()])
        github.fail("/assets?", *([b"[{"] * prune.ATTEMPTS))
        with self.assertRaisesRegex(ValueError, "invalid JSON.*after 4 attempts"):
            prune.prune(self.api(github), self.local(), BASE_URL, self.scratch)
        self.assertEqual(github.deleted, [])
        self.assertFalse(any("--method" in call for call in github.calls))

    def test_an_unreadable_signed_descriptor_deletes_nothing(self) -> None:
        github = FakeGitHub([(SIGNED, 10), (OLD, 2), *self.current()], {SIGNED: descriptor(OLD)})
        github.fail("/releases/assets/1", *([prune.GhError("HTTP 500")] * prune.ATTEMPTS))
        with self.assertRaisesRegex(ValueError, "downloading asset 1"):
            prune.prune(self.api(github), self.local(), BASE_URL, self.scratch)
        self.assertEqual(github.deleted, [])

    def test_a_missing_upload_fails_before_deleting(self) -> None:
        github = FakeGitHub([(OLD, 2), (NEW, 3), (NEW_DEB, 5)])
        with self.assertRaisesRegex(ValueError, f"missing {NEW_ARM}.*rerun the failed jobs"):
            prune.verify(self.api(github), self.local())
        with self.assertRaisesRegex(ValueError, f"missing {NEW_ARM}"):
            prune.prune(self.api(github), self.local(), BASE_URL, self.scratch)
        self.assertEqual(github.deleted, [])

    def test_a_truncated_or_unfinished_upload_fails_verification(self) -> None:
        github = FakeGitHub([(NEW, 2), (NEW_ARM, 4), (NEW_DEB, 5)])
        github.assets[1]["state"] = "starter"
        with self.assertRaises(ValueError) as raised:
            prune.verify(self.api(github), self.local())
        self.assertIn(f"{NEW} has 2 bytes on the release, 3 locally", str(raised.exception))
        self.assertIn(f"{NEW_ARM} is in state 'starter'", str(raised.exception))

    def test_verify_accepts_the_complete_upload_beside_the_old_build(self) -> None:
        github = FakeGitHub([(SIGNED, 10), (OLD, 2), *self.current()])
        prune.verify(self.api(github), self.local())
        self.assertEqual(github.deleted, [])

    def test_a_lost_delete_response_counts_as_deleted(self) -> None:
        github = FakeGitHub([(OLD, 2), *self.current()])
        original = github.__call__

        def flaky(arguments: list[str]) -> bytes:
            if "--method" in arguments and not github.deleted:
                original(arguments)
                raise prune.GhError("unexpected end of JSON input")
            return original(arguments)

        api = prune.ReleaseAssets(REPO, "rolling-main", runner=flaky, sleep=self.sleeps.append)
        prune.prune(api, self.local(), BASE_URL, self.scratch)
        self.assertEqual(github.names(), {NEW, NEW_ARM, NEW_DEB})

    def test_assets_left_after_pruning_fail_loudly(self) -> None:
        github = FakeGitHub([(OLD, 2), *self.current()])
        original = github.__call__

        def ignores_deletes(arguments: list[str]) -> bytes:
            return b"" if "--method" in arguments else original(arguments)

        api = prune.ReleaseAssets(REPO, "rolling-main", runner=ignores_deletes)
        with self.assertRaisesRegex(ValueError, f"unexpected assets after pruning: {OLD}"):
            prune.prune(api, self.local(), BASE_URL, self.scratch)

    def test_duplicate_logical_names_are_rejected(self) -> None:
        github = FakeGitHub([*self.current()])
        github.assets.append(
            {"id": 9, "name": "copy", "label": NEW, "size": 3, "state": "uploaded"}
        )
        with self.assertRaisesRegex(ValueError, "duplicate assets"):
            self.api(github).list()

    def test_a_missing_release_is_not_retried(self) -> None:
        github = FakeGitHub([])
        github.fail("/releases/tags/", prune.GhError("HTTP 404", not_found=True))
        with self.assertRaises(prune.GhError):
            self.api(github).list()
        self.assertEqual(self.sleeps, [])


if __name__ == "__main__":
    unittest.main()
