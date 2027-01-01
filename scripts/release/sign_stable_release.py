#!/usr/bin/env python3
"""Approval-gated signer for one immutable Vulcan stable release.

One run validates the published release, shows a summary on the terminal, asks
once, signs once, publishes the signature, promotes the release to `latest`
and starts the stable apt repository and container image publication. The
JSON report goes to stdout; the summary and prompt use `/dev/tty`. There is no
unattended mode: without a terminal the signer refuses to sign.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys
from typing import Callable, NamedTuple, TextIO

from sign_rolling_release import (
    ED25519_ALGORITHM,
    SSHSIG_ALGORITHM,
    Approval,
    GitHub,
    Signer,
    await_public_descriptor,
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
DEFAULT_KEY_DIRECTORY = pathlib.Path("~/.config/vulcan/release-signing")
REPOSITORY = pathlib.Path(__file__).resolve().parents[2]
PUBLICATION_WORKFLOWS = ("apt-repository.yml", "container-image.yml")
STABLE_TAG = re.compile(r"v([0-9]+)\.([0-9]+)\.([0-9]+)")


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
    """Refuse unless clients of `version` trust at least one of `key_ids`.

    Clients ignore signatures from keys they do not know, so a younger key may
    sign beside an older one but never alone.
    """
    release = parse_version(version)
    if any(key_id in key_ring and key_ring[key_id].first_version <= release for key_id in key_ids):
        return
    younger = ", ".join(
        f"{key_id} (trusted from v{format_version(key_ring[key_id].first_version)})"
        for key_id in key_ids
        if key_id in key_ring
    )
    trusted = sorted(
        key_id for key_id, key in key_ring.items() if key.first_version <= release
    )
    raise ValueError(
        f"clients of v{version} trust none of the signing keys {younger or ', '.join(key_ids)}; "
        f"sign together with a key they trust ({', '.join(trusted) or 'none known'})"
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
        try:
            self.stream: TextIO | None = open(path, "r+", encoding="utf-8")
        except OSError:
            self.stream = None

    @property
    def available(self) -> bool:
        return self.stream is not None

    def show(self, text: str) -> None:
        stream = self.stream or sys.stderr
        stream.write(text + "\n")
        stream.flush()

    def ask(self, question: str) -> str:
        if self.stream is None:
            raise ValueError("no terminal to ask on")
        self.stream.write(question)
        self.stream.flush()
        return self.stream.readline().strip()

    def close(self) -> None:
        if self.stream is not None:
            self.stream.close()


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
    if report.get("package_publication") is None:
        if dry_run:
            reason = "dry run"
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
    parser.add_argument("--tag", required=True)
    parser.add_argument(
        "--expected-commit",
        help="full commit ID from a source independent of GitHub; default: the local"
        " annotated tag's commit",
    )
    parser.add_argument(
        "--key-id",
        action="append",
        choices=LOCAL_SIGNING_KEY_IDS,
        help=f"stable key to sign with (default {STABLE_KEY_ID}); give it twice to sign"
        " with both keys",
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
    arguments = parser.parse_args()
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


if __name__ == "__main__":
    main()
