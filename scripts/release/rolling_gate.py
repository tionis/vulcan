#!/usr/bin/env python3
"""Choose the commit the scheduled rolling `main` release publishes.

`main` is busy, so push CI on its newest commit is usually still running when
the schedule fires. Instead of refusing, the gate walks back along first-parent
`main` (to a bounded depth) to the newest commit whose push CI concluded
`success`. It never selects a commit whose CI failed, is still running, or is
missing (pushes of several commits only run CI on the newest one), and it stops
at the commit the current signed or staged descriptor already names: nothing
older than the published build is ever selected. When nothing newer is
publishable the gate reports a skip, not a failure.

The decision is also written as JSON for the signing workflow, which signs the
selected commit rather than the head of the rolling run.
"""

from __future__ import annotations

import argparse
import base64
import datetime
import json
import pathlib
import re
import subprocess
import tempfile
import tomllib
from typing import NamedTuple

import update_channel


DEFAULT_DEPTH = 50
# Enough CI runs to cover the walk: each push to `main` runs CI once.
CI_RUN_LIMIT = 200
FULL_COMMIT = re.compile(r"^[0-9a-f]{40}$")


class CiRun(NamedTuple):
    status: str
    conclusion: str


class Decision(NamedTuple):
    publish: bool
    source_commit: str | None
    reason: str
    # (commit, what the gate found) for every commit it looked at, newest first.
    examined: list[tuple[str, str]]


def run(arguments: list[str]) -> str:
    return subprocess.run(arguments, check=True, capture_output=True, text=True).stdout


def latest_push_ci_runs(runs: object) -> dict[str, CiRun]:
    """Map each commit to its newest push CI run on `main`."""
    if not isinstance(runs, list):
        raise ValueError("CI workflow query returned malformed data")
    latest: dict[str, CiRun] = {}
    # `gh run list` returns the newest runs first.
    for entry in runs:
        if not isinstance(entry, dict):
            raise ValueError("CI workflow query returned malformed data")
        if entry.get("event") != "push" or entry.get("headBranch") != "main":
            continue
        commit = entry.get("headSha")
        if not isinstance(commit, str) or commit in latest:
            continue
        latest[commit] = CiRun(str(entry.get("status") or ""), str(entry.get("conclusion") or ""))
    return latest


def decide(
    commits: list[str],
    ci_runs: dict[str, CiRun],
    published: dict[str, str],
    *,
    force: bool = False,
) -> Decision:
    """Pick the newest publishable commit of `commits` (first-parent, newest first).

    `published` maps a commit already named by a rolling descriptor to that
    descriptor's name. `force` republishes such a commit when it is still the
    newest one with successful CI.
    """
    examined: list[tuple[str, str]] = []
    for commit in commits:
        run_record = ci_runs.get(commit)
        descriptor = published.get(commit)
        succeeded = (
            run_record is not None
            and run_record.status == "completed"
            and run_record.conclusion == "success"
        )
        if descriptor is not None and not (force and succeeded):
            # Never walk past the published build: everything older is older.
            examined.append((commit, f"already published ({descriptor})"))
            return Decision(
                False,
                None,
                f"{descriptor} already names {commit} and no newer main commit has"
                " successful push CI",
                examined,
            )
        if run_record is None:
            examined.append((commit, "no push CI run"))
            continue
        if run_record.status != "completed":
            examined.append((commit, f"push CI {run_record.status or 'pending'}"))
            continue
        if run_record.conclusion != "success":
            examined.append((commit, f"push CI {run_record.conclusion or 'unknown'}"))
            continue
        examined.append((commit, "push CI success"))
        reason = f"{commit} is the newest main commit with successful push CI"
        if descriptor is not None:
            reason += f"; republished over {descriptor} on request"
        return Decision(True, commit, reason, examined)
    return Decision(
        False,
        None,
        f"none of the newest {len(commits)} first-parent main commits has successful push CI",
        examined,
    )


def rolling_version(cargo_toml: str, run_number: str, commit: str, today: datetime.date) -> str:
    workspace = tomllib.loads(cargo_toml)
    major, minor, patch = map(int, workspace["workspace"]["package"]["version"].split("."))
    return f"{major}.{minor}.{patch + 1}-dev.{today.strftime('%Y%m%d')}.{run_number}.g{commit[:8]}"


def descriptor_commit(path: pathlib.Path) -> str | None:
    envelope = json.loads(path.read_text(encoding="utf-8"))
    payload = json.loads(base64.b64decode(envelope["payload"]))
    commit = payload.get("source_commit")
    return commit if isinstance(commit, str) else None


def published_commits(repo: str, tag: str) -> dict[str, str]:
    """Commits the signed and the staged rolling descriptors name.

    The signed descriptor names the build clients receive; a staged unsigned one
    names a build still awaiting the signing workflow, which a rebuild cannot
    repair (dispatch the signer instead).
    """
    published: dict[str, str] = {}
    with tempfile.TemporaryDirectory(prefix="vulcan-rolling-gate-") as temporary:
        for descriptor in (update_channel.CANONICAL_DESCRIPTOR, update_channel.STAGED_DESCRIPTOR):
            try:
                run(
                    [
                        "gh", "release", "download", tag, "--repo", repo,
                        "--pattern", descriptor, "--dir", temporary,
                    ]
                )
            except subprocess.CalledProcessError:
                continue
            commit = descriptor_commit(pathlib.Path(temporary, descriptor))
            if commit is not None:
                published.setdefault(commit, descriptor)
    return published


def summary_markdown(decision: Decision, *, dry_run: bool) -> str:
    if decision.publish:
        verdict = "would publish" if dry_run else "publishes"
        headline = f"Rolling main release {verdict} `{decision.source_commit}`."
    else:
        headline = "Rolling main release skipped: nothing newer is publishable."
    lines = [headline, "", decision.reason + ".", "", "| Commit | Gate |", "| --- | --- |"]
    lines += [f"| `{commit[:12]}` | {found} |" for commit, found in decision.examined]
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", default="tionis/vulcan")
    parser.add_argument("--tag", default="rolling-main")
    parser.add_argument("--depth", type=int, default=DEFAULT_DEPTH)
    parser.add_argument("--run-number", required=True)
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--github-output", type=pathlib.Path)
    parser.add_argument("--summary", type=pathlib.Path)
    parser.add_argument("--decision", type=pathlib.Path, required=True)
    arguments = parser.parse_args()

    commits = run(
        ["git", "rev-list", "--first-parent", f"--max-count={arguments.depth}", "HEAD"]
    ).split()
    runs = json.loads(
        run(
            [
                "gh", "run", "list", "--repo", arguments.repo, "--workflow", "CI",
                "--branch", "main", "--event", "push", "--limit", str(CI_RUN_LIMIT),
                "--json", "conclusion,event,headBranch,headSha,status",
            ]
        )
    )
    decision = decide(
        commits,
        latest_push_ci_runs(runs),
        published_commits(arguments.repo, arguments.tag),
        force=arguments.force,
    )

    outputs = {"publish": "true" if decision.publish and not arguments.dry_run else "false"}
    if decision.publish:
        commit = decision.source_commit
        assert commit is not None and FULL_COMMIT.match(commit)
        now = datetime.datetime.now(datetime.timezone.utc)
        outputs["source_commit"] = commit
        outputs["version"] = rolling_version(
            run(["git", "show", f"{commit}:Cargo.toml"]), arguments.run_number, commit, now.date()
        )
        outputs["published_at"] = now.strftime("%Y-%m-%dT%H:%M:%SZ")

    arguments.decision.write_text(
        json.dumps(
            {
                "publish": outputs["publish"] == "true",
                "source_commit": outputs.get("source_commit"),
                "reason": decision.reason,
            },
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
    if arguments.github_output is not None:
        with arguments.github_output.open("a", encoding="utf-8") as handle:
            handle.writelines(f"{key}={value}\n" for key, value in outputs.items())
    summary = summary_markdown(decision, dry_run=arguments.dry_run)
    if arguments.summary is not None:
        with arguments.summary.open("a", encoding="utf-8") as handle:
            handle.write(summary)
    print(summary, end="")


if __name__ == "__main__":
    main()
