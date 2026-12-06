#!/usr/bin/env python3
"""Prepare the build context of Vulcan's container image from a signed release.

The image (`packaging/container/Containerfile`) installs the release's own
Debian packages, so it is built only from a release that passes the checks the
apt publisher makes (`apt_repository.validated_packages`): a valid update
descriptor signature from the channel's compiled key and every asset matching
the release manifest. This script downloads and checks the release, copies the
packages and the Containerfile into a context directory, and reports the
version, source commit and image tags for the workflow that builds and pushes
the multi-architecture image.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import shutil
import sys
import tempfile

import apt_repository as apt

IMAGE = "ghcr.io/tionis/vulcan"
CONTAINERFILE = pathlib.Path(__file__).resolve().parents[2] / "packaging/container/Containerfile"
STABLE_VERSION = re.compile(r"^([0-9]+)\.([0-9]+)\.([0-9]+)$")


def image_tags(channel: str, version: str, image: str = IMAGE) -> list[str]:
    """The tags one build gets: the exact version always, plus `rolling` for
    the rolling channel or `<major>.<minor>` and `latest` for a stable one."""
    if channel == "rolling":
        if STABLE_VERSION.match(version):
            raise ValueError("a rolling build must carry a development version")
        return [f"{image}:{version}", f"{image}:rolling"]
    match = STABLE_VERSION.match(version)
    if match is None:
        raise ValueError(f"stable version {version!r} is not <major>.<minor>.<patch>")
    major, minor, _ = match.groups()
    return [f"{image}:{version}", f"{image}:{major}.{minor}", f"{image}:latest"]


def deb_architecture(deb: pathlib.Path) -> str:
    architecture = deb.name.rsplit("_", 1)[-1].removesuffix(".deb")
    if architecture not in apt.ARCHITECTURES:
        raise ValueError(f"unexpected Debian architecture in {deb.name}")
    return architecture


def prepare(repo: str, channel_name: str, context: pathlib.Path) -> dict:
    channel = apt.CHANNELS[channel_name]
    source = apt.source_release(repo, channel)
    if source is None:
        raise ValueError(f"there is no {channel_name} release yet")
    release, tag_commit = source
    with tempfile.TemporaryDirectory(prefix=f"vulcan-image-{channel_name}-") as directory:
        version, debs, source_commit = apt.validated_packages(
            repo, channel, release, tag_commit, pathlib.Path(directory)
        )
        context.mkdir(parents=True, exist_ok=True)
        for deb in debs:
            shutil.copyfile(deb, context / f"vulcan_{deb_architecture(deb)}.deb")
    shutil.copyfile(CONTAINERFILE, context / "Containerfile")
    return {
        "channel": channel_name,
        "version": version,
        "source_commit": source_commit,
        "tags": image_tags(channel_name, version),
        "platforms": ",".join(f"linux/{architecture}" for architecture in apt.ARCHITECTURES),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", default="tionis/vulcan")
    parser.add_argument("--channel", choices=sorted(apt.CHANNELS), required=True)
    parser.add_argument("--context", type=pathlib.Path, required=True)
    parser.add_argument(
        "--github-output", type=pathlib.Path, help="append the report as step outputs here"
    )
    arguments = parser.parse_args()
    try:
        report = prepare(arguments.repo, arguments.channel, arguments.context)
    except ValueError as error:
        parser.exit(1, f"error: {error}\n")
    if arguments.github_output is not None:
        with arguments.github_output.open("a", encoding="utf-8") as output:
            output.write(f"version={report['version']}\n")
            output.write(f"source_commit={report['source_commit']}\n")
            output.write(f"platforms={report['platforms']}\n")
            output.write("tags<<VULCAN_TAGS\n" + "\n".join(report["tags"]) + "\nVULCAN_TAGS\n")
    json.dump(report, sys.stdout, sort_keys=True)
    print()


if __name__ == "__main__":
    main()
