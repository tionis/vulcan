#!/usr/bin/env python3
"""Approval-gated signer for one immutable Vulcan stable release.

One run validates the published release, shows a summary on the terminal, asks
once, signs once, publishes the signature, promotes the release to `latest`
and starts the stable apt repository and container image publication. The
JSON report goes to stdout; the summary and prompt use `/dev/tty`. There is no
unattended mode: without a terminal the signer refuses to sign.

`--ci` is the GitHub Actions mode (docs/design/ci-stable-signing.md): the
approval is a protected environment's deployment review instead of the
prompt. `--ci --validate-only` runs every check without a key and prints the
approval summary; `--ci --signing-key <pem> --approved-summary <json>` signs
only if the recomputed summary equals the approved one.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys
from typing import Callable, Mapping, NamedTuple, TextIO

from sign_rolling_release import (
    ED25519_ALGORITHM,
    SSHSIG_ALGORITHM,
    Approval,
    GitHub,
    Signer,
    ValidatedRelease,
    await_public_descriptor,
    release_summary,
    run,
    sign_published_release,
    signed_envelope,
    validate_signers,
)


class StableKey(NamedTuple):
    public_key: str
    # The first release whose clients trust the key.
    first_version: tuple[int, int, int]
    # `sshsig-ed25519` keys sign locally through ssh-agent (`ssh-keygen -Y sign`);
    # `ed25519` keys sign from a PEM file, only in CI.
    algorithm: str = SSHSIG_ALGORITHM


STABLE_KEY_RING = {
    # The operator's OpenPGP-card key. It replaced the file-held `stable-2026-09`
    # and was first trusted by v0.3.0.
    "stable-2026-10": StableKey("dk91fcu3uqtH5h0q/FWJ/qjlBb65wGojrngIuiusEU4=", (0, 3, 0)),
    # The offline standby key, first trusted by the first release after 0.7.0
    # (commit 050e45d2).
    "stable-2026-12": StableKey("mvt0ADRpBCDMEs3vZzTFu1/4a4Tj3lFXiOWETH86DL0=", (0, 7, 1)),
    # The CI signing key, held only as a GitHub environment secret (recovery copy in the
    # operator's Bitwarden), first trusted by 0.7.1. See docs/design/ci-stable-signing.md.
    "stable-ci-2027-01": StableKey(
        "73gaNsVnwBgNpzB0YI1wNIK701lbtQU0U+RcfPvr39k=", (0, 7, 1), ED25519_ALGORITHM
    ),
}
STABLE_KEY_ID = "stable-2026-10"  # the default signer
STABLE_PUBLIC_KEY = STABLE_KEY_RING[STABLE_KEY_ID].public_key


def expected_stable_keys(key_ring: dict[str, StableKey]) -> dict[str, tuple[str, str]]:
    """Every key that may verify a stable descriptor, with its own algorithm."""
    return {key_id: (key.algorithm, key.public_key) for key_id, key in key_ring.items()}


# Verification (this signer's already-signed check, the apt and container publishers)
# accepts every stable key; local signing only uses the agent-held ones.
STABLE_KEYS = expected_stable_keys(STABLE_KEY_RING)
LOCAL_SIGNING_KEY_IDS = sorted(
    key_id for key_id, key in STABLE_KEY_RING.items() if key.algorithm == SSHSIG_ALGORITHM
)


def ci_signing_key_ids(key_ring: dict[str, StableKey]) -> list[str]:
    """The keys CI mode may sign with: those held as PEM files (`ed25519`)."""
    return sorted(key_id for key_id, key in key_ring.items() if key.algorithm == ED25519_ALGORITHM)


CI_SIGNING_KEY_IDS = ci_signing_key_ids(STABLE_KEY_RING)
DEFAULT_KEY_DIRECTORY = pathlib.Path("~/.config/vulcan/release-signing")
REPOSITORY = pathlib.Path(__file__).resolve().parents[2]
PUBLICATION_WORKFLOWS = ("apt-repository.yml", "container-image.yml")
STABLE_TAG = re.compile(r"v([0-9]+)\.([0-9]+)\.([0-9]+)")
RELEASE_WORKFLOW_PATH = ".github/workflows/release.yml"
# How far back CI mode walks `main`'s first-parent history for the release commit.
FIRST_PARENT_PAGES = 10


def parse_version(version: str) -> tuple[int, int, int]:
    match = re.fullmatch(r"([0-9]+)\.([0-9]+)\.([0-9]+)", version)
    if match is None:
        raise ValueError(f"not a stable version: {version}")
    return tuple(int(part) for part in match.groups())  # type: ignore[return-value]


def format_version(version: tuple[int, int, int]) -> str:
    return ".".join(map(str, version))


def check_key_trust(
    key_ids: list[str], version: str, key_ring: dict[str, StableKey] = STABLE_KEY_RING
) -> None:
    """Refuse unless clients updating to `version` trust at least one of `key_ids`.

    The descriptor of `version` is read by clients of older releases, so a key
    counts only if releases before `version` already trusted it: its
    `first_version` must be lower. Clients ignore signatures from keys they do
    not know, so a younger key may sign beside an older one but never alone.
    """
    release = parse_version(version)
    if any(key_id in key_ring and key_ring[key_id].first_version < release for key_id in key_ids):
        return
    younger = ", ".join(
        f"{key_id} (trusted from v{format_version(key_ring[key_id].first_version)})"
        for key_id in key_ids
        if key_id in key_ring
    )
    trusted = sorted(key_id for key_id, key in key_ring.items() if key.first_version < release)
    raise ValueError(
        f"clients updating to v{version} run older releases, which trust none of the signing keys "
        f"{younger or ', '.join(key_ids)}; sign together with a key they trust "
        f"({', '.join(trusted) or 'none known'})"
    )


def stable_signers(
    key_ids: list[str],
    ssh_signing_keys: list[pathlib.Path],
    key_directory: pathlib.Path = DEFAULT_KEY_DIRECTORY,
) -> list[Signer]:
    """Pair each key ID with its SSH public key file, by default
    `<key directory>/<key ID>.pub`; explicit files pair with key IDs in order."""
    if ssh_signing_keys and len(ssh_signing_keys) != len(key_ids):
        raise ValueError("give --ssh-signing-key once per --key-id, or not at all")
    signers = []
    for index, key_id in enumerate(key_ids):
        if ssh_signing_keys:
            path = ssh_signing_keys[index].expanduser().resolve()
        else:
            path = (key_directory / f"{key_id}.pub").expanduser()
            if not path.is_file():
                raise ValueError(
                    f"no public key for {key_id} at {path}; pass --ssh-signing-key"
                )
        signers.append(Signer(key_id, SSHSIG_ALGORITHM, path))
    return signers


class LocalTag(NamedTuple):
    object_id: str
    commit: str
    subject: str


def git(repository: pathlib.Path, *arguments: str) -> str:
    return run(["git", "-C", str(repository), *arguments]).strip()


def resolve_local_tag(repository: pathlib.Path, tag: str) -> LocalTag | None:
    """Read the local annotated tag; None if there is no such tag."""
    reference = f"refs/tags/{tag}"
    found = subprocess.run(
        ["git", "-C", str(repository), "rev-parse", "-q", "--verify", reference],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if found.returncode != 0:
        return None
    object_id = found.stdout.strip()
    if git(repository, "cat-file", "-t", object_id) != "tag":
        raise ValueError(f"local tag {tag} is lightweight; stable tags are annotated")
    commit = git(repository, "rev-parse", f"{object_id}^{{commit}}")
    subject = git(repository, "log", "-1", "--format=%s", commit)
    return LocalTag(object_id, commit, subject)


def check_local_tag(repository: pathlib.Path, local: LocalTag, tag: str, version: str) -> None:
    expected_subject = f"release: Vulcan {version}"
    if local.subject != expected_subject:
        raise ValueError(
            f"local tag {tag} names commit {local.commit} with subject {local.subject!r}, "
            f"not {expected_subject!r}"
        )
    try:
        history = git(repository, "rev-list", "--first-parent", "refs/remotes/origin/main")
    except ValueError as error:
        raise ValueError(f"cannot read the local origin/main history: {error}") from error
    if local.commit not in history.split():
        raise ValueError(
            f"local tag {tag} names commit {local.commit}, which is not on the first-parent "
            "history of origin/main"
        )


def check_remote_tag(github: GitHub, local: LocalTag, tag: str) -> None:
    remote = github.tag_ref(tag)
    if remote.get("type") != "tag" or remote.get("sha") != local.object_id:
        raise ValueError(
            f"GitHub's tag {tag} ({remote.get('type')} {remote.get('sha')}) is not the local "
            f"annotated tag object {local.object_id}"
        )


class Terminal:
    """The operator's terminal: the summary and the question go to `/dev/tty`,
    never to stdout, which carries only the JSON report."""

    def __init__(self, path: str = "/dev/tty") -> None:
        # One stream each way: Python refuses to open a terminal "r+" in text
        # mode, since a buffered read-write stream needs a seekable file.
        self.stream: TextIO | None = None
        self.input: TextIO | None = None
        try:
            self.stream = open(path, "w", encoding="utf-8")
            self.input = open(path, encoding="utf-8")
        except OSError:
            self.close()

    @property
    def available(self) -> bool:
        return self.stream is not None and self.input is not None

    def show(self, text: str) -> None:
        stream = self.stream or sys.stderr
        stream.write(text + "\n")
        stream.flush()

    def ask(self, question: str) -> str:
        if self.stream is None or self.input is None:
            raise ValueError("no terminal to ask on")
        self.stream.write(question)
        self.stream.flush()
        return self.input.readline().strip()

    def close(self) -> None:
        for stream in (self.stream, self.input):
            if stream is not None:
                stream.close()
        self.stream = None
        self.input = None


def summary_text(summary: dict, local: LocalTag | None) -> str:
    rows = [
        ("tag", summary["tag"]),
        ("tag object", local.object_id if local else "(no local tag; --expected-commit)"),
        ("commit", summary["source_commit"]),
        ("subject", local.subject if local else "(unknown)"),
        ("version", summary["version"]),
        ("archives", str(summary["archive_count"])),
        ("linux-x86_64 SHA256", summary["linux_x86_64_sha256"] or "(none)"),
        ("current latest", summary["latest_tag"] or "(none)"),
    ]
    width = max(len(label) for label, _ in rows)
    return "\n".join(f"  {label.ljust(width)}  {value}" for label, value in rows)


def start_package_publication(github: GitHub, repo: str) -> dict:
    """Dispatch the stable apt repository and container image workflows.

    The dispatch API returns no run ID, so the report says how to find the runs.
    A failure keeps the signature; the report says what to run instead.
    """
    failed = {}
    for workflow in PUBLICATION_WORKFLOWS:
        try:
            github.dispatch(workflow, ref="main", inputs={"channel": "stable"})
        except ValueError as error:
            failed[workflow] = str(error)
    publication: dict = {
        "status": "failed" if failed else "dispatched",
        "workflows": list(PUBLICATION_WORKFLOWS),
        "find_runs": [
            f"gh run list --repo {repo} --workflow {workflow} --event workflow_dispatch -L1"
            for workflow in PUBLICATION_WORKFLOWS
        ],
    }
    if failed:
        publication["errors"] = failed
        publication["run_instead"] = [
            f"gh workflow run {workflow} --repo {repo} --ref main -f channel=stable"
            for workflow in failed
        ]
        publication["note"] = (
            "the release is signed and stays signed; a fine-grained GH_TOKEN needs the "
            "Actions write permission to dispatch workflows"
        )
    return publication


def sign_stable_release(
    repo: str,
    tag: str,
    *,
    signers: list[Signer],
    expected_commit: str | None = None,
    dry_run: bool = False,
    publish_packages: bool = True,
    github: GitHub | None = None,
    terminal: Terminal | None = None,
    repository: pathlib.Path = REPOSITORY,
    key_ring: dict[str, StableKey] = STABLE_KEY_RING,
    sign: Callable[[bytes, list[Signer]], bytes] = signed_envelope,
    await_public: Callable[[str, bytes], float] = await_public_descriptor,
) -> dict:
    if not STABLE_TAG.fullmatch(tag):
        raise ValueError("stable release tag must be exactly v<major>.<minor>.<patch>")
    version = tag[1:]
    if expected_commit is not None and not re.fullmatch(r"[0-9a-f]{40}", expected_commit):
        raise ValueError("--expected-commit must be a full lowercase Git commit ID")
    unknown = [signer.key_id for signer in signers if signer.key_id not in key_ring]
    if unknown:
        raise ValueError(
            f"stable release signer does not accept key ID {', '.join(unknown)}; "
            f"expected one of {', '.join(sorted(key_ring))}"
        )
    ci_only = [
        signer.key_id for signer in signers if key_ring[signer.key_id].algorithm != SSHSIG_ALGORITHM
    ]
    if ci_only:
        raise ValueError(
            f"key ID {', '.join(ci_only)} signs only in CI; sign locally with one of "
            f"{', '.join(key_id for key_id, key in sorted(key_ring.items()) if key.algorithm == SSHSIG_ALGORITHM)}"
        )
    check_key_trust([signer.key_id for signer in signers], version, key_ring)
    expected_keys = expected_stable_keys(key_ring)
    # Checked again by the shared core; here so a wrong key file fails first.
    validate_signers(signers, expected_keys, "stable")
    terminal = terminal or Terminal()
    if not dry_run and not terminal.available:
        raise ValueError(
            "refusing to sign without a terminal: stable signing asks for approval on "
            "/dev/tty and has no unattended mode (use --dry-run to only validate)"
        )
    github = github or GitHub(repo)

    local = resolve_local_tag(repository, tag)
    if local is None and expected_commit is None:
        raise ValueError(
            f"no local tag {tag} in {repository}; sign from the clone that created the tag, "
            "or pass --expected-commit from a source independent of GitHub"
        )
    if local is not None:
        check_local_tag(repository, local, tag, version)
        if expected_commit is not None and expected_commit != local.commit:
            raise ValueError(
                f"--expected-commit {expected_commit} does not match local tag {tag} "
                f"({local.commit})"
            )
        check_remote_tag(github, local, tag)
    source_commit = expected_commit or local.commit  # type: ignore[union-attr]

    def confirm(summary: dict, dry_run: bool) -> bool:
        terminal.show(f"Stable release {tag}\n{summary_text(summary, local)}")
        if dry_run:
            terminal.show("NOT SIGNED — dry run")
            return False
        answer = terminal.ask(f"Sign and publish {tag}? [y/N] ")
        return answer.lower() in {"y", "yes"}

    approval = Approval(
        confirm=confirm,
        check_key_ids=lambda key_ids, version: check_key_trust(key_ids, version, key_ring),
        on_latest=(lambda: start_package_publication(github, repo)) if publish_packages else None,
    )
    report = sign_published_release(
        repo,
        signers,
        source_commit,
        dry_run,
        tag=tag,
        channel="stable",
        prerelease=False,
        release_kind="stable",
        expected_keys=expected_keys,
        required_runs=[("release.yml", "stable release", "push", tag)],
        fast_already_signed=False,
        tag_is_source=True,
        promote_latest=True,
        await_public=await_public,
        github=github,
        approval=approval,
        sign=sign,
    )
    report["tag_object"] = local.object_id if local else None
    report["subject"] = local.subject if local else None
    report["signed_by"] = signed_by(report, key_ring, "operator")
    if report.get("package_publication") is None:
        if dry_run:
            reason = "dry run"
        elif not publish_packages:
            reason = "--no-publish-packages"
        else:
            reason = f"{tag} is not the latest release"
        report["package_publication"] = {"status": "not_started", "reason": reason}
    return report


def signed_by(report: dict, key_ring: dict[str, StableKey], mode: str) -> str | None:
    """Who signed the descriptor: this run (`mode`), or for an existing signature
    `ci` (a PEM-held key) or `operator` (an agent-held key); None if unsigned."""
    if report["action"] == "signed":
        return mode
    if report["action"] != "already_signed":
        return None
    kinds = sorted(
        {
            "ci" if key_ring[key_id].algorithm == ED25519_ALGORITHM else "operator"
            for key_id in report.get("signature_key_ids", [])
            if key_id in key_ring
        }
    )
    return "+".join(kinds) or None


# CI mode -------------------------------------------------------------------


class RemoteTag(NamedTuple):
    object_id: str
    commit: str
    subject: str


def full_id(value: object) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def on_first_parent_history(
    github: GitHub, commit: str, branch: str = "main", max_pages: int = FIRST_PARENT_PAGES
) -> bool:
    """Whether `commit` is on `branch`'s first-parent history, walked through the
    API from the branch head over at most `max_pages` pages of 100 commits."""
    parents: dict[str, str | None] = {}
    pages = 0

    def load() -> list:
        nonlocal pages
        if pages >= max_pages:
            return []
        pages += 1
        entries = github.commits(branch, pages)
        for entry in entries:
            sha = entry.get("sha") if isinstance(entry, dict) else None
            listed = entry.get("parents") if isinstance(entry, dict) else None
            if not full_id(sha) or not isinstance(listed, list):
                raise ValueError(f"GitHub returned malformed commit history for {branch}")
            first = listed[0].get("sha") if listed and isinstance(listed[0], dict) else None
            if listed and not full_id(first):
                raise ValueError(f"GitHub returned malformed commit history for {branch}")
            parents[sha] = first  # type: ignore[index]
        return entries

    head = load()
    if not head:
        raise ValueError(f"GitHub returned no commit history for {branch}")
    current: str | None = head[0]["sha"]
    while current is not None:
        if current == commit:
            return True
        while current not in parents:
            if not load():
                raise ValueError(
                    f"commit {commit} is not within the newest {max_pages * 100} commits of "
                    f"{branch}'s first-parent history"
                )
        current = parents[current]
    return False


def resolve_remote_tag(github: GitHub, tag: str, version: str) -> RemoteTag:
    """CI's tag checks, from the GitHub API alone: an annotated tag whose commit
    is `release: Vulcan <version>` on `main`'s first-parent history."""
    target = github.tag_ref(tag)
    if target.get("type") != "tag":
        raise ValueError(
            f"GitHub's tag {tag} is lightweight ({target.get('type')} {target.get('sha')}); "
            "stable tags are annotated"
        )
    object_id = target.get("sha")
    if not full_id(object_id):
        raise ValueError(f"GitHub's tag {tag} names no full tag object ID")
    annotated = github.annotated_tag(object_id)  # type: ignore[arg-type]
    if annotated.get("tag") != tag:
        raise ValueError(f"tag object {object_id} is named {annotated.get('tag')!r}, not {tag}")
    named = annotated.get("object")
    if not isinstance(named, dict) or named.get("type") != "commit" or not full_id(named.get("sha")):
        raise ValueError(f"annotated tag {tag} does not name a commit")
    commit = named["sha"]
    message = github.git_commit(commit).get("message")
    subject = message.splitlines()[0] if isinstance(message, str) and message else ""
    expected_subject = f"release: Vulcan {version}"
    if subject != expected_subject:
        raise ValueError(
            f"tag {tag} names commit {commit} with subject {subject!r}, not {expected_subject!r}"
        )
    if not on_first_parent_history(github, commit):
        raise ValueError(
            f"tag {tag} names commit {commit}, which is not on the first-parent history of main"
        )
    return RemoteTag(object_id, commit, subject)  # type: ignore[arg-type]


def workflow_run_tag(event: dict) -> str:
    """The tag of a `workflow_run` event that may start CI signing: a successful
    push run of release.yml on a `vX.Y.Z` tag."""
    workflow_run = event.get("workflow_run") if isinstance(event, dict) else None
    if not isinstance(workflow_run, dict):
        raise ValueError("the event is not a workflow_run event")
    path = workflow_run.get("path")
    if path is not None and path != RELEASE_WORKFLOW_PATH:
        raise ValueError(f"the triggering workflow is {path}, not {RELEASE_WORKFLOW_PATH}")
    if workflow_run.get("event") != "push":
        raise ValueError(
            f"the triggering release run was started by {workflow_run.get('event')!r}, not a push"
        )
    if workflow_run.get("conclusion") != "success":
        raise ValueError(
            f"the triggering release run concluded {workflow_run.get('conclusion')!r}, not success"
        )
    head_branch = workflow_run.get("head_branch")
    if not isinstance(head_branch, str) or not STABLE_TAG.fullmatch(head_branch):
        raise ValueError(
            f"the triggering release run is for {head_branch!r}, not a v<major>.<minor>.<patch> tag"
        )
    return head_branch


def event_tag(environ: Mapping[str, str]) -> str | None:
    """For a `workflow_run` job, the validated tag from the event payload."""
    if environ.get("GITHUB_EVENT_NAME") != "workflow_run":
        return None
    path = environ.get("GITHUB_EVENT_PATH")
    if not path:
        raise ValueError("a workflow_run job has no GITHUB_EVENT_PATH")
    try:
        event = json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"cannot read the workflow_run event: {error}") from error
    return workflow_run_tag(event)


def run_url(environ: Mapping[str, str]) -> str | None:
    parts = [environ.get(name) for name in ("GITHUB_SERVER_URL", "GITHUB_REPOSITORY", "GITHUB_RUN_ID")]
    if not all(parts):
        return None
    server, repository, run_id = parts
    return f"{server}/{repository}/actions/runs/{run_id}"


def ci_summary(validated: ValidatedRelease, tag: str, latest_tag: str | None, remote: RemoteTag) -> dict:
    """The approval summary across the two CI jobs: the local summary plus the
    tag object, the subject and every release artifact's name, size and SHA-256."""
    return {
        **release_summary(validated, tag, latest_tag),
        "tag_object": remote.object_id,
        "subject": remote.subject,
        "assets": [
            {"name": record["name"], "size": record["size"], "sha256": record["sha256"]}
            for record in sorted(validated.artifacts, key=lambda record: record["name"])
        ],
    }


def ci_summary_text(summary: dict) -> str:
    rows = [
        ("tag", summary["tag"]),
        ("tag object", summary["tag_object"]),
        ("commit", summary["source_commit"]),
        ("subject", summary["subject"]),
        ("version", summary["version"]),
        ("current latest", summary["latest_tag"] or "(none)"),
    ] + [
        (asset["name"], f"{asset['sha256']}  {asset['size']} bytes") for asset in summary["assets"]
    ]
    width = max(len(label) for label, _ in rows)
    return "\n".join(f"  {label.ljust(width)}  {value}" for label, value in rows)


def show_on_stderr(text: str) -> None:
    sys.stderr.write(text + "\n")
    sys.stderr.flush()


def sign_stable_release_ci(
    repo: str,
    tag: str,
    *,
    validate_only: bool,
    signing_key: pathlib.Path | None = None,
    approved_summary: dict | None = None,
    key_id: str | None = None,
    publish_packages: bool = True,
    github: GitHub | None = None,
    key_ring: dict[str, StableKey] = STABLE_KEY_RING,
    sign: Callable[[bytes, list[Signer]], bytes] = signed_envelope,
    await_public: Callable[[str, bytes], float] = await_public_descriptor,
    environ: Mapping[str, str] = os.environ,
    show: Callable[[str], None] = show_on_stderr,
) -> dict:
    """Validate (and, with an approved summary, sign) a stable release in CI.

    The approval happened outside this process, on the environment review of
    the `validate` job's summary; signing proceeds only if the summary
    recomputed here equals it.
    """
    if environ.get("GITHUB_ACTIONS") != "true":
        raise ValueError("--ci runs only in GitHub Actions (GITHUB_ACTIONS=true)")
    if not STABLE_TAG.fullmatch(tag):
        raise ValueError("stable release tag must be exactly v<major>.<minor>.<patch>")
    version = tag[1:]
    if validate_only:
        if signing_key is not None or approved_summary is not None:
            raise ValueError("--validate-only takes neither --signing-key nor --approved-summary")
    elif signing_key is None or approved_summary is None:
        raise ValueError("--ci signing needs --signing-key and --approved-summary")
    if key_id is None:
        candidates = ci_signing_key_ids(key_ring)
        if len(candidates) != 1:
            raise ValueError(
                f"choose the CI signing key with --key-id ({', '.join(candidates) or 'none known'})"
            )
        key_id = candidates[0]
    if key_id not in key_ring:
        raise ValueError(
            f"stable release signer does not accept key ID {key_id}; "
            f"expected one of {', '.join(sorted(key_ring))}"
        )
    if key_ring[key_id].algorithm != ED25519_ALGORITHM:
        raise ValueError(
            f"key ID {key_id} signs only locally through ssh-agent; CI signs with one of "
            f"{', '.join(ci_signing_key_ids(key_ring)) or 'none known'}"
        )
    check_key_trust([key_id], version, key_ring)
    expected_keys = expected_stable_keys(key_ring)
    # A validation-only run never signs, so it needs no key file.
    signers = [Signer(key_id, ED25519_ALGORITHM, signing_key or pathlib.Path(os.devnull))]
    validate_signers(signers, expected_keys, "stable", check_files=not validate_only)
    github = github or GitHub(repo)
    remote = resolve_remote_tag(github, tag, version)

    captured: dict = {}

    def confirm(summary: dict, dry_run: bool) -> bool:
        captured["summary"] = summary
        show(f"Stable release {tag}\n{ci_summary_text(summary)}")
        if validate_only:
            show("NOT SIGNED — validation only; the sign job awaits approval of this summary")
            return False
        differing = sorted(
            key
            for key in set(summary) | set(approved_summary or {})
            if summary.get(key) != (approved_summary or {}).get(key)
        )
        if differing:
            raise ValueError(
                f"{tag} no longer matches the approved summary ({', '.join(differing)} "
                "changed); nothing was signed or published. Rerun the workflow and approve "
                "the new summary"
            )
        return True

    approval = Approval(
        confirm=confirm,
        check_key_ids=lambda key_ids, version: check_key_trust(key_ids, version, key_ring),
        on_latest=(lambda: start_package_publication(github, repo)) if publish_packages else None,
        summarize=lambda validated, tag, latest: ci_summary(validated, tag, latest, remote),
    )
    report = sign_published_release(
        repo,
        signers,
        remote.commit,
        validate_only,
        tag=tag,
        channel="stable",
        prerelease=False,
        release_kind="stable",
        expected_keys=expected_keys,
        required_runs=[("release.yml", "stable release", "push", tag)],
        fast_already_signed=False,
        tag_is_source=True,
        promote_latest=True,
        await_public=await_public,
        github=github,
        approval=approval,
        sign=sign,
        check_signer_files=not validate_only,
    )
    if report["action"] == "already_signed" and validate_only:
        show(f"{tag} is already signed by {', '.join(report['signature_key_ids'])}; nothing to sign")
    report["mode"] = "ci"
    report["validate_only"] = validate_only
    report["tag_object"] = remote.object_id
    report["subject"] = remote.subject
    report["approval_summary"] = captured.get("summary")
    report["signed_by"] = signed_by(report, key_ring, "ci")
    report["run_url"] = run_url(environ)
    if report.get("package_publication") is None:
        if validate_only:
            reason = "validation only"
        elif not publish_packages:
            reason = "--no-publish-packages"
        else:
            reason = f"{tag} is not the latest release"
        report["package_publication"] = {"status": "not_started", "reason": reason}
    return report


def failed(report: dict) -> bool:
    """Whether a run that published its signature still needs the operator."""
    return (
        report["package_publication"].get("status") == "failed"
        or "public_propagation_error" in report
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", default="tionis/vulcan")
    parser.add_argument(
        "--tag",
        help="the stable tag v<major>.<minor>.<patch>; required except in a --ci workflow_run"
        " job, which takes it from the event",
    )
    parser.add_argument(
        "--expected-commit",
        help="full commit ID from a source independent of GitHub; default: the local"
        " annotated tag's commit",
    )
    parser.add_argument(
        "--key-id",
        action="append",
        choices=sorted(STABLE_KEY_RING),
        help=f"stable key to sign with (default {STABLE_KEY_ID}; with --ci the one CI key);"
        " give it twice to sign locally with both agent-held keys",
    )
    parser.add_argument(
        "--ssh-signing-key",
        type=pathlib.Path,
        action="append",
        default=[],
        help=f"SSH public key file, once per --key-id in order (default"
        f" {DEFAULT_KEY_DIRECTORY}/<key-id>.pub); ssh-agent must hold the private half",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="validate and show the summary; never sign or publish",
    )
    parser.add_argument(
        "--no-publish-packages",
        action="store_true",
        help="do not dispatch the stable apt repository and container image workflows",
    )
    ci = parser.add_argument_group("CI mode (GitHub Actions only)")
    ci.add_argument(
        "--ci",
        action="store_true",
        help="sign in GitHub Actions; the environment review replaces the prompt",
    )
    ci.add_argument(
        "--validate-only",
        action="store_true",
        help="with --ci: run every check without a key and print the approval summary",
    )
    ci.add_argument(
        "--approved-summary",
        help="with --ci: the approved summary JSON; signing refuses unless it equals the"
        " recomputed one",
    )
    ci.add_argument(
        "--signing-key",
        type=pathlib.Path,
        help="with --ci: the PEM private key file of the CI signing key",
    )
    arguments = parser.parse_args()
    if arguments.ci:
        run_ci(parser, arguments)
        return
    for flag, value in (
        ("--validate-only", arguments.validate_only),
        ("--approved-summary", arguments.approved_summary),
        ("--signing-key", arguments.signing_key),
    ):
        if value:
            parser.error(f"{flag} needs --ci")
    if not arguments.tag:
        parser.error("--tag is required")
    ci_keys = [key_id for key_id in arguments.key_id or [] if key_id not in LOCAL_SIGNING_KEY_IDS]
    if ci_keys:
        parser.error(f"--key-id {', '.join(ci_keys)} signs only in CI (--ci)")
    terminal = Terminal()
    try:
        report = sign_stable_release(
            arguments.repo,
            arguments.tag,
            signers=stable_signers(arguments.key_id or [STABLE_KEY_ID], arguments.ssh_signing_key),
            expected_commit=arguments.expected_commit,
            dry_run=arguments.dry_run,
            publish_packages=not arguments.no_publish_packages,
            terminal=terminal,
        )
    except ValueError as error:
        parser.exit(1, f"error: {error}\n")
    finally:
        terminal.close()
    print(json.dumps(report, sort_keys=True))
    if failed(report):
        sys.exit(1)


def run_ci(parser: argparse.ArgumentParser, arguments: argparse.Namespace) -> None:
    for flag, value in (
        ("--expected-commit", arguments.expected_commit),
        ("--ssh-signing-key", arguments.ssh_signing_key),
        ("--dry-run", arguments.dry_run),
    ):
        if value:
            parser.error(f"--ci does not take {flag}")
    if arguments.key_id and len(arguments.key_id) != 1:
        parser.error("--ci signs with one key")
    try:
        approved = None
        if arguments.approved_summary is not None:
            try:
                approved = json.loads(arguments.approved_summary)
            except json.JSONDecodeError as error:
                raise ValueError(f"--approved-summary is not JSON: {error}") from error
            if not isinstance(approved, dict):
                raise ValueError("--approved-summary must be a JSON object")
        tag = event_tag(os.environ)
        if tag is not None and arguments.tag and arguments.tag != tag:
            raise ValueError(f"--tag {arguments.tag} is not the event's tag {tag}")
        tag = tag or arguments.tag
        if not tag:
            raise ValueError("--tag is required outside a workflow_run job")
        report = sign_stable_release_ci(
            arguments.repo,
            tag,
            validate_only=arguments.validate_only,
            signing_key=(
                arguments.signing_key.expanduser().resolve() if arguments.signing_key else None
            ),
            approved_summary=approved,
            key_id=arguments.key_id[0] if arguments.key_id else None,
            publish_packages=not arguments.no_publish_packages,
        )
    except ValueError as error:
        parser.exit(1, f"error: {error}\n")
    print(json.dumps(report, sort_keys=True))
    if failed(report):
        sys.exit(1)


if __name__ == "__main__":
    main()
