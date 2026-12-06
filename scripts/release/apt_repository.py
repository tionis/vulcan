#!/usr/bin/env python3
"""Publish Vulcan's Debian packages as signed flat apt repositories.

Each channel is one GitHub release holding a flat repository (`Suites: ./`):
the `.deb` files of the newest builds next to `Packages`, `Packages.gz`,
`Release`, `Release.gpg` and `InRelease`. The `rolling` channel follows the
`rolling-main` prerelease after the signing workflow has signed it; `stable`
follows `releases/latest`, which only points at a stable release once its
operator signature is published.

A build enters a repository only after the same checks the update signers make:
the release's update descriptor must carry a valid signature from the channel's
compiled key, and every downloaded asset, the packages included, must match the
release manifest (`validate_downloaded_release`). The repository metadata is
then signed with the dedicated apt key, never with an update-channel key.

The packages ship no maintainer scripts (`package_deb.py` writes only
`control`), so an upgrade through apt starts, restarts and enables nothing.
"""

from __future__ import annotations

import argparse
import base64
import email.utils
import functools
import gzip
import hashlib
import json
import os
import pathlib
import subprocess
import sys
import tempfile
from typing import NamedTuple

import sign_rolling_release as signer
import sign_stable_release as stable_signer

APT_KEY_FINGERPRINT = "DA3C7472159A52B7F96396E71D565740204F2633"
KEYRING_ASSET = "vulcan-archive-keyring.asc"
# The public key hosts install; published next to each repository as well.
KEYRING_PATH = pathlib.Path(__file__).resolve().parents[2] / "packaging/apt" / KEYRING_ASSET
ARCHITECTURES = ("amd64", "arm64")
SPKI_ED25519_PREFIX = bytes.fromhex("302a300506032b6570032100")


class Channel(NamedTuple):
    name: str
    apt_tag: str
    keep: int
    update_channel: str
    prerelease: bool
    release_kind: str
    expected_keys: dict[str, tuple[str, str]]


CHANNELS = {
    "rolling": Channel(
        name="rolling",
        apt_tag="apt-rolling",
        keep=5,
        update_channel="main",
        prerelease=True,
        release_kind="rolling",
        expected_keys={
            signer.MAIN_KEY_ID: (signer.ED25519_ALGORITHM, signer.MAIN_PUBLIC_KEY)
        },
    ),
    "stable": Channel(
        name="stable",
        apt_tag="apt-stable",
        keep=5,
        update_channel="stable",
        prerelease=False,
        release_kind="stable",
        expected_keys=stable_signer.STABLE_KEYS,
    ),
}


class Stanza(NamedTuple):
    package: str
    version: str
    architecture: str
    filename: str
    sha256: str
    text: str


def run(arguments: list[str], *, input: bytes | None = None, env: dict | None = None) -> bytes:
    result = subprocess.run(
        arguments,
        input=input,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        check=False,
    )
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", errors="replace").strip()
        raise ValueError(f"{arguments[0]} failed: {detail}")
    return result.stdout


# Descriptor signatures -------------------------------------------------------


def verify_ed25519(payload: bytes, signature: bytes, public_key: str) -> bool:
    raw = base64.b64decode(public_key, validate=True)
    der = SPKI_ED25519_PREFIX + raw
    pem = (
        "-----BEGIN PUBLIC KEY-----\n"
        + base64.b64encode(der).decode("ascii")
        + "\n-----END PUBLIC KEY-----\n"
    )
    with tempfile.TemporaryDirectory(prefix="vulcan-apt-verify-") as directory:
        root = pathlib.Path(directory)
        (root / "key.pem").write_text(pem, encoding="ascii")
        (root / "payload").write_bytes(payload)
        (root / "signature").write_bytes(signature)
        result = subprocess.run(
            [
                "openssl", "pkeyutl", "-verify", "-pubin", "-inkey", str(root / "key.pem"),
                "-rawin", "-in", str(root / "payload"), "-sigfile", str(root / "signature"),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    return result.returncode == 0


def verify_sshsig(payload: bytes, signature: bytes, public_key: str) -> bool:
    raw = base64.b64decode(public_key, validate=True)
    blob = b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x20" + raw
    encoded = base64.b64encode(signature).decode("ascii")
    armored = (
        "-----BEGIN SSH SIGNATURE-----\n"
        + "\n".join(encoded[index : index + 70] for index in range(0, len(encoded), 70))
        + "\n-----END SSH SIGNATURE-----\n"
    )
    with tempfile.TemporaryDirectory(prefix="vulcan-apt-verify-") as directory:
        root = pathlib.Path(directory)
        allowed = root / "allowed_signers"
        allowed.write_text(
            "vulcan ssh-ed25519 " + base64.b64encode(blob).decode("ascii") + "\n",
            encoding="ascii",
        )
        (root / "signature").write_text(armored, encoding="ascii")
        result = subprocess.run(
            [
                "ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", "vulcan",
                "-n", signer.SSHSIG_NAMESPACE, "-s", str(root / "signature"),
            ],
            input=payload,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    return result.returncode == 0


def verified_descriptor_commit(
    descriptor: pathlib.Path, expected_keys: dict[str, tuple[str, str]]
) -> str:
    """Return the source commit of a descriptor every signature of which is
    valid and from one of `expected_keys`; at least one signature is required."""
    envelope = signer.load_json(descriptor, "update-channel envelope")
    signatures = envelope.get("signatures")
    if not isinstance(signatures, list) or not signatures:
        raise ValueError("the update descriptor is not signed yet")
    try:
        payload = base64.b64decode(envelope["payload"], validate=True)
    except (KeyError, TypeError, ValueError) as error:
        raise ValueError("the update descriptor has an invalid payload") from error
    for entry in signatures:
        if not isinstance(entry, dict):
            raise ValueError("the update descriptor has a malformed signature")
        key = expected_keys.get(entry.get("key_id"))
        if key is None or entry.get("algorithm") != key[0]:
            raise ValueError(
                f"the update descriptor is signed by an unexpected key {entry.get('key_id')!r}"
            )
        try:
            signature = base64.b64decode(entry.get("signature", ""), validate=True)
        except ValueError as error:
            raise ValueError("the update descriptor has a malformed signature") from error
        verify = verify_ed25519 if key[0] == signer.ED25519_ALGORITHM else verify_sshsig
        if not verify(payload, signature, key[1]):
            raise ValueError(f"the update descriptor's {entry['key_id']} signature is invalid")
    commit = json.loads(payload).get("source_commit")
    if not isinstance(commit, str):
        raise ValueError("the update descriptor names no source commit")
    return commit


# Repository metadata ---------------------------------------------------------


def compare_versions(left: str, right: str) -> int:
    if left == right:
        return 0
    for relation, result in (("lt", -1), ("gt", 1)):
        if subprocess.run(
            ["dpkg", "--compare-versions", left, relation, right], check=False
        ).returncode == 0:
            return result
    return 0


def field(text: str, name: str) -> str:
    prefix = f"{name}:"
    for line in text.splitlines():
        if line.startswith(prefix):
            return line[len(prefix) :].strip()
    raise ValueError(f"package stanza has no {name} field")


def stanza_from_text(text: str) -> Stanza:
    text = text.strip("\n") + "\n"
    return Stanza(
        package=field(text, "Package"),
        version=field(text, "Version"),
        architecture=field(text, "Architecture"),
        filename=field(text, "Filename"),
        sha256=field(text, "SHA256"),
        text=text,
    )


def package_stanza(deb: pathlib.Path, filename: str) -> Stanza:
    control = run(["dpkg-deb", "-f", str(deb)]).decode("utf-8").strip("\n")
    data = deb.read_bytes()
    text = (
        control
        + f"\nFilename: {filename}\nSize: {len(data)}\n"
        + f"MD5sum: {hashlib.md5(data).hexdigest()}\n"
        + f"SHA1: {hashlib.sha1(data).hexdigest()}\n"
        + f"SHA256: {hashlib.sha256(data).hexdigest()}\n"
    )
    return stanza_from_text(text)


def parse_packages(text: str) -> list[Stanza]:
    return [stanza_from_text(block) for block in text.split("\n\n") if block.strip()]


def render_packages(stanzas: list[Stanza]) -> str:
    return "\n".join(stanza.text for stanza in stanzas)


def merge(existing: list[Stanza], new: list[Stanza], keep: int) -> tuple[list[Stanza], list[str]]:
    """Add `new` to `existing` and keep the newest `keep` versions per package
    and architecture. Returns the kept stanzas and the pool files to delete."""
    by_file = {stanza.filename: stanza for stanza in existing}
    for stanza in new:
        by_file[stanza.filename] = stanza
    groups: dict[tuple[str, str], list[Stanza]] = {}
    for stanza in by_file.values():
        groups.setdefault((stanza.package, stanza.architecture), []).append(stanza)
    kept: list[Stanza] = []
    order = functools.cmp_to_key(lambda a, b: compare_versions(b.version, a.version))
    for key in sorted(groups):
        ordered = sorted(groups[key], key=order)
        kept.extend(ordered[:keep])
    kept_files = {stanza.filename for stanza in kept}
    return kept, sorted(name for name in by_file if name not in kept_files)


def release_text(channel: Channel, files: dict[str, bytes], date: str) -> str:
    lines = [
        "Origin: Vulcan",
        "Label: Vulcan",
        f"Suite: {channel.name}",
        f"Codename: {channel.name}",
        f"Date: {date}",
        f"Architectures: {' '.join(ARCHITECTURES)}",
        f"Description: Vulcan {channel.name} packages",
    ]
    for header, algorithm in (("MD5Sum", hashlib.md5), ("SHA256", hashlib.sha256)):
        lines.append(f"{header}:")
        for name in sorted(files):
            lines.append(f" {algorithm(files[name]).hexdigest()} {len(files[name])} {name}")
    return "\n".join(lines) + "\n"


def repository_files(channel: Channel, stanzas: list[Stanza], date: str) -> dict[str, bytes]:
    packages = render_packages(stanzas).encode("utf-8")
    compressed = gzip.compress(packages, mtime=0)
    files = {"Packages": packages, "Packages.gz": compressed}
    files["Release"] = release_text(channel, files, date).encode("utf-8")
    return files


# Signing ---------------------------------------------------------------------


class AptSigner:
    """A throwaway GnuPG home holding only the apt signing key."""

    def __init__(self, armored_private_key: str, fingerprint: str = APT_KEY_FINGERPRINT):
        self._directory = tempfile.TemporaryDirectory(prefix="vulcan-apt-gnupg-")
        self.home = pathlib.Path(self._directory.name)
        os.chmod(self.home, 0o700)
        self.env = {**os.environ, "GNUPGHOME": str(self.home)}
        self.fingerprint = fingerprint
        try:
            run(["gpg", "--batch", "--quiet", "--import"], input=armored_private_key.encode(),
                env=self.env)
            listed = run(
                ["gpg", "--batch", "--with-colons", "--list-secret-keys"], env=self.env
            ).decode()
        except ValueError:
            self.close()
            raise
        fingerprints = [line.split(":")[9] for line in listed.splitlines() if line.startswith("fpr:")]
        if not fingerprints or fingerprints[0] != fingerprint:
            self.close()
            raise ValueError("the apt signing key does not match the pinned fingerprint")

    def sign(self, release: bytes) -> dict[str, bytes]:
        common = ["gpg", "--batch", "--quiet", "--yes", "--digest-algo", "SHA512", "-u", self.fingerprint]
        return {
            "InRelease": run(common + ["--clearsign"], input=release, env=self.env),
            "Release.gpg": run(common + ["--armor", "--detach-sign"], input=release, env=self.env),
        }

    def close(self) -> None:
        self._directory.cleanup()


# GitHub ----------------------------------------------------------------------


def gh(arguments: list[str]) -> bytes:
    return run(["gh", *arguments])


def source_release(repo: str, channel: Channel) -> tuple[dict, str] | None:
    if channel.name == "rolling":
        return signer.fetch_release(repo)
    tag = signer.fetch_latest_tag(repo)
    if tag is None:
        return None
    return signer.fetch_release(repo, tag, prerelease=False, release_kind="stable")


def validated_packages(
    repo: str, channel: Channel, release: dict, tag_commit: str, directory: pathlib.Path
) -> tuple[str, list[pathlib.Path], str]:
    """Download the release, check it as the signers do, and return its version,
    Debian packages and source commit."""
    tag = release["tag_name"]
    gh(["release", "download", tag, "--repo", repo, "--dir", str(directory)])
    descriptor = next(
        (
            directory / asset["name"]
            for asset in release["assets"]
            if (asset.get("label") or asset["name"]) == signer.CANONICAL_DESCRIPTOR
        ),
        None,
    )
    if descriptor is None:
        raise ValueError(f"{tag} has no signed update descriptor yet")
    source_commit = verified_descriptor_commit(descriptor, channel.expected_keys)
    if channel.name == "stable" and source_commit != tag_commit:
        raise ValueError("the stable descriptor does not name the tagged commit")
    validated = signer.validate_downloaded_release(
        directory,
        release,
        source_commit,
        repo,
        tag=tag,
        channel=channel.update_channel,
        prerelease=channel.prerelease,
        release_kind=channel.release_kind,
    )
    manifest = signer.load_json(
        directory / f"vulcan-{validated.version}-manifest.json", "release manifest"
    )
    logical = {(asset.get("label") or asset["name"]): asset["name"] for asset in release["assets"]}
    debs = [
        directory / logical[record["name"]]
        for record in manifest["artifacts"]
        if record["kind"] == "debian"
    ]
    if len(debs) != len(signer.DEBIAN_TARGETS):
        raise ValueError("the release does not carry one package per Debian architecture")
    return validated.version, debs, source_commit


def apt_release(repo: str, channel: Channel, dry_run: bool) -> dict | None:
    try:
        release = json.loads(gh(["api", f"repos/{repo}/releases/tags/{channel.apt_tag}"]))
    except ValueError as error:
        if "Not Found" not in str(error) and "404" not in str(error):
            raise
        if dry_run:
            return None
        gh(
            [
                "release", "create", channel.apt_tag, "--repo", repo, "--target", "main",
                "--prerelease", "--latest=false", "--title", f"apt repository: {channel.name}",
                "--notes",
                f"Flat apt repository for Vulcan's {channel.name} packages, rewritten by "
                "the apt repository workflow. See docs/guide/installation.md.",
            ]
        )
        release = json.loads(gh(["api", f"repos/{repo}/releases/tags/{channel.apt_tag}"]))
    if release.get("prerelease") is not True:
        raise ValueError(f"{channel.apt_tag} must stay a prerelease so it never becomes latest")
    return release


def publish(repo: str, channel: Channel, armored_key: str | None, dry_run: bool) -> dict:
    source = source_release(repo, channel)
    if source is None:
        return {"channel": channel.name, "action": "none", "reason": "no source release"}
    release, tag_commit = source
    with tempfile.TemporaryDirectory(prefix=f"vulcan-apt-{channel.name}-") as directory:
        root = pathlib.Path(directory)
        downloads = root / "release"
        downloads.mkdir()
        version, debs, _ = validated_packages(repo, channel, release, tag_commit, downloads)
        new = [package_stanza(deb, deb.name) for deb in debs]

        target = apt_release(repo, channel, dry_run)
        assets = {asset["name"] for asset in (target or {}).get("assets", [])}
        existing: list[Stanza] = []
        if "Packages" in assets:
            current = root / "current"
            gh(["release", "download", channel.apt_tag, "--repo", repo, "--dir", str(current),
                "--pattern", "Packages"])
            existing = parse_packages((current / "Packages").read_text(encoding="utf-8"))
        known = {(stanza.filename, stanza.sha256) for stanza in existing}
        if all((stanza.filename, stanza.sha256) in known for stanza in new) and KEYRING_ASSET in assets:
            return {"channel": channel.name, "action": "none", "version": version,
                    "reason": "already published"}

        kept, pruned = merge(existing, new, channel.keep)
        date = email.utils.formatdate(usegmt=True)
        files = repository_files(channel, kept, date)
        report = {
            "channel": channel.name,
            "action": "dry-run" if dry_run else "published",
            "version": version,
            "packages": [stanza.filename for stanza in kept],
            "pruned": pruned,
        }
        if dry_run:
            return report
        if armored_key is None:
            raise ValueError("VULCAN_APT_SIGNING_KEY is required to publish")
        apt_signer = AptSigner(armored_key)
        try:
            files.update(apt_signer.sign(files["Release"]))
        finally:
            apt_signer.close()
        out = root / "out"
        out.mkdir()
        files[KEYRING_ASSET] = KEYRING_PATH.read_bytes()
        for name, data in files.items():
            (out / name).write_bytes(data)
        # The pool first, then the metadata naming it, then old pool files no
        # metadata names any more: apt never sees an index pointing nowhere.
        new_debs = [str(deb) for deb in debs if deb.name not in assets]
        if new_debs:
            gh(["release", "upload", channel.apt_tag, "--repo", repo, *new_debs])
        order = ["Packages", "Packages.gz", "Release", "Release.gpg", "InRelease", KEYRING_ASSET]
        gh(["release", "upload", channel.apt_tag, "--repo", repo, "--clobber",
            *[str(out / name) for name in order]])
        for name in pruned:
            if name in assets:
                gh(["release", "delete-asset", channel.apt_tag, name, "--repo", repo, "--yes"])
        return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", default="tionis/vulcan")
    parser.add_argument("--channel", choices=sorted(CHANNELS), required=True)
    parser.add_argument("--dry-run", action="store_true")
    arguments = parser.parse_args()
    armored_key = os.environ.pop("VULCAN_APT_SIGNING_KEY", None) or None
    try:
        report = publish(arguments.repo, CHANNELS[arguments.channel], armored_key, arguments.dry_run)
    except ValueError as error:
        parser.exit(1, f"error: {error}\n")
    json.dump(report, sys.stdout, sort_keys=True)
    print()


if __name__ == "__main__":
    main()
