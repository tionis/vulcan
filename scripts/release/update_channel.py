#!/usr/bin/env python3
"""Render the signed, forge-neutral Vulcan update-channel envelope."""

from __future__ import annotations

import argparse
import base64
import datetime
import json
import pathlib
import re
import subprocess
import tempfile

# Clients only ever read the canonical name. The rolling build publishes its
# checksum-only envelope under the staged name so an unsigned descriptor never
# replaces the signed one that clients (and GitHub's download caches) serve.
CANONICAL_DESCRIPTOR = "vulcan-update-channel.json"
STAGED_DESCRIPTOR = "vulcan-update-channel.unsigned.json"

TARGET_FORMATS = {
    "aarch64-linux-android": "tar.gz",
    "aarch64-apple-darwin": "tar.gz",
    "aarch64-unknown-linux-gnu": "tar.gz",
    "aarch64-unknown-linux-musl": "tar.gz",
    "x86_64-apple-darwin": "tar.gz",
    "x86_64-pc-windows-msvc": "zip",
    "x86_64-unknown-linux-gnu": "tar.gz",
    "x86_64-unknown-linux-musl": "tar.gz",
}

# Targets added later, by the first X.Y.Z that publishes them. Older releases
# keep their smaller set, so revalidating an earlier stable release (the
# scheduled Apt repository run) still passes.
TARGETS_SINCE = {
    "aarch64-unknown-linux-musl": (0, 6, 2),
    "x86_64-unknown-linux-musl": (0, 6, 2),
}


def target_formats(version: str) -> dict[str, str]:
    """The portable archive targets a release of `version` must publish."""
    match = re.match(r"([0-9]+)\.([0-9]+)\.([0-9]+)", version)
    if match is None:
        raise ValueError(f"release version is not X.Y.Z-based: {version}")
    base = tuple(int(part) for part in match.groups())
    return {
        target: archive_format
        for target, archive_format in TARGET_FORMATS.items()
        if base >= TARGETS_SINCE.get(target, (0, 0, 0))
    }


def canonical_payload(payload: dict) -> bytes:
    return json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")


def sign_payload(payload: bytes, signing_key: pathlib.Path) -> bytes:
    with tempfile.NamedTemporaryFile() as payload_file:
        payload_file.write(payload)
        payload_file.flush()
        result = subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-sign",
                "-rawin",
                "-inkey",
                str(signing_key),
                "-in",
                payload_file.name,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    if result.returncode != 0:
        raise ValueError(
            "OpenSSL could not sign the update channel: "
            + result.stderr.decode("utf-8", errors="replace").strip()
        )
    return result.stdout


def normalize_timestamp(value: str) -> str:
    parsed = datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("published-at must include a timezone")
    return parsed.astimezone(datetime.timezone.utc).isoformat(timespec="seconds").replace(
        "+00:00", "Z"
    )


def generate(
    manifest_path: pathlib.Path,
    channel: str,
    base_url: str,
    source_commit: str,
    published_at: str,
    output: pathlib.Path,
    signing_key: pathlib.Path | None = None,
    key_id: str | None = None,
    staged: bool = False,
) -> pathlib.Path:
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema_version") != 1 or manifest.get("product") != "vulcan":
        raise ValueError("unsupported release manifest")
    if staged and (signing_key is not None or key_id):
        raise ValueError("a staged update channel must be published unsigned")
    if channel not in {"stable", "main"}:
        raise ValueError(f"unsupported update channel: {channel}")
    if not base_url.startswith("https://"):
        raise ValueError("update artifact base URL must use HTTPS")
    version = manifest["version"]
    prerelease = "-" in version.split("+", 1)[0]
    if prerelease != (channel != "stable"):
        raise ValueError("manifest prerelease version does not match the update channel")
    if len(source_commit) != 40 or any(
        character not in "0123456789abcdefABCDEF" for character in source_commit
    ):
        raise ValueError("source commit must be a 40-character hexadecimal object id")
    archives = [
        artifact
        for artifact in manifest["artifacts"]
        if artifact.get("kind", "archive") == "archive"
    ]
    expected_formats = target_formats(version)
    if len(archives) != len(expected_formats):
        raise ValueError(
            f"update channels require exactly {len(expected_formats)} portable archives"
        )
    if {artifact["target"] for artifact in archives} != set(expected_formats):
        raise ValueError("update channel archive targets do not match the supported target set")
    artifacts = []
    for artifact in sorted(archives, key=lambda record: record["target"]):
        target = artifact["target"]
        if artifact["format"] != expected_formats[target]:
            raise ValueError(f"update archive format does not match target {target}")
        if artifact["top_level_directory"] != f"vulcan-{version}-{target}":
            raise ValueError(f"update archive layout does not match target {target}")
        artifacts.append(
            {
                "target": target,
                "kind": "archive",
                "format": artifact["format"],
                "url": f'{base_url.rstrip("/")}/{artifact["name"]}',
                "sha256": artifact["sha256"],
                "size": artifact["size"],
                "top_level_directory": artifact["top_level_directory"],
            }
        )
    payload = {
        "schema_version": 1,
        "product": "vulcan",
        "channel": channel,
        "version": version,
        "source_commit": source_commit.lower(),
        "published_at": normalize_timestamp(published_at),
        "prerelease": prerelease,
        "artifacts": artifacts,
    }
    payload_bytes = canonical_payload(payload)
    signatures = []
    if signing_key is not None:
        if not key_id:
            raise ValueError("key-id is required when signing an update channel")
        signatures.append(
            {
                "algorithm": "ed25519",
                "key_id": key_id,
                "signature": base64.b64encode(sign_payload(payload_bytes, signing_key)).decode(
                    "ascii"
                ),
            }
        )
    elif key_id:
        raise ValueError("signing-key is required when key-id is supplied")
    envelope = {
        "schema_version": 1,
        "payload": base64.b64encode(payload_bytes).decode("ascii"),
        "signatures": signatures,
    }
    output.mkdir(parents=True, exist_ok=True)
    destination = output / (STAGED_DESCRIPTOR if staged else CANONICAL_DESCRIPTOR)
    destination.write_text(
        json.dumps(envelope, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    return destination


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", required=True, type=pathlib.Path)
    parser.add_argument("--channel", required=True, choices=("stable", "main"))
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--published-at", required=True)
    parser.add_argument("--output", required=True, type=pathlib.Path)
    parser.add_argument("--signing-key", type=pathlib.Path)
    parser.add_argument("--key-id")
    parser.add_argument(
        "--staged",
        action="store_true",
        help=f"write the unsigned envelope as {STAGED_DESCRIPTOR} for a later signing handoff",
    )
    arguments = parser.parse_args()
    destination = generate(
        arguments.manifest.resolve(),
        arguments.channel,
        arguments.base_url,
        arguments.source_commit,
        arguments.published_at,
        arguments.output.resolve(),
        arguments.signing_key.resolve() if arguments.signing_key else None,
        arguments.key_id,
        arguments.staged,
    )
    print(destination)


if __name__ == "__main__":
    main()
