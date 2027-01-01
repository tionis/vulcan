#!/usr/bin/env python3
"""Validate and sign published releases from a trusted local machine.

The executable surface in this file remains the rolling-channel signer. Stable
releases reuse the validation core through ``sign_stable_release.py`` but have a
separate key and an explicit tag/commit approval boundary.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import pathlib
import re
import stat
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from typing import Callable, NamedTuple

import update_channel


MAIN_KEY_ID = "main-2026-09"
MAIN_PUBLIC_KEY = "6gbtjy5nGZoT8kFAfYELB5x73S34kjv+/tPn8XEjrg0="
ROLLING_TAG = "rolling-main"
CANONICAL_DESCRIPTOR = update_channel.CANONICAL_DESCRIPTOR
STAGED_DESCRIPTOR = update_channel.STAGED_DESCRIPTOR
# GitHub can keep resolving a release download name to a replaced asset for a
# while; bound how long the signer waits for the public URL to converge.
PUBLIC_PROPAGATION_TIMEOUT_SECONDS = 600
PUBLIC_PROPAGATION_INTERVAL_SECONDS = 15
TARGET_FORMATS = update_channel.TARGET_FORMATS
DEBIAN_TARGETS = {
    "aarch64-unknown-linux-gnu": "arm64",
    "x86_64-unknown-linux-gnu": "amd64",
}
ROLLING_VERSION = re.compile(
    r"^[0-9]+\.[0-9]+\.[0-9]+-dev\.[0-9]{8}\.[0-9]+\.g([0-9a-f]{8})$"
)


ED25519_ALGORITHM = "ed25519"
SSHSIG_ALGORITHM = "sshsig-ed25519"
# Must match SSHSIG_NAMESPACE in vulcan-app/src/update.rs.
SSHSIG_NAMESPACE = "vulcan-update@tionis.dev"


class Signer(NamedTuple):
    """One envelope signature: a PEM private key (`ed25519`) or an SSH public
    key whose private half is held by ssh-agent, e.g. on a smartcard
    (`sshsig-ed25519`)."""

    key_id: str
    algorithm: str
    path: pathlib.Path


class ValidatedRelease(NamedTuple):
    version: str
    source_commit: str
    published_at: str
    payload: bytes
    descriptor: pathlib.Path
    # The validated manifest's artifact records, in manifest order.
    artifacts: tuple[dict, ...] = ()


def run(arguments: list[str]) -> str:
    result = subprocess.run(
        arguments,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        detail = result.stderr.strip() or "command failed without diagnostic output"
        raise ValueError(f"{arguments[0]} command failed: {detail}")
    return result.stdout


def gh_json(arguments: list[str]) -> object:
    output = run(["gh", *arguments])
    try:
        return json.loads(output)
    except json.JSONDecodeError as error:
        raise ValueError("GitHub CLI returned invalid JSON") from error


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def load_json(path: pathlib.Path, label: str) -> dict:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"invalid {label}: {error}") from error
    if not isinstance(value, dict):
        raise ValueError(f"invalid {label}: expected a JSON object")
    return value


def canonical_pretty(value: object) -> bytes:
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode("utf-8")


def debian_version(version: str) -> str:
    core, separator, build = version.partition("+")
    core = core.replace("-", "~", 1)
    return core + (f"+{build}" if separator else "") + "-1"


def validate_release_snapshot(
    release: dict,
    tag_commit: str,
    *,
    tag: str = ROLLING_TAG,
    prerelease: bool = True,
    release_kind: str = "rolling",
) -> dict[str, tuple[int, int, str, str]]:
    if release.get("tag_name") != tag or release.get("draft") is not False:
        raise ValueError(f"{release_kind} release must be the published `{tag}` release")
    if release.get("prerelease") is not prerelease:
        expected = "marked as a prerelease" if prerelease else "a non-prerelease"
        raise ValueError(f"{release_kind} release must be {expected}")
    if not isinstance(release.get("id"), int):
        raise ValueError(f"{release_kind} release is missing its numeric release ID")
    if not re.fullmatch(r"[0-9a-f]{40}", tag_commit):
        raise ValueError(f"{release_kind} tag did not resolve to a full lowercase commit ID")
    assets = release.get("assets")
    if not isinstance(assets, list):
        raise ValueError(f"{release_kind} release has no asset inventory")
    inventory: dict[str, tuple[int, int, str, str]] = {}
    logical_names: set[str] = set()
    for asset in assets:
        if not isinstance(asset, dict):
            raise ValueError(f"{release_kind} release contains malformed asset metadata")
        name = asset.get("name")
        asset_id = asset.get("id")
        size = asset.get("size")
        updated_at = asset.get("updated_at")
        label = asset.get("label") or ""
        if (
            not isinstance(name, str)
            or pathlib.PurePath(name).name != name
            or not isinstance(asset_id, int)
            or not isinstance(size, int)
            or size <= 0
            or not isinstance(updated_at, str)
            or not isinstance(label, str)
            or (label and pathlib.PurePath(label).name != label)
        ):
            raise ValueError(f"{release_kind} release contains invalid asset metadata")
        if name in inventory:
            raise ValueError(f"{release_kind} release contains duplicate asset {name}")
        logical_name = label or name
        if logical_name in logical_names:
            raise ValueError(
                f"{release_kind} release contains duplicate logical asset {logical_name}"
            )
        logical_names.add(logical_name)
        inventory[name] = (asset_id, size, updated_at, label)
    return inventory


def validate_successful_runs(
    runs: object,
    source_commit: str,
    *,
    workflow: str,
    required_event: str | None = None,
    expected_head_branch: str = "main",
) -> None:
    if not isinstance(runs, list):
        raise ValueError(f"{workflow} workflow query returned malformed data")
    matches = [
        entry
        for entry in runs
        if isinstance(entry, dict)
        and entry.get("headSha") == source_commit
        and entry.get("headBranch") == expected_head_branch
        and entry.get("status") == "completed"
        and entry.get("conclusion") == "success"
        and (required_event is None or entry.get("event") == required_event)
    ]
    if not matches:
        raise ValueError(f"no successful completed {workflow} run names {source_commit}")


def validate_key(
    signing_key: pathlib.Path,
    *,
    expected_public_key: str = MAIN_PUBLIC_KEY,
    release_kind: str = "rolling",
) -> None:
    if signing_key.is_symlink() or not signing_key.is_file():
        raise ValueError("signing key must be a regular, non-symlink file")
    if os.name != "nt" and stat.S_IMODE(signing_key.stat().st_mode) & 0o077:
        raise ValueError("signing key must not be accessible by group or other users")
    public_der = subprocess.run(
        [
            "openssl",
            "pkey",
            "-in",
            str(signing_key),
            "-pubout",
            "-outform",
            "DER",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if public_der.returncode != 0:
        raise ValueError(f"OpenSSL could not read the {release_kind} release signing key")
    expected = base64.b64decode(expected_public_key, validate=True)
    if len(public_der.stdout) != 44 or public_der.stdout[-32:] != expected:
        raise ValueError(
            f"signing key does not match the compiled {release_kind}-channel public key"
        )


def ssh_ed25519_public_key(text: str) -> bytes:
    """Return the raw 32-byte key from an OpenSSH `ssh-ed25519` public key line."""
    fields = text.split()
    if len(fields) < 2 or fields[0] != "ssh-ed25519":
        raise ValueError("SSH signing key must be an ssh-ed25519 public key")
    try:
        blob = base64.b64decode(fields[1], validate=True)
    except ValueError as error:
        raise ValueError("SSH signing key is not valid base64") from error
    expected_prefix = b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x20"
    if len(blob) != len(expected_prefix) + 32 or not blob.startswith(expected_prefix):
        raise ValueError("SSH signing key is not a well-formed ssh-ed25519 key")
    return blob[len(expected_prefix) :]


def validate_ssh_key(
    public_key: pathlib.Path,
    *,
    expected_public_key: str,
    release_kind: str,
) -> None:
    if not public_key.is_file():
        raise ValueError("SSH signing key must be an existing public key file")
    try:
        raw = ssh_ed25519_public_key(public_key.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError) as error:
        raise ValueError(f"cannot read SSH signing key: {error}") from error
    if raw != base64.b64decode(expected_public_key, validate=True):
        raise ValueError(
            f"SSH signing key does not match the compiled {release_kind}-channel public key"
        )


def validate_signers(
    signers: list[Signer],
    expected_keys: dict[str, tuple[str, str]],
    release_kind: str,
    *,
    check_files: bool = True,
) -> None:
    """Check each signer's key ID and algorithm against the pinned keys and, with
    `check_files`, that its key file holds the pinned key. Without it (a
    validation-only run that never signs) no key file needs to exist."""
    if not signers:
        raise ValueError(f"{release_kind} release signing requires at least one signing key")
    if len({signer.key_id for signer in signers}) != len(signers):
        raise ValueError("each signing key ID may sign only once")
    for signer in signers:
        expected = expected_keys.get(signer.key_id)
        if expected is None:
            raise ValueError(
                f"{release_kind} release signer does not accept key ID {signer.key_id}; "
                f"expected one of {', '.join(sorted(expected_keys))}"
            )
        algorithm, public_key = expected
        if signer.algorithm != algorithm:
            raise ValueError(f"key ID {signer.key_id} signs with {algorithm}, not {signer.algorithm}")
        if not check_files:
            continue
        if algorithm == ED25519_ALGORITHM:
            validate_key(
                signer.path, expected_public_key=public_key, release_kind=release_kind
            )
        else:
            validate_ssh_key(
                signer.path, expected_public_key=public_key, release_kind=release_kind
            )


def sshsig_sign(payload: bytes, public_key: pathlib.Path) -> bytes:
    """Sign through ssh-agent and return the de-armored SSHSIG blob.

    `ssh-keygen -Y sign -f <key>.pub` asks the agent holding the private half,
    so a smartcard may prompt for its PIN or a touch here.
    """
    result = subprocess.run(
        ["ssh-keygen", "-q", "-Y", "sign", "-f", str(public_key), "-n", SSHSIG_NAMESPACE],
        input=payload,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", errors="replace").strip()
        raise ValueError(f"ssh-keygen could not sign the update channel: {detail}")
    lines = result.stdout.decode("ascii", errors="replace").strip().splitlines()
    if (
        len(lines) < 3
        or lines[0] != "-----BEGIN SSH SIGNATURE-----"
        or lines[-1] != "-----END SSH SIGNATURE-----"
    ):
        raise ValueError("ssh-keygen returned an unexpected signature format")
    blob = base64.b64decode("".join(lines[1:-1]), validate=True)
    if not blob.startswith(b"SSHSIG"):
        raise ValueError("ssh-keygen returned an unexpected signature format")
    return blob


def validate_artifact_record(record: object, version: str) -> tuple[str, str]:
    if not isinstance(record, dict):
        raise ValueError("release manifest contains a malformed artifact record")
    kind = record.get("kind")
    target = record.get("target")
    if kind not in {"archive", "debian"} or not isinstance(target, str):
        raise ValueError("release manifest contains an unsupported artifact identity")
    expected_fields = {
        "schema_version",
        "kind",
        "name",
        "version",
        "target",
        "format",
        "sha256",
        "size",
        "contents",
    }
    if kind == "archive":
        expected_fields.add("top_level_directory")
    else:
        expected_fields.update({"package_version", "architecture"})
    if set(record) != expected_fields:
        raise ValueError(f"release manifest {kind} record has an unexpected schema")
    if record["schema_version"] != 1 or record["version"] != version:
        raise ValueError("release manifest artifact version or schema mismatch")
    name = record["name"]
    digest = record["sha256"]
    size = record["size"]
    contents = record["contents"]
    if (
        not isinstance(name, str)
        or pathlib.PurePath(name).name != name
        or not isinstance(digest, str)
        or not re.fullmatch(r"[0-9a-f]{64}", digest)
        or not isinstance(size, int)
        or size <= 0
        or not isinstance(contents, list)
        or not all(isinstance(path, str) and path for path in contents)
        or contents != sorted(set(contents))
    ):
        raise ValueError("release manifest contains invalid artifact integrity metadata")
    if kind == "archive":
        expected_format = update_channel.target_formats(version).get(target)
        if (
            record["format"] != expected_format
            or record["top_level_directory"] != f"vulcan-{version}-{target}"
        ):
            raise ValueError(f"release archive layout mismatch for {target}")
    else:
        expected_architecture = DEBIAN_TARGETS.get(target)
        if (
            record["format"] != "deb"
            or record["architecture"] != expected_architecture
            or record["package_version"] != debian_version(version)
        ):
            raise ValueError(f"release Debian metadata mismatch for {target}")
    return kind, target


def validate_downloaded_release(
    directory: pathlib.Path,
    release: dict,
    source_commit: str,
    repo: str,
    *,
    tag: str = ROLLING_TAG,
    channel: str = "main",
    prerelease: bool = True,
    release_kind: str = "rolling",
    descriptor_name: str = CANONICAL_DESCRIPTOR,
) -> ValidatedRelease:
    inventory = validate_release_snapshot(
        release,
        source_commit,
        tag=tag,
        prerelease=prerelease,
        release_kind=release_kind,
    )
    downloaded = {path.name: path for path in directory.iterdir() if path.is_file()}
    if set(downloaded) != set(inventory):
        raise ValueError("downloaded files do not match the release asset inventory")
    for name, (_, expected_size, _, _) in inventory.items():
        if downloaded[name].stat().st_size != expected_size:
            raise ValueError(f"downloaded release asset size mismatch for {name}")

    logical_assets = {
        (label or name): downloaded[name]
        for name, (_, _, _, label) in inventory.items()
    }

    manifests = sorted(directory.glob("vulcan-*-manifest.json"))
    if len(manifests) > 1:
        raise ValueError(
            f"{release_kind} release carries more than one Vulcan manifest: "
            + ", ".join(path.name for path in manifests)
        )
    if not manifests:
        raise ValueError(f"{release_kind} release must contain exactly one Vulcan manifest")
    manifest_path = manifests[0]
    manifest = load_json(manifest_path, "release manifest")
    if set(manifest) != {"schema_version", "product", "version", "artifacts"}:
        raise ValueError("release manifest has an unexpected schema")
    if manifest["schema_version"] != 1 or manifest["product"] != "vulcan":
        raise ValueError("release manifest has an unsupported identity")
    version = manifest["version"]
    if not isinstance(version, str) or manifest_path.name != f"vulcan-{version}-manifest.json":
        raise ValueError("release manifest filename and version do not match")
    if channel == "main":
        version_match = ROLLING_VERSION.fullmatch(version)
        if version_match is None or version_match.group(1) != source_commit[:8]:
            raise ValueError("release version does not identify the rolling source commit")
    elif channel == "stable":
        if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) or tag != f"v{version}":
            raise ValueError("stable release version and version tag do not match")
    else:
        raise ValueError(f"unsupported signing channel {channel}")
    if manifest_path.read_bytes() != canonical_pretty(manifest):
        raise ValueError("release manifest is not in canonical serialized form")
    artifacts = manifest["artifacts"]
    if not isinstance(artifacts, list) or not all(
        isinstance(record, dict) for record in artifacts
    ):
        raise ValueError("release manifest artifact list is malformed")
    validated_identities = [
        validate_artifact_record(record, version) for record in artifacts
    ]
    if [record["name"] for record in artifacts] != sorted(
        record["name"] for record in artifacts
    ):
        raise ValueError("release manifest artifact order is not canonical")
    identities = set(validated_identities)
    expected_identities = {
        ("archive", target) for target in update_channel.target_formats(version)
    } | {("debian", target) for target in DEBIAN_TARGETS}
    if identities != expected_identities or len(artifacts) != len(expected_identities):
        raise ValueError("release manifest does not contain the exact supported artifact set")
    for record in artifacts:
        artifact = logical_assets.get(record["name"])
        if (
            artifact is None
            or artifact.stat().st_size != record["size"]
            or sha256(artifact) != record["sha256"]
        ):
            raise ValueError(f"release artifact integrity mismatch for {record['name']}")
    expected_checksums = "".join(
        f"{record['sha256']}  {record['name']}\n" for record in artifacts
    ).encode("ascii")
    checksums = logical_assets.get("SHA256SUMS")
    if checksums is None or checksums.read_bytes() != expected_checksums:
        raise ValueError("SHA256SUMS does not exactly match the canonical manifest")

    descriptor = logical_assets.get(descriptor_name)
    if descriptor is None:
        raise ValueError(f"{release_kind} release is missing {descriptor_name}")
    envelope = load_json(descriptor, "update-channel envelope")
    if set(envelope) != {"schema_version", "payload", "signatures"}:
        raise ValueError("update-channel envelope has an unexpected schema")
    if envelope["schema_version"] != 1 or not isinstance(envelope["signatures"], list):
        raise ValueError("update-channel envelope has an unsupported identity")
    try:
        payload_bytes = base64.b64decode(envelope["payload"], validate=True)
        payload = json.loads(payload_bytes)
    except (TypeError, ValueError, json.JSONDecodeError) as error:
        raise ValueError("update-channel envelope contains an invalid payload") from error
    if not isinstance(payload, dict) or payload_bytes != update_channel.canonical_payload(payload):
        raise ValueError("update-channel payload is not canonical JSON")
    payload_source_commit = payload.get("source_commit")
    if payload_source_commit != source_commit:
        raise ValueError("update-channel source commit does not match the release source")
    base_url = f"https://github.com/{repo}/releases/download/{tag}"
    expected_payload = {
        "schema_version": 1,
        "product": "vulcan",
        "channel": channel,
        "version": version,
        "source_commit": source_commit,
        "published_at": payload.get("published_at"),
        "prerelease": prerelease,
        "artifacts": [
            {
                "target": record["target"],
                "kind": "archive",
                "format": record["format"],
                "url": f"{base_url}/{record['name']}",
                "sha256": record["sha256"],
                "size": record["size"],
                "top_level_directory": record["top_level_directory"],
            }
            for record in sorted(
                (record for record in artifacts if record["kind"] == "archive"),
                key=lambda record: record["target"],
            )
        ],
    }
    published_at = expected_payload["published_at"]
    if (
        not isinstance(published_at, str)
        or update_channel.normalize_timestamp(published_at) != published_at
        or payload != expected_payload
    ):
        raise ValueError("update-channel payload does not match the validated release")
    return ValidatedRelease(
        version=version,
        source_commit=payload_source_commit,
        published_at=published_at,
        payload=payload_bytes,
        descriptor=descriptor,
        artifacts=tuple(artifacts),
    )


def signed_envelope(payload: bytes, signers: list[Signer]) -> bytes:
    signatures = []
    for signer in signers:
        if signer.algorithm == ED25519_ALGORITHM:
            signature = update_channel.sign_payload(payload, signer.path)
        elif signer.algorithm == SSHSIG_ALGORITHM:
            signature = sshsig_sign(payload, signer.path)
        else:
            raise ValueError(f"unsupported signing algorithm {signer.algorithm}")
        signatures.append(
            {
                "algorithm": signer.algorithm,
                "key_id": signer.key_id,
                "signature": base64.b64encode(signature).decode("ascii"),
            }
        )
    envelope = {
        "schema_version": 1,
        "payload": base64.b64encode(payload).decode("ascii"),
        "signatures": signatures,
    }
    return canonical_pretty(envelope)


def already_signed_descriptor(
    descriptor: pathlib.Path,
    source_commit: str,
    signers: list[Signer],
    *,
    channel: str = "main",
    prerelease: bool = True,
    release_kind: str = "rolling",
) -> ValidatedRelease | None:
    envelope = load_json(descriptor, "update-channel envelope")
    if set(envelope) != {"schema_version", "payload", "signatures"}:
        raise ValueError("update-channel envelope has an unexpected schema")
    signatures = envelope.get("signatures")
    if envelope.get("schema_version") != 1 or not isinstance(signatures, list):
        raise ValueError("update-channel envelope has an unsupported identity")
    if not signatures:
        return None
    try:
        payload_bytes = base64.b64decode(envelope["payload"], validate=True)
        payload = json.loads(payload_bytes)
    except (TypeError, ValueError, json.JSONDecodeError) as error:
        raise ValueError("update-channel envelope contains an invalid payload") from error
    if (
        not isinstance(payload, dict)
        or payload_bytes != update_channel.canonical_payload(payload)
        or payload.get("schema_version") != 1
        or payload.get("product") != "vulcan"
        or payload.get("channel") != channel
        or payload.get("prerelease") is not prerelease
        or payload.get("source_commit") != source_commit
        or not isinstance(payload.get("version"), str)
        or not isinstance(payload.get("published_at"), str)
    ):
        raise ValueError(
            f"signed update-channel payload does not identify the {release_kind} release"
        )
    if descriptor.read_bytes() != signed_envelope(payload_bytes, signers):
        raise ValueError("refusing an update descriptor with unexpected signatures")
    return ValidatedRelease(
        version=payload["version"],
        source_commit=payload["source_commit"],
        published_at=payload["published_at"],
        payload=payload_bytes,
        descriptor=descriptor,
    )


SPKI_ED25519_PREFIX = bytes.fromhex("302a300506032b6570032100")


def verify_ed25519(payload: bytes, signature: bytes, public_key: str) -> bool:
    raw = base64.b64decode(public_key, validate=True)
    der = SPKI_ED25519_PREFIX + raw
    pem = (
        "-----BEGIN PUBLIC KEY-----\n"
        + base64.b64encode(der).decode("ascii")
        + "\n-----END PUBLIC KEY-----\n"
    )
    with tempfile.TemporaryDirectory(prefix="vulcan-verify-") as directory:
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
    with tempfile.TemporaryDirectory(prefix="vulcan-verify-") as directory:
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
                "-n", SSHSIG_NAMESPACE, "-s", str(root / "signature"),
            ],
            input=payload,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    return result.returncode == 0


def verify_descriptor_signatures(
    descriptor: pathlib.Path, expected_keys: dict[str, tuple[str, str]]
) -> tuple[bytes, list[str]]:
    """Return the payload and signing key IDs of a descriptor every signature of
    which is valid and from one of `expected_keys`; at least one is required."""
    envelope = load_json(descriptor, "update-channel envelope")
    signatures = envelope.get("signatures")
    if not isinstance(signatures, list) or not signatures:
        raise ValueError("the update descriptor is not signed yet")
    try:
        payload = base64.b64decode(envelope["payload"], validate=True)
    except (KeyError, TypeError, ValueError) as error:
        raise ValueError("the update descriptor has an invalid payload") from error
    key_ids = []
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
        verify = verify_ed25519 if key[0] == ED25519_ALGORITHM else verify_sshsig
        if not verify(payload, signature, key[1]):
            raise ValueError(f"the update descriptor's {entry['key_id']} signature is invalid")
        key_ids.append(entry["key_id"])
    return payload, key_ids


def verified_descriptor_commit(
    descriptor: pathlib.Path, expected_keys: dict[str, tuple[str, str]]
) -> str:
    """Return the source commit of a descriptor every signature of which is
    valid and from one of `expected_keys`; at least one signature is required."""
    payload, _ = verify_descriptor_signatures(descriptor, expected_keys)
    commit = json.loads(payload).get("source_commit")
    if not isinstance(commit, str):
        raise ValueError("the update descriptor names no source commit")
    return commit


def descriptor_source_commit(descriptor: pathlib.Path) -> str | None:
    """Return the source commit an envelope names, without trusting it."""
    try:
        envelope = load_json(descriptor, "update-channel envelope")
        payload = json.loads(base64.b64decode(envelope["payload"], validate=True))
    except (KeyError, TypeError, ValueError):
        return None
    commit = payload.get("source_commit") if isinstance(payload, dict) else None
    return commit if isinstance(commit, str) else None


def public_descriptor_url(repo: str, tag: str) -> str:
    return f"https://github.com/{repo}/releases/download/{tag}/{CANONICAL_DESCRIPTOR}"


def latest_descriptor_url(repo: str) -> str:
    return f"https://github.com/{repo}/releases/latest/download/{CANONICAL_DESCRIPTOR}"


STABLE_TAG = re.compile(r"^v([0-9]+)\.([0-9]+)\.([0-9]+)$")


def should_promote(candidate_tag: str, latest_tag: str | None) -> bool:
    """Promote a signed stable release unless a newer one is already latest.

    Re-signing an older tag must never move `releases/latest` backwards.
    """
    candidate = STABLE_TAG.fullmatch(candidate_tag)
    if candidate is None:
        raise ValueError(f"cannot promote non-stable tag {candidate_tag}")
    if latest_tag is None:
        return True
    latest = STABLE_TAG.fullmatch(latest_tag)
    if latest is None:
        return True
    return tuple(map(int, candidate.groups())) >= tuple(map(int, latest.groups()))


def fetch_latest_tag(repo: str) -> str | None:
    try:
        release = gh_json(["api", f"repos/{repo}/releases/latest"])
    except ValueError as error:
        if "Not Found" in str(error) or "404" in str(error):
            return None
        raise
    tag = release.get("tag_name") if isinstance(release, dict) else None
    return tag if isinstance(tag, str) else None


def promote_signed_release(repo: str, tag: str, github: GitHub | None = None) -> bool:
    """Mark a signed stable release as latest; return whether it now is."""
    github = github or GitHub(repo)
    latest = github.latest_tag()
    if latest == tag:
        return True
    if not should_promote(tag, latest):
        return False
    github.mark_latest(tag)
    return True


def fetch_public(url: str) -> bytes | None:
    request = urllib.request.Request(url, headers={"User-Agent": "vulcan-release-signer"})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.read(1024 * 1024 + 1)
    except (urllib.error.URLError, TimeoutError, OSError):
        return None


def await_public_descriptor(
    url: str,
    expected: bytes,
    *,
    fetch: Callable[[str], bytes | None] = fetch_public,
    sleep: Callable[[float], None] = time.sleep,
    clock: Callable[[], float] = time.monotonic,
    timeout: float = PUBLIC_PROPAGATION_TIMEOUT_SECONDS,
    interval: float = PUBLIC_PROPAGATION_INTERVAL_SECONDS,
) -> float:
    """Poll the client-facing URL until it serves exactly the signed bytes.

    The API readback proves the asset exists; this proves GitHub's public
    download path resolves to it, as seen from this machine's CDN edge.
    Clients behind other edges can briefly lag further, which is safe
    because the previous signed descriptor and its archives remain valid.
    """
    started = clock()
    while True:
        if fetch(url) == expected:
            return clock() - started
        elapsed = clock() - started
        if elapsed >= timeout:
            raise ValueError(
                f"signed descriptor was uploaded, but {url} still did not serve it after "
                f"{int(elapsed)}s; clients may see a stale descriptor until GitHub converges"
            )
        sleep(min(interval, max(timeout - elapsed, 0)))


def delete_asset(repo: str, tag: str, name: str) -> None:
    run(["gh", "release", "delete-asset", tag, name, "--repo", repo, "--yes"])


def release_snapshot(
    release: dict,
    tag_commit: str,
    *,
    tag: str = ROLLING_TAG,
    prerelease: bool = True,
    release_kind: str = "rolling",
) -> tuple[int, str, dict]:
    return (
        release["id"],
        tag_commit,
        validate_release_snapshot(
            release,
            tag_commit,
            tag=tag,
            prerelease=prerelease,
            release_kind=release_kind,
        ),
    )


def fetch_release(
    repo: str,
    tag_name: str = ROLLING_TAG,
    *,
    prerelease: bool = True,
    release_kind: str = "rolling",
) -> tuple[dict, str]:
    release = gh_json(["api", f"repos/{repo}/releases/tags/{tag_name}"])
    tag_ref = gh_json(["api", f"repos/{repo}/git/ref/tags/{tag_name}"])
    if not isinstance(release, dict) or not isinstance(tag_ref, dict):
        raise ValueError("GitHub returned malformed release or tag data")
    tag_object = tag_ref.get("object")
    if not isinstance(tag_object, dict):
        raise ValueError(f"GitHub did not resolve the {release_kind} tag to a commit")
    sha = tag_object.get("sha")
    object_type = tag_object.get("type")
    if object_type == "tag" and isinstance(sha, str):
        annotated = gh_json(["api", f"repos/{repo}/git/tags/{sha}"])
        if not isinstance(annotated, dict) or not isinstance(annotated.get("object"), dict):
            raise ValueError("GitHub returned malformed annotated tag data")
        sha = annotated["object"].get("sha")
        object_type = annotated["object"].get("type")
    if object_type != "commit" or not isinstance(sha, str):
        raise ValueError(f"{release_kind} tag does not point to a Git commit")
    validate_release_snapshot(
        release,
        sha,
        tag=tag_name,
        prerelease=prerelease,
        release_kind=release_kind,
    )
    return release, sha


def fetch_runs(repo: str, workflow: str, source_commit: str) -> object:
    return gh_json(
        [
            "run",
            "list",
            "--repo",
            repo,
            "--workflow",
            workflow,
            "--commit",
            source_commit,
            "--limit",
            "30",
            "--json",
            "conclusion,event,headBranch,headSha,status,url",
        ]
    )


class GitHub:
    """Every GitHub call the signers make, so tests can substitute a fake.

    Reads go through the module-level helpers (`fetch_release`, `fetch_runs`,
    `fetch_latest_tag`), which keep their existing callers and tests.
    """

    def __init__(self, repo: str) -> None:
        self.repo = repo

    def release(self, tag: str, *, prerelease: bool, release_kind: str) -> tuple[dict, str]:
        return fetch_release(self.repo, tag, prerelease=prerelease, release_kind=release_kind)

    def tag_ref(self, tag: str) -> dict:
        """The object `refs/tags/<tag>` names: an annotated tag or a commit."""
        ref = gh_json(["api", f"repos/{self.repo}/git/ref/tags/{tag}"])
        target = ref.get("object") if isinstance(ref, dict) else None
        if not isinstance(target, dict):
            raise ValueError(f"GitHub returned malformed data for tag {tag}")
        return target

    def runs(self, workflow: str, commit: str) -> object:
        return fetch_runs(self.repo, workflow, commit)

    def download(self, tag: str, directory: pathlib.Path, pattern: str | None = None) -> None:
        arguments = ["gh", "release", "download", tag, "--repo", self.repo]
        if pattern is not None:
            arguments += ["--pattern", pattern]
        run([*arguments, "--dir", str(directory)])

    def upload(self, tag: str, path: pathlib.Path) -> None:
        run(["gh", "release", "upload", tag, str(path), "--repo", self.repo, "--clobber"])

    def delete_asset(self, tag: str, name: str) -> None:
        delete_asset(self.repo, tag, name)

    def latest_tag(self) -> str | None:
        return fetch_latest_tag(self.repo)

    def mark_latest(self, tag: str) -> None:
        run(["gh", "release", "edit", tag, "--repo", self.repo, "--latest"])

    def dispatch(self, workflow: str, *, ref: str, inputs: dict[str, str]) -> None:
        fields = [item for key, value in inputs.items() for item in ("-f", f"{key}={value}")]
        run(["gh", "workflow", "run", workflow, "--repo", self.repo, "--ref", ref, *fields])

    def annotated_tag(self, sha: str) -> dict:
        """The annotated tag object `sha`: its `tag` name and the `object` it names."""
        tag = gh_json(["api", f"repos/{self.repo}/git/tags/{sha}"])
        if not isinstance(tag, dict):
            raise ValueError(f"GitHub returned malformed data for tag object {sha}")
        return tag

    def git_commit(self, sha: str) -> dict:
        """The Git commit `sha`: its `message` and `parents`."""
        commit = gh_json(["api", f"repos/{self.repo}/git/commits/{sha}"])
        if not isinstance(commit, dict):
            raise ValueError(f"GitHub returned malformed data for commit {sha}")
        return commit

    def commits(self, ref: str, page: int) -> list:
        """One page (from 1) of the commits reachable from `ref`, newest first;
        each entry carries its `sha` and its `parents`."""
        commits = gh_json(
            ["api", f"repos/{self.repo}/commits?sha={ref}&per_page=100&page={page}"]
        )
        if not isinstance(commits, list):
            raise ValueError(f"GitHub returned malformed commit history for {ref}")
        return commits


class Approval(NamedTuple):
    """The operator boundary of an approval-gated (stable) signing run.

    With an approval, existing signatures are verified against the pinned keys
    instead of being re-signed and compared, so an already-signed release needs
    neither the signing key nor the prompt; the signer is called once, after
    the prompt and the race recheck; and the report carries the post-signing
    checks.
    """

    # Shows the summary and, unless it is a dry run, asks; True proceeds.
    confirm: Callable[[dict, bool], bool]
    # Raises unless clients of `version` trust at least one of `key_ids`.
    check_key_ids: Callable[[list[str], str], None]
    # Starts downstream publication once the tag is `latest`; returns its report.
    on_latest: Callable[[], dict] | None = None
    # Builds the summary `confirm` receives from the validated release, the tag
    # and the current `latest` tag; `release_summary` by default.
    summarize: Callable[[ValidatedRelease, str, str | None], dict] | None = None


def required_source_commit(
    tag_commit: str,
    expected_commit: str | None,
    *,
    tag_is_source: bool,
    release_kind: str,
) -> str:
    if tag_is_source:
        if expected_commit and tag_commit != expected_commit:
            raise ValueError(f"{release_kind} tag does not match --expected-commit")
        return tag_commit
    if not expected_commit or not re.fullmatch(r"[0-9a-f]{40}", expected_commit):
        raise ValueError(f"{release_kind} signing requires an explicit full --expected-commit")
    return expected_commit


def artifact_hashes(validated: ValidatedRelease) -> dict[str, str]:
    return {record["name"]: record["sha256"] for record in validated.artifacts}


def release_summary(
    validated: ValidatedRelease, tag: str, latest_tag: str | None
) -> dict:
    archives = [record for record in validated.artifacts if record["kind"] == "archive"]
    linux = next(
        (record for record in archives if record["target"] == "x86_64-unknown-linux-gnu"),
        None,
    )
    return {
        "tag": tag,
        "source_commit": validated.source_commit,
        "version": validated.version,
        "archive_count": len(archives),
        "linux_x86_64_sha256": linux["sha256"] if linux else None,
        "latest_tag": latest_tag,
    }


def sign_published_release(
    repo: str,
    signers: list[Signer],
    expected_commit: str | None,
    dry_run: bool,
    *,
    tag: str,
    channel: str,
    prerelease: bool,
    release_kind: str,
    expected_keys: dict[str, tuple[str, str]],
    required_runs: list[tuple[str, str, str | None, str]],
    fast_already_signed: bool,
    tag_is_source: bool,
    staged_descriptor: bool = False,
    promote_latest: bool = False,
    await_public: Callable[[str, bytes], float] = await_public_descriptor,
    run_commits: dict[str, str] | None = None,
    github: GitHub | None = None,
    approval: Approval | None = None,
    sign: Callable[[bytes, list[Signer]], bytes] = signed_envelope,
    check_signer_files: bool = True,
) -> dict:
    """Validate, (with an approval) summarize and ask, recheck, sign, upload.

    Without an approval this is the unattended rolling flow, unchanged: an
    existing signature is detected by re-signing and comparing bytes.
    `check_signer_files=False` is only for dry runs that never sign.
    """
    if not check_signer_files and not dry_run:
        raise ValueError("signing requires checked signing key files")
    github = github or GitHub(repo)

    def report(action: str, validated: ValidatedRelease, **extra: object) -> dict:
        return {
            "action": action,
            "repo": repo,
            "tag": tag,
            "version": validated.version,
            "source_commit": validated.source_commit,
            "key_ids": key_ids,
            "dry_run": dry_run,
            **extra,
        }

    def publish_signed(signed: bytes) -> dict:
        """Promote if asked, start downstream publication, await the public URL."""
        details: dict = {}
        if approval is not None:
            details["package_publication"] = None
        # Stable releases are created without `latest` so the channel URL never
        # resolves to an unsigned descriptor; promotion follows the signature.
        if promote_latest and promote_signed_release(repo, tag, github):
            url = latest_descriptor_url(repo)
            # Publishers read `latest` through the API, so they start before the
            # CDN converges and a propagation timeout cannot skip them.
            if approval is not None and approval.on_latest is not None:
                details["package_publication"] = approval.on_latest()
        else:
            url = public_descriptor_url(repo, tag)
        if approval is None:
            details["public_propagation_seconds"] = await_public(url, signed)
            return details
        try:
            details["public_propagation_seconds"] = await_public(url, signed)
        except ValueError as error:
            details["public_propagation_seconds"] = None
            details["public_propagation_error"] = str(error)
        details["latest_tag"] = github.latest_tag()
        return details

    # Validate -------------------------------------------------------------
    validate_signers(signers, expected_keys, release_kind, check_files=check_signer_files)
    key_ids = [signer.key_id for signer in signers]
    release, tag_commit = github.release(tag, prerelease=prerelease, release_kind=release_kind)
    source_commit = required_source_commit(
        tag_commit, expected_commit, tag_is_source=tag_is_source, release_kind=release_kind
    )
    for workflow_file, workflow_label, required_event, expected_branch in required_runs:
        # A required run can name a later commit than the one it built (the
        # rolling gate walks back to the newest commit with green CI).
        run_commit = (run_commits or {}).get(workflow_file, source_commit)
        validate_successful_runs(
            github.runs(workflow_file, run_commit),
            run_commit,
            workflow=workflow_label,
            required_event=required_event,
            expected_head_branch=expected_branch,
        )
    before = release_snapshot(
        release,
        tag_commit,
        tag=tag,
        prerelease=prerelease,
        release_kind=release_kind,
    )
    inventory = before[2]
    staged_present = any(
        STAGED_DESCRIPTOR in (name, label) for name, (_, _, _, label) in inventory.items()
    )
    canonical_present = any(
        CANONICAL_DESCRIPTOR in (name, label) for name, (_, _, _, label) in inventory.items()
    )
    existing = None
    # The probe re-signs to compare bytes; skip it where its answer is unused
    # so a hardware signer is only asked once per run.
    if approval is None and fast_already_signed and (canonical_present or not staged_descriptor):
        with tempfile.TemporaryDirectory(prefix=f"vulcan-{channel}-probe-") as probe:
            github.download(tag, pathlib.Path(probe), CANONICAL_DESCRIPTOR)
            probed = pathlib.Path(probe, CANONICAL_DESCRIPTOR)
            # In the staged layout the canonical descriptor normally still
            # names the previous build; it is replaced, not validated, here.
            if not staged_descriptor or descriptor_source_commit(probed) == source_commit:
                existing = already_signed_descriptor(
                    probed,
                    source_commit,
                    signers,
                    channel=channel,
                    prerelease=prerelease,
                    release_kind=release_kind,
                )
    if existing is not None:
        if staged_descriptor and staged_present and not dry_run:
            # A previous run published the signature but stopped before
            # removing the staged envelope. Never touch a newer build's one.
            with tempfile.TemporaryDirectory(prefix=f"vulcan-{channel}-staged-") as staged:
                github.download(tag, pathlib.Path(staged), STAGED_DESCRIPTOR)
                staged_commit = descriptor_source_commit(pathlib.Path(staged, STAGED_DESCRIPTOR))
            if staged_commit == source_commit:
                github.delete_asset(tag, STAGED_DESCRIPTOR)
        return report("already_signed", existing)
    with tempfile.TemporaryDirectory(prefix=f"vulcan-{channel}-sign-") as temporary:
        directory = pathlib.Path(temporary)
        github.download(tag, directory)
        validated = validate_downloaded_release(
            directory,
            release,
            source_commit,
            repo,
            tag=tag,
            channel=channel,
            prerelease=prerelease,
            release_kind=release_kind,
            descriptor_name=STAGED_DESCRIPTOR if staged_descriptor else CANONICAL_DESCRIPTOR,
        )
        current = validated.descriptor.read_bytes()
        envelope = load_json(validated.descriptor, "update-channel envelope")
        signed = None
        if approval is None:
            signed = sign(validated.payload, signers)
            if current == signed:
                # Repairs a run that signed but stopped before promotion.
                published = (
                    publish_signed(signed)
                    if promote_latest and not dry_run
                    else {"public_propagation_seconds": None}
                )
                return report("already_signed", validated, **published)
        if envelope["signatures"]:
            if approval is None:
                raise ValueError("refusing to replace an unexpected signed update descriptor")
            return approved_already_signed(
                validated, current, envelope, expected_keys, approval, report, publish_signed,
                dry_run=dry_run, promote_latest=promote_latest,
            )
        if current != canonical_pretty(envelope):
            raise ValueError("unsigned update-channel envelope is not canonical")

        # Summary and prompt -----------------------------------------------
        details: dict = {}
        if approval is not None:
            summarize = approval.summarize or release_summary
            summary = summarize(validated, tag, github.latest_tag())
            proceed = approval.confirm(summary, dry_run)
            if not dry_run and not proceed:
                raise ValueError(f"signing {tag} was declined; nothing was signed or published")
            details = {
                "latest_tag": summary["latest_tag"],
                "artifacts": artifact_hashes(validated),
            }
        if dry_run:
            return report("would_sign", validated, public_propagation_seconds=None, **details)

        # Recheck: the prompt widens the window this guards ----------------
        latest_release, latest_commit = github.release(
            tag, prerelease=prerelease, release_kind=release_kind
        )
        if (
            release_snapshot(
                latest_release,
                latest_commit,
                tag=tag,
                prerelease=prerelease,
                release_kind=release_kind,
            )
            != before
        ):
            raise ValueError(f"{release_kind} release changed while it was being validated")

        # Sign ---------------------------------------------------------------
        if signed is None:
            signed = sign(validated.payload, signers)

        # Upload -------------------------------------------------------------
        # gh names the uploaded asset after the file, so the signed bytes
        # always land under the canonical client-facing name.
        upload_directory = directory / "signed"
        upload_directory.mkdir()
        upload = upload_directory / CANONICAL_DESCRIPTOR
        upload.write_bytes(signed)
        github.upload(tag, upload)
        with tempfile.TemporaryDirectory(prefix=f"vulcan-{channel}-readback-") as readback:
            github.download(tag, pathlib.Path(readback), CANONICAL_DESCRIPTOR)
            if pathlib.Path(readback, CANONICAL_DESCRIPTOR).read_bytes() != signed:
                raise ValueError("signed descriptor readback did not match uploaded bytes")
        if staged_descriptor:
            github.delete_asset(tag, STAGED_DESCRIPTOR)
        published = publish_signed(signed)
        if approval is not None:
            published["signature_key_ids"] = [
                entry["key_id"] for entry in json.loads(signed)["signatures"]
            ]
            published["artifacts"] = details["artifacts"]
    return report("signed", validated, **published)


def approved_already_signed(
    validated: ValidatedRelease,
    current: bytes,
    envelope: dict,
    expected_keys: dict[str, tuple[str, str]],
    approval: Approval,
    report: Callable[..., dict],
    publish_signed: Callable[[bytes], dict],
    *,
    dry_run: bool,
    promote_latest: bool,
) -> dict:
    """Accept an existing signature only if it verifies against the pinned keys.

    No key and no prompt are needed, so this also repairs a run that signed
    but stopped before promotion.
    """
    if current != canonical_pretty(envelope):
        raise ValueError("signed update-channel envelope is not canonical")
    try:
        payload, signature_key_ids = verify_descriptor_signatures(
            validated.descriptor, expected_keys
        )
    except ValueError as error:
        raise ValueError(
            f"refusing to replace an unexpected signed update descriptor: {error}"
        ) from error
    if payload != validated.payload:
        raise ValueError("signed update-channel payload does not match the validated release")
    if len(set(signature_key_ids)) != len(signature_key_ids):
        raise ValueError("the update descriptor carries two signatures from one key")
    approval.check_key_ids(signature_key_ids, validated.version)
    details: dict = {
        "signature_key_ids": signature_key_ids,
        "artifacts": artifact_hashes(validated),
    }
    if promote_latest and not dry_run:
        details.update(publish_signed(current))
    else:
        details["public_propagation_seconds"] = None
        details["package_publication"] = None
    return report("already_signed", validated, **details)


def sign_rolling_release(
    repo: str,
    signing_key: pathlib.Path,
    key_id: str,
    expected_commit: str,
    dry_run: bool,
    rolling_run_commit: str | None = None,
) -> dict:
    if not expected_commit or not re.fullmatch(r"[0-9a-f]{40}", expected_commit):
        raise ValueError(
            "rolling release signing requires an explicit full --expected-commit"
        )
    if rolling_run_commit is not None and not re.fullmatch(r"[0-9a-f]{40}", rolling_run_commit):
        raise ValueError("--rolling-run-commit must be a full commit ID")
    return sign_published_release(
        repo,
        [Signer(key_id, ED25519_ALGORITHM, signing_key)],
        expected_commit,
        dry_run,
        tag=ROLLING_TAG,
        channel="main",
        prerelease=True,
        release_kind="rolling",
        expected_keys={MAIN_KEY_ID: (ED25519_ALGORITHM, MAIN_PUBLIC_KEY)},
        required_runs=[
            ("CI", "CI", "push", "main"),
            ("rolling-release.yml", "rolling release", None, "main"),
        ],
        fast_already_signed=True,
        tag_is_source=False,
        staged_descriptor=True,
        run_commits={"rolling-release.yml": rolling_run_commit or expected_commit},
    )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", default="tionis/vulcan")
    parser.add_argument("--signing-key", required=True, type=pathlib.Path)
    parser.add_argument("--key-id", default=MAIN_KEY_ID)
    parser.add_argument("--expected-commit", required=True)
    parser.add_argument(
        "--rolling-run-commit",
        help="head commit of the successful rolling release run that built the expected"
        " commit, when the gate selected an older one (default: the expected commit)",
    )
    parser.add_argument("--dry-run", action="store_true")
    arguments = parser.parse_args()
    try:
        report = sign_rolling_release(
            arguments.repo,
            arguments.signing_key.expanduser().resolve(),
            arguments.key_id,
            arguments.expected_commit,
            arguments.dry_run,
            arguments.rolling_run_commit,
        )
    except ValueError as error:
        parser.exit(1, f"error: {error}\n")
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
