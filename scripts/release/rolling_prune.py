#!/usr/bin/env python3
"""Verify a rolling-release upload and prune superseded rolling assets.

The rolling build uploads its new artifacts beside the previous build and then
prunes. Until the signing workflow publishes the new canonical descriptor (and
GitHub's download path stops serving the old one), clients still receive the
previous signed descriptor, so the archives it references must survive this
prune. The following build removes them.

`verify` checks that every artifact of this build is on the release with its
local size. `prune` repeats that check, reads the published descriptor, deletes
the assets neither generation needs, and finally checks that the release holds
exactly the expected asset set. Every GitHub read is paginated and retried, and
nothing is deleted unless the whole asset list and the published descriptor
were read.
"""

from __future__ import annotations

import argparse
import base64
import json
import pathlib
import subprocess
import sys
import tempfile
import time
import urllib.parse
from typing import Callable

import update_channel

PAGE_SIZE = 100
ATTEMPTS = 4


class GhError(Exception):
    """A failed `gh` invocation; `not_found` marks an HTTP 404."""

    def __init__(self, message: str, *, not_found: bool = False) -> None:
        super().__init__(message)
        self.not_found = not_found


def run_gh(arguments: list[str]) -> bytes:
    result = subprocess.run(["gh", *arguments], capture_output=True, check=False)
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", "replace").strip() or "no diagnostic output"
        raise GhError(f"gh {arguments[0]} failed: {detail}", not_found="HTTP 404" in detail)
    return result.stdout


class ReleaseAssets:
    """The GitHub calls the prune makes, each retried with backoff."""

    def __init__(
        self,
        repo: str,
        tag: str,
        *,
        runner: Callable[[list[str]], bytes] = run_gh,
        attempts: int = ATTEMPTS,
        delay: float = 2.0,
        sleep: Callable[[float], None] = time.sleep,
    ) -> None:
        self.repo = repo
        self.tag = tag
        self.runner = runner
        self.attempts = attempts
        self.delay = delay
        self.sleep = sleep

    def _retry(self, what: str, call: Callable[[], object]) -> object:
        for attempt in range(1, self.attempts + 1):
            try:
                return call()
            except (GhError, ValueError) as error:
                if isinstance(error, GhError) and error.not_found:
                    raise
                if attempt == self.attempts:
                    raise ValueError(f"{what}: {error} (after {attempt} attempts)") from error
                print(f"{what}: {error}; retrying", file=sys.stderr)
                self.sleep(self.delay * 2 ** (attempt - 1))
        raise AssertionError("unreachable")

    def _json(self, path: str) -> object:
        def call() -> object:
            output = self.runner(["api", path])
            try:
                return json.loads(output)
            except json.JSONDecodeError as error:
                raise ValueError(f"GitHub returned invalid JSON for {path}: {error}") from error

        return self._retry(f"reading {path}", call)

    def list(self) -> list[dict]:
        """Return every asset of the release, reading all pages."""
        release = self._json(f"/repos/{self.repo}/releases/tags/{self.tag}")
        if not isinstance(release, dict) or not isinstance(release.get("id"), int):
            raise ValueError(f"GitHub returned malformed release data for {self.tag}")
        assets: list[dict] = []
        page = 1
        while True:
            batch = self._json(
                f"/repos/{self.repo}/releases/{release['id']}/assets"
                f"?per_page={PAGE_SIZE}&page={page}"
            )
            if not isinstance(batch, list):
                raise ValueError("GitHub returned a malformed release asset page")
            for asset in batch:
                if not (
                    isinstance(asset, dict)
                    and isinstance(asset.get("id"), int)
                    and isinstance(asset.get("name"), str)
                    and isinstance(asset.get("size"), int)
                ):
                    raise ValueError("GitHub returned a malformed release asset")
            assets.extend(batch)
            if len(batch) < PAGE_SIZE:
                break
            page += 1
        if len({asset["id"] for asset in assets}) != len(assets):
            raise ValueError("the release asset pages overlap; the list changed while read")
        names = [logical_name(asset) for asset in assets]
        duplicates = sorted({name for name in names if names.count(name) > 1})
        if duplicates:
            raise ValueError(f"the release carries duplicate assets: {', '.join(duplicates)}")
        return assets

    def download(self, asset_id: int, destination: pathlib.Path) -> None:
        def call() -> None:
            destination.write_bytes(
                self.runner(
                    [
                        "api",
                        "-H",
                        "Accept: application/octet-stream",
                        f"/repos/{self.repo}/releases/assets/{asset_id}",
                    ]
                )
            )

        self._retry(f"downloading asset {asset_id}", call)

    def delete(self, asset_id: int) -> None:
        def call() -> None:
            self.runner(
                ["api", "--method", "DELETE", f"/repos/{self.repo}/releases/assets/{asset_id}"]
            )

        try:
            self._retry(f"deleting asset {asset_id}", call)
        except GhError as error:
            # An earlier attempt whose response got lost may have deleted it.
            if not error.not_found:
                raise


def logical_name(asset: dict) -> str:
    # GitHub sanitizes some uploaded names (notably Debian's `~`) while
    # softprops restores the original filename as the asset label.
    return asset.get("label") or asset["name"]


def referenced_archives(descriptor: pathlib.Path | None, base_url: str) -> set[str]:
    """Return archive asset names the currently published descriptor points at."""
    if descriptor is None or not descriptor.is_file():
        return set()
    try:
        envelope = json.loads(descriptor.read_text(encoding="utf-8"))
        payload = json.loads(base64.b64decode(envelope["payload"], validate=True))
        artifacts = payload["artifacts"]
    except (OSError, KeyError, TypeError, ValueError) as error:
        raise ValueError(f"published update descriptor is unreadable: {error}") from error
    prefix = base_url.rstrip("/") + "/"
    names = set()
    for artifact in artifacts:
        url = artifact.get("url") if isinstance(artifact, dict) else None
        if not isinstance(url, str) or not url.startswith(prefix):
            raise ValueError("published update descriptor references a foreign archive URL")
        name = urllib.parse.unquote(url[len(prefix) :])
        if not name or pathlib.PurePosixPath(name).name != name:
            raise ValueError("published update descriptor references an invalid archive name")
        names.add(name)
    return names


def superseded_assets(
    assets: list[dict],
    current: set[str],
    retained: set[str],
) -> list[tuple[int, str]]:
    """Return (asset id, name) pairs that belong to neither build generation."""
    keep = current | retained | {update_channel.CANONICAL_DESCRIPTOR}
    doomed = []
    for asset in assets:
        name = asset["name"]
        label = asset.get("label") or ""
        if name not in keep and label not in keep:
            doomed.append((asset["id"], name))
    return doomed


def local_artifacts(directory: pathlib.Path) -> dict[str, int]:
    """Return the size of every artifact this build uploaded, by file name."""
    artifacts = {path.name: path.stat().st_size for path in directory.iterdir() if path.is_file()}
    if not artifacts:
        raise ValueError(f"{directory} holds no artifacts")
    return artifacts


def upload_problems(assets: list[dict], artifacts: dict[str, int]) -> list[str]:
    """Return why the release does not hold every local artifact intact."""
    published = {logical_name(asset): asset for asset in assets}
    problems = []
    for name, size in sorted(artifacts.items()):
        asset = published.get(name)
        if asset is None:
            problems.append(f"missing {name}")
        elif asset.get("state", "uploaded") != "uploaded":
            problems.append(f"{name} is in state {asset['state']!r}, not uploaded")
        elif asset["size"] != size:
            problems.append(f"{name} has {asset['size']} bytes on the release, {size} locally")
    return problems


def unexpected_assets(assets: list[dict], expected: set[str]) -> list[str]:
    return sorted(
        asset["name"]
        for asset in assets
        if asset["name"] not in expected and (asset.get("label") or "") not in expected
    )


def require_upload(assets: list[dict], artifacts: dict[str, int]) -> None:
    problems = upload_problems(assets, artifacts)
    if problems:
        raise ValueError(
            "the rolling release does not hold this build's artifacts ("
            + "; ".join(problems)
            + "); rerun the failed jobs of this Rolling main release run"
        )


def verify(api: ReleaseAssets, artifacts: dict[str, int]) -> None:
    require_upload(api.list(), artifacts)


def prune(
    api: ReleaseAssets,
    artifacts: dict[str, int],
    base_url: str,
    scratch: pathlib.Path,
) -> list[tuple[int, str]]:
    """Delete superseded assets and check the result; return what was deleted."""
    assets = api.list()
    require_upload(assets, artifacts)
    # Keep the currently signed descriptor and the archives it references:
    # clients keep receiving it until the signing workflow publishes the new
    # one and GitHub's download path catches up. If it exists but cannot be
    # read, stop: pruning without it could delete what clients download.
    descriptor = next(
        (asset for asset in assets if logical_name(asset) == update_channel.CANONICAL_DESCRIPTOR),
        None,
    )
    retained: set[str] = set()
    if descriptor is not None:
        path = scratch / update_channel.CANONICAL_DESCRIPTOR
        api.download(descriptor["id"], path)
        retained = referenced_archives(path, base_url)
    doomed = superseded_assets(assets, set(artifacts), retained)
    for asset_id, name in doomed:
        print(f"Deleting superseded asset {name}", file=sys.stderr)
        api.delete(asset_id)

    remaining = api.list()
    require_upload(remaining, artifacts)
    expected = set(artifacts) | retained | {update_channel.CANONICAL_DESCRIPTOR}
    extra = unexpected_assets(remaining, expected)
    if extra:
        raise ValueError(
            "the rolling release still carries unexpected assets after pruning: "
            + ", ".join(extra)
        )
    return doomed


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=["verify", "prune"])
    parser.add_argument("--repo", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--artifacts", required=True, type=pathlib.Path)
    parser.add_argument("--base-url")
    arguments = parser.parse_args()
    if arguments.command == "prune" and not arguments.base_url:
        parser.error("prune needs --base-url")
    api = ReleaseAssets(arguments.repo, arguments.tag)
    try:
        artifacts = local_artifacts(arguments.artifacts)
        if arguments.command == "verify":
            verify(api, artifacts)
            print(f"The release holds all {len(artifacts)} artifacts of this build.")
        else:
            with tempfile.TemporaryDirectory(prefix="vulcan-rolling-prune-") as scratch:
                doomed = prune(api, artifacts, arguments.base_url, pathlib.Path(scratch))
            print(f"Pruned {len(doomed)} superseded assets; the release holds the expected set.")
    except (OSError, GhError, ValueError) as error:
        parser.exit(1, f"error: {error}\n")


if __name__ == "__main__":
    main()
