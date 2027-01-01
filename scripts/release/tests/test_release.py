from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import types
import unittest
from unittest import mock
import zipfile
from io import BytesIO


SCRIPT_ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPT_ROOT))


def load_script(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPT_ROOT / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


package_script = load_script("package")
package_deb_script = load_script("package_deb")
manifest_script = load_script("manifest")
channels_script = load_script("channels")
update_channel_script = load_script("update_channel")
rolling_signer_script = load_script("sign_rolling_release")
rolling_prune_script = load_script("rolling_prune")
stable_signer_script = load_script("sign_stable_release")


def read_ar(path: pathlib.Path) -> dict[str, bytes]:
    contents = path.read_bytes()
    if not contents.startswith(b"!<arch>\n"):
        raise ValueError("not an ar archive")
    offset = 8
    members = {}
    while offset < len(contents):
        header = contents[offset : offset + 60]
        if len(header) != 60 or header[58:60] != b"`\n":
            raise ValueError("invalid ar member header")
        name = header[:16].decode("ascii").strip().removesuffix("/")
        size = int(header[48:58].decode("ascii").strip())
        offset += 60
        members[name] = contents[offset : offset + size]
        offset += size + size % 2
    return members


class FakeGitHub:
    """The GitHub side of a stable signing run, in memory.

    `events` is shared with the terminal and the public-URL wait of a test, so
    tests can assert the order of the prompt, the recheck, the signature, the
    dispatch and the wait.
    """

    def __init__(
        self,
        release: dict,
        commit: str,
        directory: pathlib.Path,
        events: list,
        *,
        tag_object: str,
        latest: str | None = None,
    ) -> None:
        self.release_data = release
        self.commit_id = commit
        self.files = {path.name: path.read_bytes() for path in directory.iterdir() if path.is_file()}
        self.events = events
        self.tag_object = tag_object
        self.latest = latest
        self.dispatched: list[tuple[str, str, dict]] = []
        self.dispatch_failures: set[str] = set()
        self.uploads: list[str] = []
        # What CI mode reads instead of a local clone: the ref's object type,
        # the release commit's message and `main`'s history, newest first, as
        # (commit, parents).
        self.tag_type = "tag"
        self.message = f"release: Vulcan {release['tag_name'][1:]}\n\nThe release."
        self.main_history: list[tuple[str, list[str]]] = [
            ("c" * 40, [commit]),
            (commit, ["d" * 40]),
            ("d" * 40, []),
        ]
        self.run_list: list[dict] | None = None

    def release(self, tag: str, *, prerelease: bool, release_kind: str) -> tuple[dict, str]:
        self.events.append("release")
        return json.loads(json.dumps(self.release_data)), self.commit_id

    def tag_ref(self, tag: str) -> dict:
        return {"type": self.tag_type, "sha": self.tag_object}

    def annotated_tag(self, sha: str) -> dict:
        return {
            "tag": self.release_data["tag_name"],
            "object": {"type": "commit", "sha": self.commit_id},
        }

    def git_commit(self, sha: str) -> dict:
        return {"sha": sha, "message": self.message}

    def commits(self, ref: str, page: int) -> list[dict]:
        entries = [
            {"sha": sha, "parents": [{"sha": parent} for parent in parents]}
            for sha, parents in self.main_history
        ]
        return entries[(page - 1) * 100 : page * 100]

    def runs(self, workflow: str, commit: str) -> list[dict]:
        if self.run_list is not None:
            return self.run_list
        return [
            {
                "headSha": commit,
                "headBranch": self.release_data["tag_name"],
                "status": "completed",
                "conclusion": "success",
                "event": "push",
            }
        ]

    def download(self, tag: str, directory: pathlib.Path, pattern: str | None = None) -> None:
        names = [name for name in self.files if pattern is None or name == pattern]
        if not names:
            raise ValueError("gh command failed: no assets match the file pattern")
        for name in names:
            (directory / name).write_bytes(self.files[name])

    def upload(self, tag: str, path: pathlib.Path) -> None:
        self.events.append("upload")
        self.uploads.append(path.name)
        self.files[path.name] = path.read_bytes()
        for asset in self.release_data["assets"]:
            if asset["name"] == path.name:
                asset["size"] = len(self.files[path.name])

    def delete_asset(self, tag: str, name: str) -> None:
        del self.files[name]

    def latest_tag(self) -> str | None:
        return self.latest

    def mark_latest(self, tag: str) -> None:
        self.events.append("promote")
        self.latest = tag

    def dispatch(self, workflow: str, *, ref: str, inputs: dict[str, str]) -> None:
        self.events.append(("dispatch", workflow))
        if workflow in self.dispatch_failures:
            raise ValueError("gh command failed: HTTP 403: Resource not accessible")
        self.dispatched.append((workflow, ref, inputs))


class FakeTerminal:
    def __init__(self, events: list, answer: str = "y", available: bool = True) -> None:
        self.events = events
        self.answer = answer
        self.available = available
        self.shown: list[str] = []
        self.asked: list[str] = []
        self.on_ask = lambda: None

    def show(self, text: str) -> None:
        self.shown.append(text)

    def ask(self, question: str) -> str:
        self.events.append("ask")
        self.asked.append(question)
        self.on_ask()
        return self.answer


class ReleasePackagingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name)
        self.source = self.root / "source"
        self.assets = self.root / "assets"
        self.output = self.root / "output"
        (self.source / "docs").mkdir(parents=True)
        (self.assets / "completions").mkdir(parents=True)
        for name in ("README.md", "LICENSE-MIT", "LICENSE-APACHE"):
            (self.source / name).write_text(name + "\n", encoding="utf-8")
        (self.source / "docs/installation.md").write_text("Install\n", encoding="utf-8")
        for name in package_script.ASSET_FILES:
            path = self.assets / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name + "\n", encoding="utf-8")
        self.binary = self.root / "vulcan"
        self.write_fake_elf("x86_64-unknown-linux-gnu")
        os.chmod(self.binary, 0o755)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def package(self, target: str) -> pathlib.Path:
        return package_script.package(
            self.binary,
            self.assets,
            self.source,
            self.output,
            target,
            "1.2.3",
        )

    def package_deb(self, target: str) -> pathlib.Path:
        self.write_fake_elf(target)
        return package_deb_script.package(
            self.binary,
            self.assets,
            self.source,
            self.output,
            target,
            "1.2.3",
        )

    def write_fake_elf(self, target: str) -> None:
        header = bytearray(64)
        header[:6] = b"\x7fELF\x02\x01"
        header[18:20] = package_deb_script.TARGET_ELF_MACHINES[target].to_bytes(2, "little")
        self.binary.write_bytes(header)

    def test_tar_archive_is_reproducible_and_has_stable_layout(self) -> None:
        archive = self.package("x86_64-unknown-linux-gnu")
        first = hashlib.sha256(archive.read_bytes()).hexdigest()
        archive = self.package("x86_64-unknown-linux-gnu")
        self.assertEqual(first, hashlib.sha256(archive.read_bytes()).hexdigest())
        with tarfile.open(archive, "r:gz") as packaged:
            members = {member.name: member for member in packaged.getmembers()}
        root = "vulcan-1.2.3-x86_64-unknown-linux-gnu"
        self.assertIn(f"{root}/vulcan", members)
        self.assertIn(f"{root}/completions/vulcan.fish", members)
        self.assertIn(f"{root}/vulcan.1", members)
        self.assertIn(f"{root}/INSTALL.md", members)
        self.assertEqual(members[f"{root}/vulcan"].mode, 0o755)

    def test_windows_archive_uses_zip_and_executable_suffix(self) -> None:
        archive = self.package("x86_64-pc-windows-msvc")
        self.assertEqual(archive.suffix, ".zip")
        with zipfile.ZipFile(archive) as packaged:
            names = packaged.namelist()
        self.assertIn("vulcan-1.2.3-x86_64-pc-windows-msvc/vulcan.exe", names)
        self.assertNotIn("vulcan-1.2.3-x86_64-pc-windows-msvc/vulcan", names)

    def test_debian_package_is_reproducible_and_has_expected_metadata(self) -> None:
        package = self.package_deb("x86_64-unknown-linux-gnu")
        first = hashlib.sha256(package.read_bytes()).hexdigest()
        package = self.package_deb("x86_64-unknown-linux-gnu")
        self.assertEqual(first, hashlib.sha256(package.read_bytes()).hexdigest())
        self.assertEqual(package.name, "vulcan_1.2.3-1_amd64.deb")

        members = read_ar(package)
        self.assertEqual(members["debian-binary"], b"2.0\n")
        with tarfile.open(fileobj=BytesIO(members["control.tar.gz"]), mode="r:gz") as control:
            self.assertEqual([member.name for member in control.getmembers()], ["./control"])
            metadata = control.extractfile("./control").read().decode("utf-8")
        self.assertIn("Package: vulcan\n", metadata)
        self.assertIn("Version: 1.2.3-1\n", metadata)
        self.assertIn("Architecture: amd64\n", metadata)
        self.assertIn("Depends: git, libc6, libgcc-s1\n", metadata)
        with tarfile.open(fileobj=BytesIO(members["data.tar.gz"]), mode="r:gz") as data:
            packaged = {member.name: member for member in data.getmembers()}
        self.assertEqual(packaged["./usr/bin/vulcan"].mode, 0o755)
        self.assertEqual(packaged["./usr"].mode, 0o755)
        self.assertIn("./usr/share/man/man1/vulcan.1.gz", packaged)
        self.assertIn("./usr/share/bash-completion/completions/vulcan", packaged)
        self.assertIn("./usr/share/doc/vulcan/INSTALL.md", packaged)
        self.assertIn("./usr/share/doc/vulcan/copyright", packaged)
        self.assertFalse(any("systemd" in path or "LaunchAgent" in path for path in packaged))
        if shutil.which("dpkg-deb"):
            inspected = subprocess.run(
                ["dpkg-deb", "--field", str(package), "Package", "Architecture"],
                check=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            ).stdout
            self.assertIn("Package: vulcan", inspected)
            self.assertIn("Architecture: amd64", inspected)

    def test_debian_versions_sort_prereleases_before_the_release(self) -> None:
        self.assertEqual(package_deb_script.debian_version("1.2.3"), "1.2.3-1")
        self.assertEqual(
            package_deb_script.debian_version("1.2.3-beta.1"),
            "1.2.3~beta.1-1",
        )
        with self.assertRaisesRegex(ValueError, "unsupported Debian target"):
            package_deb_script.package(
                self.binary,
                self.assets,
                self.source,
                self.output,
                "x86_64-apple-darwin",
                "1.2.3",
            )
        self.write_fake_elf("x86_64-unknown-linux-gnu")
        with self.assertRaisesRegex(ValueError, "does not match Debian target"):
            package_deb_script.package(
                self.binary,
                self.assets,
                self.source,
                self.output,
                "aarch64-unknown-linux-gnu",
                "1.2.3",
            )
        malformed = bytearray(self.binary.read_bytes())
        malformed[4] = 1
        self.binary.write_bytes(malformed)
        with self.assertRaisesRegex(ValueError, "not a 64-bit little-endian ELF"):
            package_deb_script.package(
                self.binary,
                self.assets,
                self.source,
                self.output,
                "x86_64-unknown-linux-gnu",
                "1.2.3",
            )

    def test_manifest_aggregation_verifies_archives(self) -> None:
        linux = self.package("x86_64-unknown-linux-gnu")
        windows = self.package("x86_64-pc-windows-msvc")
        debian = self.package_deb("x86_64-unknown-linux-gnu")
        expected = {
            ("archive", "x86_64-unknown-linux-gnu"),
            ("archive", "x86_64-pc-windows-msvc"),
            ("debian", "x86_64-unknown-linux-gnu"),
        }
        manifest, checksums = manifest_script.aggregate(self.output, "1.2.3", expected)
        data = json.loads(manifest.read_text(encoding="utf-8"))
        self.assertEqual(len(data["artifacts"]), 3)
        self.assertIn(linux.name, checksums.read_text(encoding="ascii"))
        self.assertIn(windows.name, checksums.read_text(encoding="ascii"))
        self.assertIn(debian.name, checksums.read_text(encoding="ascii"))

        linux.write_bytes(b"corrupt")
        with self.assertRaisesRegex(ValueError, "checksum mismatch"):
            manifest_script.aggregate(self.output, "1.2.3")

    def test_posix_installer_verifies_and_installs_canonical_archive(self) -> None:
        self.package("x86_64-unknown-linux-gnu")
        manifest_script.aggregate(self.output, "1.2.3")
        prefix = self.root / "prefix"
        subprocess.run(
            [
                "sh",
                str(SCRIPT_ROOT.parent / "install.sh"),
                "--version",
                "1.2.3",
                "--prefix",
                str(prefix),
                "--base-url",
                self.output.as_uri(),
            ],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        installed = prefix / "bin/vulcan"
        self.assertEqual(installed.read_bytes(), self.binary.read_bytes())
        self.assertTrue(os.access(installed, os.X_OK))
        self.assertTrue((prefix / "share/man/man1/vulcan.1").is_file())

    def test_posix_installer_selects_the_android_archive_in_termux(self) -> None:
        self.package("aarch64-linux-android")
        manifest_script.aggregate(self.output, "1.2.3")
        fake_bin = self.root / "fake-bin"
        fake_bin.mkdir()
        uname = fake_bin / "uname"
        uname.write_text(
            '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; *) exit 2 ;; esac\n',
            encoding="utf-8",
        )
        uname.chmod(0o755)
        environment = os.environ.copy()
        environment.pop("TERMUX_VERSION", None)
        environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"
        install_prefix = self.root / "data/data/com.termux/files/usr"
        environment["PREFIX"] = str(install_prefix)

        result = subprocess.run(
            [
                "sh",
                str(SCRIPT_ROOT.parent / "install.sh"),
                "--version",
                "1.2.3",
                "--base-url",
                self.output.as_uri(),
            ],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=environment,
        )

        self.assertIn("Target: aarch64-linux-android", result.stdout)
        self.assertIn(f"Prefix: {install_prefix}", result.stdout)
        self.assertIn("vulcan-1.2.3-aarch64-linux-android.tar.gz", result.stdout)
        self.assertIn("vulcan sync clone <remote>", result.stdout)
        installed = install_prefix / "bin/vulcan"
        self.assertEqual(installed.read_bytes(), self.binary.read_bytes())
        self.assertTrue(os.access(installed, os.X_OK))

    def test_posix_installer_selects_the_musl_archive_on_musl_systems(self) -> None:
        fake_bin = self.root / "fake-bin"
        fake_bin.mkdir()
        uname = fake_bin / "uname"
        uname.write_text(
            '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; *) exit 2 ;; esac\n',
            encoding="utf-8",
        )
        uname.chmod(0o755)
        ldd = fake_bin / "ldd"
        environment = os.environ.copy()
        environment.pop("TERMUX_VERSION", None)
        environment.pop("PREFIX", None)
        environment.pop("VULCAN_INSTALL_LIBC", None)
        environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"

        def planned_target(ldd_output: str, *extra: str) -> str:
            ldd.write_text(
                f"#!/bin/sh\nprintf '%s\\n' '{ldd_output}' >&2\nexit 1\n",
                encoding="utf-8",
            )
            ldd.chmod(0o755)
            result = subprocess.run(
                ["sh", str(SCRIPT_ROOT.parent / "install.sh"), "--version", "1.2.3", "--dry-run", *extra],
                check=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                env=environment,
            )
            return next(
                line.removeprefix("Target: ")
                for line in result.stdout.splitlines()
                if line.startswith("Target: ")
            )

        self.assertEqual(planned_target("musl libc (aarch64)"), "aarch64-unknown-linux-musl")
        self.assertEqual(
            planned_target("ldd (Ubuntu GLIBC 2.39-0ubuntu8) 2.39"), "aarch64-unknown-linux-gnu"
        )
        self.assertEqual(
            planned_target("musl libc (aarch64)", "--libc", "gnu"), "aarch64-unknown-linux-gnu"
        )
        self.assertEqual(
            planned_target("ldd (GNU libc) 2.39", "--libc", "musl"), "aarch64-unknown-linux-musl"
        )

    def test_package_channel_metadata_uses_canonical_archives(self) -> None:
        for target in manifest_script.EXPECTED_TARGETS:
            self.package(target)
        for target in package_deb_script.TARGET_ARCHITECTURES:
            self.package_deb(target)
        manifest, _ = manifest_script.aggregate(
            self.output, "1.2.3", manifest_script.EXPECTED_ARTIFACTS
        )
        channel_output = self.root / "channels"
        channels_script.generate(manifest, "https://releases.example/v1.2.3", channel_output)
        formula = (channel_output / "vulcan.rb").read_text(encoding="utf-8")
        self.assertIn('run [opt_bin/"vulcan", "daemon", "start"]', formula)
        self.assertIn("aarch64-apple-darwin.tar.gz", formula)
        self.assertIn("x86_64-unknown-linux-gnu.tar.gz", formula)
        winget = (channel_output / "Tionis.Vulcan.installer.yaml").read_text(
            encoding="utf-8"
        )
        self.assertIn("InstallerType: portable", winget)
        self.assertIn("x86_64-pc-windows-msvc.zip", winget)
        self.assertIn("PortableCommandAlias: vulcan", winget)
        self.assertNotIn(".deb", formula)

        rolling_manifest = json.loads(manifest.read_text(encoding="utf-8"))
        rolling_manifest["version"] = "1.2.4-dev.20260831.1.gaaaaaaaa"
        for artifact in rolling_manifest["artifacts"]:
            if artifact.get("kind", "archive") == "archive":
                artifact["top_level_directory"] = (
                    f'vulcan-{rolling_manifest["version"]}-{artifact["target"]}'
                )
        manifest.write_text(json.dumps(rolling_manifest), encoding="utf-8")
        update_channel = update_channel_script.generate(
            manifest,
            "main",
            "https://releases.example/main",
            "a" * 40,
            "2026-08-31T20:00:00+00:00",
            channel_output,
        )
        envelope = json.loads(update_channel.read_text(encoding="utf-8"))
        payload = json.loads(base64.b64decode(envelope["payload"]))
        self.assertEqual(envelope["signatures"], [])
        self.assertEqual(payload["channel"], "main")
        self.assertTrue(payload["prerelease"])
        self.assertEqual(len(payload["artifacts"]), len(update_channel_script.TARGET_FORMATS))
        self.assertTrue(
            all(
                artifact["url"].startswith("https://releases.example/main/")
                for artifact in payload["artifacts"]
            )
        )
        with self.assertRaisesRegex(ValueError, "prerelease version"):
            update_channel_script.generate(
                manifest,
                "stable",
                "https://releases.example/stable",
                "a" * 40,
                "2026-08-31T20:00:00Z",
                channel_output,
            )

    @unittest.skipUnless(shutil.which("openssl"), "OpenSSL is required for signing test")
    def test_update_channel_signatures_cover_the_exact_payload_bytes(self) -> None:
        for target in manifest_script.EXPECTED_TARGETS:
            self.package(target)
        for target in package_deb_script.TARGET_ARCHITECTURES:
            self.package_deb(target)
        manifest, _ = manifest_script.aggregate(
            self.output, "1.2.3", manifest_script.EXPECTED_ARTIFACTS
        )
        key = self.root / "update-key.pem"
        public = self.root / "update-public.pem"
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(key)],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        subprocess.run(
            ["openssl", "pkey", "-in", str(key), "-pubout", "-out", str(public)],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        destination = update_channel_script.generate(
            manifest,
            "stable",
            "https://releases.example/v1.2.3",
            "b" * 40,
            "2026-08-31T20:00:00Z",
            self.root / "signed-channel",
            key,
            "release-2026",
        )
        envelope = json.loads(destination.read_text(encoding="utf-8"))
        signature_path = self.root / "signature.bin"
        payload_path = self.root / "payload.json"
        signature_path.write_bytes(
            base64.b64decode(envelope["signatures"][0]["signature"])
        )
        payload_path.write_bytes(base64.b64decode(envelope["payload"]))
        subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-verify",
                "-rawin",
                "-pubin",
                "-inkey",
                str(public),
                "-sigfile",
                str(signature_path),
                "-in",
                str(payload_path),
            ],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

    def rolling_release_fixture(self, staged: bool = False) -> tuple[dict, str, str]:
        source_commit = "a" * 40
        version = "1.2.4-dev.20260901.42.gaaaaaaaa"
        for target in manifest_script.EXPECTED_TARGETS:
            package_script.package(
                self.binary,
                self.assets,
                self.source,
                self.output,
                target,
                version,
            )
        for target in package_deb_script.TARGET_ARCHITECTURES:
            self.write_fake_elf(target)
            package_deb_script.package(
                self.binary,
                self.assets,
                self.source,
                self.output,
                target,
                version,
            )
        manifest, _ = manifest_script.aggregate(
            self.output, version, manifest_script.EXPECTED_ARTIFACTS
        )
        update_channel_script.generate(
            manifest,
            "main",
            "https://github.com/tionis/vulcan/releases/download/rolling-main",
            source_commit,
            "2026-09-01T12:00:00Z",
            self.output,
            staged=staged,
        )
        for path in list(self.output.glob("*.artifact.json")) + list(
            self.output.glob("*.sha256")
        ):
            path.unlink()
        labels = {}
        for path in list(self.output.glob("*.deb")):
            sanitized = path.with_name(path.name.replace("~", "."))
            labels[sanitized.name] = path.name
            path.rename(sanitized)
        release = {
            "id": 123,
            "tag_name": "rolling-main",
            "draft": False,
            "prerelease": True,
            "assets": [
                {
                    "id": index,
                    "name": path.name,
                    "label": labels.get(path.name, ""),
                    "size": path.stat().st_size,
                    "updated_at": "2026-09-01T12:01:00Z",
                }
                for index, path in enumerate(
                    sorted(self.output.iterdir()), start=1000
                )
                if path.is_file()
            ],
        }
        return release, source_commit, version

    def stable_release_fixture(
        self, version: str = "1.2.3", source_commit: str = "b" * 40
    ) -> tuple[dict, str, str, str]:
        tag = f"v{version}"
        targets = set(update_channel_script.target_formats(version))
        for target in manifest_script.EXPECTED_TARGETS & targets:
            package_script.package(
                self.binary,
                self.assets,
                self.source,
                self.output,
                target,
                version,
            )
        for target in package_deb_script.TARGET_ARCHITECTURES:
            self.write_fake_elf(target)
            package_deb_script.package(
                self.binary,
                self.assets,
                self.source,
                self.output,
                target,
                version,
            )
        manifest, _ = manifest_script.aggregate(
            self.output,
            version,
            {
                (kind, target)
                for kind, target in manifest_script.EXPECTED_ARTIFACTS
                if kind != "archive" or target in targets
            },
        )
        update_channel_script.generate(
            manifest,
            "stable",
            f"https://github.com/tionis/vulcan/releases/download/{tag}",
            source_commit,
            "2026-09-02T12:00:00Z",
            self.output,
        )
        for path in list(self.output.glob("*.artifact.json")) + list(
            self.output.glob("*.sha256")
        ):
            path.unlink()
        release = {
            "id": 456,
            "tag_name": tag,
            "draft": False,
            "prerelease": False,
            "assets": [
                {
                    "id": index,
                    "name": path.name,
                    "label": "",
                    "size": path.stat().st_size,
                    "updated_at": "2026-09-02T12:01:00Z",
                }
                for index, path in enumerate(sorted(self.output.iterdir()), start=2000)
                if path.is_file()
            ],
        }
        return release, source_commit, version, tag

    def test_rolling_signer_validates_the_exact_published_artifact_set(self) -> None:
        release, source_commit, version = self.rolling_release_fixture()
        validated = rolling_signer_script.validate_downloaded_release(
            self.output,
            release,
            source_commit,
            "tionis/vulcan",
        )
        self.assertEqual(validated.version, version)
        self.assertEqual(validated.source_commit, source_commit)

        archive = next(self.output.glob("*.tar.gz"))
        archive.write_bytes(archive.read_bytes() + b"tamper")
        with self.assertRaisesRegex(ValueError, "asset size mismatch|integrity mismatch"):
            rolling_signer_script.validate_downloaded_release(
                self.output,
                release,
                source_commit,
                "tionis/vulcan",
            )

    def test_staged_update_channel_is_unsigned_under_a_non_client_name(self) -> None:
        _, source_commit, _ = self.rolling_release_fixture(staged=True)
        staged = self.output / update_channel_script.STAGED_DESCRIPTOR
        self.assertTrue(staged.is_file())
        self.assertFalse((self.output / update_channel_script.CANONICAL_DESCRIPTOR).exists())
        self.assertEqual(json.loads(staged.read_text(encoding="utf-8"))["signatures"], [])
        self.assertEqual(
            rolling_signer_script.descriptor_source_commit(staged), source_commit
        )
        manifest = next(self.output.glob("vulcan-*-manifest.json"))
        with self.assertRaisesRegex(ValueError, "staged update channel must be published unsigned"):
            update_channel_script.generate(
                manifest,
                "main",
                "https://github.com/tionis/vulcan/releases/download/rolling-main",
                source_commit,
                "2026-09-01T12:00:00Z",
                self.root / "signed-staged",
                signing_key=self.root / "unused.pem",
                key_id="main-2026-09",
                staged=True,
            )

    def test_rolling_signer_validates_a_staged_release_beside_the_previous_build(self) -> None:
        release, source_commit, version = self.rolling_release_fixture(staged=True)
        # The previous build's signed descriptor and one of its archives survive
        # until the signer publishes the replacement.
        previous_descriptor = self.output / update_channel_script.CANONICAL_DESCRIPTOR
        previous_descriptor.write_text('{"previous": true}\n', encoding="utf-8")
        previous_archive = (
            self.output / "vulcan-1.2.4-dev.20260831.41.gbbbbbbbb-x86_64-unknown-linux-gnu.tar.gz"
        )
        previous_archive.write_bytes(b"previous archive")
        release["assets"].extend(
            {
                "id": 9000 + index,
                "name": path.name,
                "label": "",
                "size": path.stat().st_size,
                "updated_at": "2026-08-31T12:01:00Z",
            }
            for index, path in enumerate((previous_descriptor, previous_archive))
        )
        validated = rolling_signer_script.validate_downloaded_release(
            self.output,
            release,
            source_commit,
            "tionis/vulcan",
            descriptor_name=rolling_signer_script.STAGED_DESCRIPTOR,
        )
        self.assertEqual(validated.version, version)
        self.assertEqual(validated.descriptor.name, rolling_signer_script.STAGED_DESCRIPTOR)

    def test_staged_rolling_signer_requires_the_staged_descriptor(self) -> None:
        release, source_commit, _ = self.rolling_release_fixture()
        with self.assertRaisesRegex(ValueError, "missing vulcan-update-channel.unsigned.json"):
            rolling_signer_script.validate_downloaded_release(
                self.output,
                release,
                source_commit,
                "tionis/vulcan",
                descriptor_name=rolling_signer_script.STAGED_DESCRIPTOR,
            )

    def test_signer_waits_for_the_public_download_path_to_serve_signed_bytes(self) -> None:
        responses = iter([b"stale unsigned", None, b"signed"])
        now = [0.0]

        def sleep(seconds: float) -> None:
            now[0] += seconds

        elapsed = rolling_signer_script.await_public_descriptor(
            "https://github.com/tionis/vulcan/releases/download/rolling-main/x.json",
            b"signed",
            fetch=lambda _url: next(responses),
            sleep=sleep,
            clock=lambda: now[0],
            timeout=60,
            interval=15,
        )
        self.assertEqual(elapsed, 30)

        now[0] = 0.0
        with self.assertRaisesRegex(ValueError, "still did not serve it after 60s"):
            rolling_signer_script.await_public_descriptor(
                "https://github.com/tionis/vulcan/releases/download/rolling-main/x.json",
                b"signed",
                fetch=lambda _url: b"stale unsigned",
                sleep=sleep,
                clock=lambda: now[0],
                timeout=60,
                interval=15,
            )
        self.assertEqual(
            rolling_signer_script.public_descriptor_url("tionis/vulcan", "rolling-main"),
            "https://github.com/tionis/vulcan/releases/download/rolling-main/"
            "vulcan-update-channel.json",
        )

    def ssh_keypair(self, name: str, directory: pathlib.Path | None = None) -> pathlib.Path:
        key = (directory or self.root) / name
        subprocess.run(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", name, "-f", str(key)],
            check=True,
            stdin=subprocess.DEVNULL,
        )
        return key

    def pem_key(self, name: str) -> pathlib.Path:
        key = self.root / f"{name}.pem"
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "Ed25519", "-out", str(key)],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        key.chmod(0o600)
        return key

    def test_rotation_overlap_envelope_carries_pem_and_ssh_signatures(self) -> None:
        signer = rolling_signer_script
        ssh_key = self.ssh_keypair("card")
        pem = self.pem_key("stable")
        payload = b'{"fixture":"overlap"}'
        signers = [
            signer.Signer("retiring", signer.ED25519_ALGORITHM, pem),
            # A private key file stands in for an agent-held card key.
            signer.Signer("successor", signer.SSHSIG_ALGORITHM, ssh_key),
        ]
        envelope_bytes = signer.signed_envelope(payload, signers)
        # Both schemes are deterministic, which the byte-comparison
        # idempotency checks rely on.
        self.assertEqual(envelope_bytes, signer.signed_envelope(payload, signers))
        envelope = json.loads(envelope_bytes)
        self.assertEqual(base64.b64decode(envelope["payload"]), payload)
        self.assertEqual(
            [(entry["algorithm"], entry["key_id"]) for entry in envelope["signatures"]],
            [("ed25519", "retiring"), ("sshsig-ed25519", "successor")],
        )
        self.assertEqual(len(base64.b64decode(envelope["signatures"][0]["signature"])), 64)

        # The stored blob is exactly what `ssh-keygen -Y verify` accepts.
        blob = base64.b64decode(envelope["signatures"][1]["signature"])
        armored = self.root / "payload.sig"
        armored.write_text(
            "-----BEGIN SSH SIGNATURE-----\n"
            + base64.b64encode(blob).decode("ascii")
            + "\n-----END SSH SIGNATURE-----\n",
            encoding="ascii",
        )
        allowed = self.root / "allowed_signers"
        allowed.write_text(
            "release " + ssh_key.with_suffix(".pub").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        for namespace, expected in ((signer.SSHSIG_NAMESPACE, 0), ("file", 255)):
            result = subprocess.run(
                [
                    "ssh-keygen", "-Y", "verify", "-f", str(allowed), "-I", "release",
                    "-n", namespace, "-s", str(armored),
                ],
                input=payload,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
            self.assertEqual(result.returncode, expected, result.stderr)

    def test_signers_must_match_the_compiled_key_ring(self) -> None:
        signer = rolling_signer_script
        ssh_key = self.ssh_keypair("card")
        public = ssh_key.with_suffix(".pub")
        raw = signer.ssh_ed25519_public_key(public.read_text(encoding="utf-8"))
        expected = {
            "stable-2026-10": (signer.SSHSIG_ALGORITHM, base64.b64encode(raw).decode()),
        }
        signer.validate_signers(
            [signer.Signer("stable-2026-10", signer.SSHSIG_ALGORITHM, public)],
            expected,
            "stable",
        )
        other = self.ssh_keypair("other").with_suffix(".pub")
        cases = [
            ([], "at least one signing key"),
            ([signer.Signer("stable-2026-11", signer.SSHSIG_ALGORITHM, public)], "does not accept key ID"),
            ([signer.Signer("stable-2026-10", signer.ED25519_ALGORITHM, public)], "signs with sshsig-ed25519"),
            ([signer.Signer("stable-2026-10", signer.SSHSIG_ALGORITHM, other)], "does not match the compiled"),
            (
                [signer.Signer("stable-2026-10", signer.SSHSIG_ALGORITHM, public)] * 2,
                "may sign only once",
            ),
        ]
        for signers, message in cases:
            with self.assertRaisesRegex(ValueError, message):
                signer.validate_signers(signers, expected, "stable")
        with self.assertRaisesRegex(ValueError, "ssh-ed25519 public key"):
            signer.ssh_ed25519_public_key("ssh-rsa AAAA comment")

    def test_signer_constants_match_the_rust_client(self) -> None:
        repository = SCRIPT_ROOT.parents[1]
        client = (repository / "vulcan-app/src/update.rs").read_text(encoding="utf-8")
        cli = (repository / "vulcan-cli/src/commands/update.rs").read_text(encoding="utf-8")
        self.assertIn(f'"{rolling_signer_script.SSHSIG_NAMESPACE}"', client)
        self.assertIn(f'"{rolling_signer_script.SSHSIG_ALGORITHM}"', client)
        for key_id, (_, public_key) in stable_signer_script.STABLE_KEYS.items():
            self.assertIn(f'"{key_id}"', cli)
            self.assertIn(public_key, cli)
        # The retired file-held key must stay untrusted and unusable.
        self.assertNotIn('"stable-2026-09"', cli)
        self.assertNotIn("sOrBt76ruZ2kSR+4glX9k/ZjSoS1YSvmK9yMSVCiWpE=", cli)
        self.assertEqual(
            stable_signer_script.STABLE_KEYS,
            {
                "stable-2026-10": (
                    rolling_signer_script.SSHSIG_ALGORITHM,
                    "dk91fcu3uqtH5h0q/FWJ/qjlBb65wGojrngIuiusEU4=",
                ),
                "stable-2026-12": (
                    rolling_signer_script.SSHSIG_ALGORITHM,
                    "mvt0ADRpBCDMEs3vZzTFu1/4a4Tj3lFXiOWETH86DL0=",
                ),
                "stable-ci-2027-01": (
                    rolling_signer_script.ED25519_ALGORITHM,
                    "73gaNsVnwBgNpzB0YI1wNIK701lbtQU0U+RcfPvr39k=",
                ),
            },
        )
        # The CI key signs only in CI; locally only the agent-held keys sign.
        self.assertEqual(
            stable_signer_script.LOCAL_SIGNING_KEY_IDS, ["stable-2026-10", "stable-2026-12"]
        )
        self.assertEqual(stable_signer_script.STABLE_KEY_ID, "stable-2026-10")
        ring = stable_signer_script.STABLE_KEY_RING
        self.assertEqual(ring["stable-2026-10"].first_version, (0, 3, 0))
        # Trusted from the first release containing commit 050e45d2.
        self.assertEqual(ring["stable-2026-12"].first_version, (0, 7, 1))
        # Trusted from the first release after design ci-stable-signing slice 1.
        self.assertEqual(ring["stable-ci-2027-01"].first_version, (0, 7, 1))

    def test_stable_promotion_never_moves_latest_backwards(self) -> None:
        promote = rolling_signer_script.should_promote
        self.assertTrue(promote("v0.2.2", None))
        self.assertTrue(promote("v0.2.2", "v0.2.1"))
        self.assertTrue(promote("v0.2.2", "v0.2.2"))
        self.assertTrue(promote("v0.10.0", "v0.9.9"))
        self.assertFalse(promote("v0.2.1", "v0.2.2"))
        self.assertFalse(promote("v0.9.9", "v0.10.0"))
        with self.assertRaisesRegex(ValueError, "non-stable tag"):
            promote("rolling-main", "v0.2.1")
        self.assertEqual(
            rolling_signer_script.latest_descriptor_url("tionis/vulcan"),
            "https://github.com/tionis/vulcan/releases/latest/download/"
            "vulcan-update-channel.json",
        )
        stable_signer = (SCRIPT_ROOT / "sign_stable_release.py").read_text(encoding="utf-8")
        self.assertIn("promote_latest=True", stable_signer)

    def test_rolling_prune_retains_the_previous_signed_generation(self) -> None:
        base_url = "https://github.com/tionis/vulcan/releases/download/rolling-main"
        previous = "vulcan-0.2.2-dev.20261001.52.gaaaaaaaa-x86_64-unknown-linux-gnu.tar.gz"
        descriptor = self.root / "published.json"
        payload = {"artifacts": [{"url": f"{base_url}/{previous}"}]}
        descriptor.write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "payload": base64.b64encode(json.dumps(payload).encode()).decode(),
                    "signatures": [],
                }
            ),
            encoding="utf-8",
        )
        retained = rolling_prune_script.referenced_archives(descriptor, base_url)
        self.assertEqual(retained, {previous})
        self.assertEqual(rolling_prune_script.referenced_archives(None, base_url), set())

        release = {
            "assets": [
                {"id": 1, "name": "vulcan-update-channel.json", "label": ""},
                {"id": 2, "name": "vulcan-update-channel.unsigned.json", "label": ""},
                {"id": 3, "name": previous, "label": ""},
                {"id": 4, "name": "vulcan-0.2.2-dev.20260930.51.gcccccccc-x86_64-unknown-linux-gnu.tar.gz", "label": ""},
                {"id": 5, "name": "vulcan_0.2.2.dev.new_amd64.deb", "label": "vulcan_0.2.2~dev.new_amd64.deb"},
                {"id": 6, "name": "vulcan-0.2.2-dev.20261001.52.gaaaaaaaa-manifest.json", "label": ""},
            ]
        }
        current = {"vulcan-update-channel.unsigned.json", "vulcan_0.2.2~dev.new_amd64.deb"}
        self.assertEqual(
            rolling_prune_script.superseded_assets(release["assets"], current, retained),
            [
                (4, "vulcan-0.2.2-dev.20260930.51.gcccccccc-x86_64-unknown-linux-gnu.tar.gz"),
                (6, "vulcan-0.2.2-dev.20261001.52.gaaaaaaaa-manifest.json"),
            ],
        )

        foreign = self.root / "foreign.json"
        foreign_payload = {"artifacts": [{"url": "https://example.invalid/evil.tar.gz"}]}
        foreign.write_text(
            json.dumps(
                {"payload": base64.b64encode(json.dumps(foreign_payload).encode()).decode()}
            ),
            encoding="utf-8",
        )
        with self.assertRaisesRegex(ValueError, "foreign archive URL"):
            rolling_prune_script.referenced_archives(foreign, base_url)

    def test_rolling_signer_anchors_on_the_source_commit_not_the_tag(self) -> None:
        release, source_commit, _ = self.rolling_release_fixture()
        with self.assertRaisesRegex(ValueError, "version does not identify"):
            rolling_signer_script.validate_downloaded_release(
                self.output,
                release,
                "e" * 40,
                "tionis/vulcan",
            )

    def test_rolling_signer_names_every_manifest_of_a_half_pruned_release(self) -> None:
        release, source_commit, _ = self.rolling_release_fixture()
        stale = self.output / "vulcan-1.2.4-dev.20260831.41.gbbbbbbbb-manifest.json"
        stale.write_text("{}", encoding="utf-8")
        release["assets"].append(
            {
                "id": 999,
                "name": stale.name,
                "label": "",
                "size": stale.stat().st_size,
                "updated_at": "2026-08-31T12:01:00Z",
            }
        )
        with self.assertRaisesRegex(
            ValueError, f"more than one Vulcan manifest: {stale.name}, vulcan-1.2.4-dev"
        ):
            rolling_signer_script.validate_downloaded_release(
                self.output, release, source_commit, "tionis/vulcan"
            )

    def test_rolling_signer_requires_an_explicit_source_commit(self) -> None:
        for expected_commit in (None, "", "abc123", "A" * 40):
            with self.assertRaisesRegex(ValueError, "full --expected-commit"):
                rolling_signer_script.sign_rolling_release(
                    "tionis/vulcan",
                    self.root / "unused.pem",
                    rolling_signer_script.MAIN_KEY_ID,
                    expected_commit,
                    True,
                )

    def test_rolling_signer_requires_success_for_the_exact_commit(self) -> None:
        source_commit = "b" * 40
        successful = [
            {
                "headSha": source_commit,
                "headBranch": "main",
                "status": "completed",
                "conclusion": "success",
                "event": "push",
            }
        ]
        rolling_signer_script.validate_successful_runs(
            successful,
            source_commit,
            workflow="CI",
            required_event="push",
        )
        with self.assertRaisesRegex(ValueError, "no successful completed CI run"):
            rolling_signer_script.validate_successful_runs(
                successful,
                "c" * 40,
                workflow="CI",
                required_event="push",
            )

    def test_rolling_signer_checks_the_rolling_run_at_its_own_head(self) -> None:
        source_commit, run_commit = "b" * 40, "c" * 40
        queried = []

        class Stop(Exception):
            pass

        def fetch_runs(repo: str, workflow: str, commit: str) -> list[dict]:
            queried.append((workflow, commit))
            return [
                {
                    "headSha": commit,
                    "headBranch": "main",
                    "status": "completed",
                    "conclusion": "success",
                    "event": "push",
                }
            ]

        def stop(*arguments: object, **keywords: object) -> None:
            raise Stop

        with (
            mock.patch.object(rolling_signer_script, "validate_signers"),
            mock.patch.object(rolling_signer_script, "fetch_release", return_value=({}, "a" * 40)),
            mock.patch.object(rolling_signer_script, "fetch_runs", side_effect=fetch_runs),
            mock.patch.object(rolling_signer_script, "release_snapshot", side_effect=stop),
        ):
            for rolling_run_commit, expected in ((run_commit, run_commit), (None, source_commit)):
                queried.clear()
                with self.assertRaises(Stop):
                    rolling_signer_script.sign_rolling_release(
                        "tionis/vulcan",
                        self.root / "unused.pem",
                        rolling_signer_script.MAIN_KEY_ID,
                        source_commit,
                        True,
                        rolling_run_commit,
                    )
                self.assertEqual(
                    queried, [("CI", source_commit), ("rolling-release.yml", expected)]
                )
            with self.assertRaisesRegex(ValueError, "full commit ID"):
                rolling_signer_script.sign_rolling_release(
                    "tionis/vulcan",
                    self.root / "unused.pem",
                    rolling_signer_script.MAIN_KEY_ID,
                    source_commit,
                    True,
                    "main",
                )

    def test_stable_signer_validates_an_exact_immutable_release(self) -> None:
        release, source_commit, version, tag = self.stable_release_fixture()
        validated = rolling_signer_script.validate_downloaded_release(
            self.output,
            release,
            source_commit,
            "tionis/vulcan",
            tag=tag,
            channel="stable",
            prerelease=False,
            release_kind="stable",
        )
        self.assertEqual(validated.version, version)
        self.assertEqual(validated.source_commit, source_commit)

        with self.assertRaisesRegex(ValueError, "version and version tag"):
            rolling_signer_script.validate_downloaded_release(
                self.output,
                {**release, "tag_name": "v1.2.4"},
                source_commit,
                "tionis/vulcan",
                tag="v1.2.4",
                channel="stable",
                prerelease=False,
                release_kind="stable",
            )

    def test_stable_signer_validates_a_release_from_before_the_musl_targets(self) -> None:
        self.assertNotIn(
            "x86_64-unknown-linux-musl", update_channel_script.target_formats("0.6.1")
        )
        self.assertIn(
            "x86_64-unknown-linux-musl",
            update_channel_script.target_formats("0.6.2-dev.20261227.1.gaaaaaaaa"),
        )
        release, source_commit, version, tag = self.stable_release_fixture("0.6.1")
        validated = rolling_signer_script.validate_downloaded_release(
            self.output,
            release,
            source_commit,
            "tionis/vulcan",
            tag=tag,
            channel="stable",
            prerelease=False,
            release_kind="stable",
        )
        self.assertEqual(validated.version, "0.6.1")

    def test_stable_signer_requires_explicit_tag_commit_approval(self) -> None:
        update_command = (
            SCRIPT_ROOT.parents[1] / "vulcan-cli/src/commands/update.rs"
        ).read_text(encoding="utf-8")
        self.assertIn(stable_signer_script.STABLE_KEY_ID, update_command)
        self.assertIn(stable_signer_script.STABLE_PUBLIC_KEY, update_command)

        unused = [
            rolling_signer_script.Signer(
                "stable-2026-10", rolling_signer_script.SSHSIG_ALGORITHM, self.root / "unused.pub"
            )
        ]
        for tag in ("main", "v1.2.3-rc.1", "1.2.3"):
            with self.assertRaisesRegex(ValueError, "exactly v"):
                stable_signer_script.sign_stable_release(
                    "tionis/vulcan", tag, signers=unused, dry_run=True
                )
        with self.assertRaisesRegex(ValueError, "full lowercase"):
            stable_signer_script.sign_stable_release(
                "tionis/vulcan", "v1.2.3", signers=unused, expected_commit="abc123", dry_run=True
            )

        successful = [
            {
                "headSha": "c" * 40,
                "headBranch": "v1.2.3",
                "status": "completed",
                "conclusion": "success",
                "event": "push",
            }
        ]
        rolling_signer_script.validate_successful_runs(
            successful,
            "c" * 40,
            workflow="stable release",
            required_event="push",
            expected_head_branch="v1.2.3",
        )
        with self.assertRaisesRegex(ValueError, "no successful completed"):
            rolling_signer_script.validate_successful_runs(
                successful,
                "c" * 40,
                workflow="stable release",
                required_event="push",
                expected_head_branch="main",
            )

    # Stable signer: one run, one prompt --------------------------------------

    def stable_git_repository(
        self,
        version: str,
        *,
        subject: str | None = None,
        annotated: bool = True,
        on_main: bool = True,
    ) -> tuple[pathlib.Path, str, str | None]:
        """A clone with the release commit, its tag and `origin/main`."""
        repository = pathlib.Path(tempfile.mkdtemp(prefix="clone-", dir=self.root))
        environment = {
            **os.environ,
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "Release Test",
            "GIT_AUTHOR_EMAIL": "release@example.invalid",
            "GIT_COMMITTER_NAME": "Release Test",
            "GIT_COMMITTER_EMAIL": "release@example.invalid",
        }

        def git(*arguments: str) -> str:
            return subprocess.run(
                ["git", "-C", str(repository), *arguments],
                env=environment,
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()

        git("init", "-q", "-b", "main")
        git("commit", "-q", "--allow-empty", "-m", "Changelog: the last change")
        git("commit", "-q", "--allow-empty", "-m", subject or f"release: Vulcan {version}")
        commit = git("rev-parse", "HEAD")
        if on_main:
            git("update-ref", "refs/remotes/origin/main", "HEAD")
        else:
            git("update-ref", "refs/remotes/origin/main", "HEAD~1")
        tag = f"v{version}"
        if annotated:
            git("tag", "-a", tag, "-m", f"Vulcan {version}")
        else:
            git("tag", tag)
        tag_object = git("rev-parse", f"refs/tags/{tag}") if annotated else None
        return repository, commit, tag_object

    def stable_signing(
        self, version: str = "1.2.3", *, latest: str | None = "v1.2.2", **git_options: object
    ) -> types.SimpleNamespace:
        """A published, unsigned stable release, the clone that tagged it, two
        stand-in stable keys with the real keys' first trusting versions, and
        the fakes around the signer."""
        repository, commit, tag_object = self.stable_git_repository(version, **git_options)
        release, _, _, tag = self.stable_release_fixture(version, source_commit=commit)
        events: list = []
        keys = {}
        key_ring = {}
        key_directory = pathlib.Path(tempfile.mkdtemp(prefix="keys-", dir=self.root))
        for key_id, real in stable_signer_script.STABLE_KEY_RING.items():
            if real.algorithm == rolling_signer_script.ED25519_ALGORITHM:
                # A PEM file stands in for the CI secret.
                private = self.pem_key(key_id)
                keys[key_id] = private
                der = subprocess.run(
                    ["openssl", "pkey", "-in", str(private), "-pubout", "-outform", "DER"],
                    check=True,
                    capture_output=True,
                ).stdout
                raw = der[-32:]
            else:
                public = self.ssh_keypair(key_id, key_directory).with_suffix(".pub")
                keys[key_id] = public
                raw = rolling_signer_script.ssh_ed25519_public_key(
                    public.read_text(encoding="utf-8")
                )
            key_ring[key_id] = stable_signer_script.StableKey(
                base64.b64encode(raw).decode("ascii"), real.first_version, real.algorithm
            )
        signatures: list[list[str]] = []

        def sign(payload: bytes, signers: list) -> bytes:
            # Private key files stand in for the agent-held keys.
            events.append("sign")
            signatures.append([signer.key_id for signer in signers])
            return rolling_signer_script.signed_envelope(
                payload,
                [
                    signer._replace(path=signer.path.with_suffix(""))
                    if signer.algorithm == rolling_signer_script.SSHSIG_ALGORITHM
                    else signer
                    for signer in signers
                ],
            )

        def await_public(url: str, expected: bytes) -> float:
            events.append(("await", url))
            if fixture.propagation_error:
                raise ValueError(f"signed descriptor was uploaded, but {url} still did not serve it")
            return 1.5

        github = FakeGitHub(
            release, commit, self.output, events, tag_object=tag_object or "0" * 40, latest=latest
        )
        fixture = types.SimpleNamespace(
            repository=repository,
            commit=commit,
            tag_object=tag_object,
            tag=tag,
            version=version,
            events=events,
            keys=keys,
            key_ring=key_ring,
            signatures=signatures,
            sign=sign,
            await_public=await_public,
            github=github,
            terminal=FakeTerminal(events),
            propagation_error=False,
        )
        return fixture

    def stable_signers(self, fixture: types.SimpleNamespace, *key_ids: str) -> list:
        return [
            rolling_signer_script.Signer(
                key_id, fixture.key_ring[key_id].algorithm, fixture.keys[key_id]
            )
            for key_id in key_ids or ("stable-2026-10",)
        ]

    def sign_stable(self, fixture: types.SimpleNamespace, *key_ids: str, **options: object) -> dict:
        arguments = {
            "signers": self.stable_signers(fixture, *key_ids),
            "github": fixture.github,
            "terminal": fixture.terminal,
            "repository": fixture.repository,
            "key_ring": fixture.key_ring,
            "sign": fixture.sign,
            "await_public": fixture.await_public,
            **options,
        }
        return stable_signer_script.sign_stable_release("tionis/vulcan", fixture.tag, **arguments)

    def presign(self, fixture: types.SimpleNamespace, *key_ids: str) -> None:
        """Publish a signature as an earlier run would have."""
        name = update_channel_script.CANONICAL_DESCRIPTOR
        envelope = json.loads(fixture.github.files[name])
        signed = fixture.sign(base64.b64decode(envelope["payload"]), self.stable_signers(fixture, *key_ids))
        fixture.github.files[name] = signed
        for asset in fixture.github.release_data["assets"]:
            if asset["name"] == name:
                asset["size"] = len(signed)
        fixture.events.clear()
        fixture.signatures.clear()

    def test_stable_signer_signs_once_after_one_prompt_and_starts_publication(self) -> None:
        fixture = self.stable_signing()
        report = self.sign_stable(fixture)

        self.assertEqual(report["action"], "signed")
        self.assertEqual(fixture.signatures, [["stable-2026-10"]])
        self.assertEqual(fixture.terminal.asked, ["Sign and publish v1.2.3? [y/N] "])
        # Validate, prompt, recheck, sign, upload, promote, dispatch, then wait.
        self.assertEqual(
            fixture.events,
            [
                "release",
                "ask",
                "release",
                "sign",
                "upload",
                "promote",
                ("dispatch", "apt-repository.yml"),
                ("dispatch", "container-image.yml"),
                ("await", rolling_signer_script.latest_descriptor_url("tionis/vulcan")),
            ],
        )
        self.assertEqual(
            fixture.github.dispatched,
            [
                ("apt-repository.yml", "main", {"channel": "stable"}),
                ("container-image.yml", "main", {"channel": "stable"}),
            ],
        )
        self.assertEqual(report["package_publication"]["status"], "dispatched")
        self.assertIn(
            "gh run list --repo tionis/vulcan --workflow apt-repository.yml"
            " --event workflow_dispatch -L1",
            report["package_publication"]["find_runs"],
        )
        self.assertFalse(stable_signer_script.failed(report))

        # The report carries the post-signing checks.
        self.assertEqual(report["latest_tag"], "v1.2.3")
        self.assertEqual(report["signature_key_ids"], ["stable-2026-10"])
        self.assertEqual(report["public_propagation_seconds"], 1.5)
        self.assertEqual((report["tag_object"], report["subject"]), (fixture.tag_object, "release: Vulcan 1.2.3"))
        manifest = json.loads((self.output / "vulcan-1.2.3-manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(
            report["artifacts"], {record["name"]: record["sha256"] for record in manifest["artifacts"]}
        )
        linux = next(
            record["sha256"]
            for record in manifest["artifacts"]
            if record["kind"] == "archive" and record["target"] == "x86_64-unknown-linux-gnu"
        )
        summary = fixture.terminal.shown[0]
        for value in (fixture.tag_object, fixture.commit, "release: Vulcan 1.2.3", linux, "v1.2.2"):
            self.assertIn(value, summary)

        # What was uploaded verifies against the key ring.
        descriptor = self.root / "uploaded.json"
        descriptor.write_bytes(fixture.github.files[update_channel_script.CANONICAL_DESCRIPTOR])
        expected_keys = stable_signer_script.expected_stable_keys(fixture.key_ring)
        self.assertEqual(
            rolling_signer_script.verified_descriptor_commit(descriptor, expected_keys), fixture.commit
        )

    def test_stable_signer_refuses_without_a_terminal(self) -> None:
        fixture = self.stable_signing()
        fixture.terminal.available = False
        with self.assertRaisesRegex(ValueError, "without a terminal"):
            self.sign_stable(fixture)
        self.assertEqual(fixture.events, [])

    def test_stable_signer_signs_nothing_when_the_operator_declines(self) -> None:
        for answer in ("n", "", "no", "sure"):
            with self.subTest(answer=answer):
                fixture = self.stable_signing()
                fixture.terminal.answer = answer
                with self.assertRaisesRegex(ValueError, "declined; nothing was signed"):
                    self.sign_stable(fixture)
                self.assertEqual(fixture.signatures, [])
                self.assertEqual(fixture.github.uploads, [])
                self.assertEqual(fixture.github.latest, "v1.2.2")
                self.assertEqual(fixture.github.dispatched, [])
                shutil.rmtree(fixture.repository)
                shutil.rmtree(self.output)

    def test_stable_signer_rechecks_the_release_after_the_prompt(self) -> None:
        fixture = self.stable_signing()

        def replace_an_asset() -> None:
            fixture.github.release_data["assets"][0]["updated_at"] = "2026-09-02T13:00:00Z"

        fixture.terminal.on_ask = replace_an_asset
        with self.assertRaisesRegex(ValueError, "changed while it was being validated"):
            self.sign_stable(fixture)
        self.assertEqual(fixture.events, ["release", "ask", "release"])
        self.assertEqual(fixture.signatures, [])

    def test_stable_dry_run_never_calls_the_signer(self) -> None:
        fixture = self.stable_signing()
        # A dry run needs no terminal: the summary then goes to stderr.
        fixture.terminal.available = False
        report = self.sign_stable(fixture, dry_run=True)
        self.assertEqual(report["action"], "would_sign")
        self.assertTrue(report["dry_run"])
        self.assertEqual(fixture.signatures, [])
        self.assertEqual(fixture.terminal.asked, [])
        self.assertEqual(fixture.terminal.shown[-1], "NOT SIGNED — dry run")
        self.assertEqual(fixture.github.uploads, [])
        self.assertEqual(fixture.github.latest, "v1.2.2")
        self.assertEqual(fixture.github.dispatched, [])
        self.assertEqual(
            report["package_publication"], {"status": "not_started", "reason": "dry run"}
        )

    def test_stable_signer_verifies_an_existing_signature_without_the_key(self) -> None:
        fixture = self.stable_signing()
        self.presign(fixture)
        report = self.sign_stable(fixture)
        self.assertEqual(report["action"], "already_signed")
        self.assertEqual(report["signature_key_ids"], ["stable-2026-10"])
        self.assertEqual(fixture.signatures, [])
        self.assertEqual(fixture.terminal.asked, [])
        # A missed promotion is repaired, and publication starts.
        self.assertEqual(fixture.github.latest, "v1.2.3")
        self.assertEqual(report["latest_tag"], "v1.2.3")
        self.assertEqual(len(fixture.github.dispatched), 2)
        self.assertEqual(fixture.github.uploads, [])

        # Already latest: nothing to promote, publication still starts.
        fixture.github.dispatched.clear()
        fixture.events.clear()
        report = self.sign_stable(fixture)
        self.assertEqual(report["action"], "already_signed")
        self.assertNotIn("promote", fixture.events)
        self.assertEqual(len(fixture.github.dispatched), 2)

        # A dry run reports it and changes nothing.
        fixture.github.latest = "v1.2.2"
        fixture.github.dispatched.clear()
        report = self.sign_stable(fixture, dry_run=True)
        self.assertEqual(report["action"], "already_signed")
        self.assertEqual(fixture.github.latest, "v1.2.2")
        self.assertEqual(fixture.github.dispatched, [])

    def test_stable_signer_treats_a_ci_signature_as_already_signed(self) -> None:
        # CI signed first (ed25519 from a PEM file): a local run verifies the
        # signature with the key's own algorithm and never signs again.
        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        self.presign(fixture, "stable-ci-2027-01")
        report = self.sign_stable(fixture)
        self.assertEqual(report["action"], "already_signed")
        self.assertEqual(report["signature_key_ids"], ["stable-ci-2027-01"])
        self.assertEqual(fixture.signatures, [])
        self.assertEqual(fixture.terminal.asked, [])
        self.assertEqual(fixture.github.latest, "v0.7.2")

    def test_stable_signer_refuses_to_sign_locally_with_the_ci_key(self) -> None:
        fixture = self.stable_signing("0.7.1", latest="v0.7.0")
        with self.assertRaisesRegex(ValueError, "stable-ci-2027-01 signs only in CI"):
            self.sign_stable(fixture, "stable-ci-2027-01")
        self.assertEqual(fixture.events, [])
        self.assertEqual(fixture.signatures, [])

    def test_stable_signer_refuses_an_existing_signature_it_cannot_verify(self) -> None:
        fixture = self.stable_signing()
        self.presign(fixture)
        # Same key IDs, other keys: the signatures no longer verify.
        stranger = self.ssh_keypair("stranger").with_suffix(".pub")
        raw = rolling_signer_script.ssh_ed25519_public_key(stranger.read_text(encoding="utf-8"))
        fixture.key_ring["stable-2026-10"] = fixture.key_ring["stable-2026-10"]._replace(
            public_key=base64.b64encode(raw).decode("ascii")
        )
        fixture.keys["stable-2026-10"] = stranger
        with self.assertRaisesRegex(ValueError, "unexpected signed update descriptor.*signature is invalid"):
            self.sign_stable(fixture)
        self.assertEqual(fixture.signatures, [])
        self.assertEqual(fixture.github.latest, "v1.2.2")

    def test_stable_signer_key_choice_follows_the_pinned_keys_and_client_trust(self) -> None:
        # The real ring: a public key file must match the pinned standby key.
        other = self.ssh_keypair("not-the-standby").with_suffix(".pub")
        with self.assertRaisesRegex(ValueError, "does not match the compiled stable-channel public key"):
            stable_signer_script.sign_stable_release(
                "tionis/vulcan",
                "v1.2.3",
                signers=[
                    rolling_signer_script.Signer(
                        "stable-2026-12", rolling_signer_script.SSHSIG_ALGORITHM, other
                    )
                ],
                dry_run=True,
            )
        with self.assertRaisesRegex(ValueError, "does not accept key ID stable-2026-09"):
            stable_signer_script.sign_stable_release(
                "tionis/vulcan",
                "v1.2.3",
                signers=[
                    rolling_signer_script.Signer(
                        "stable-2026-09", rolling_signer_script.SSHSIG_ALGORITHM, other
                    )
                ],
                dry_run=True,
            )
        # The descriptor of a release is read by clients of older releases:
        # a key trusted from v0.7.1 may sign 0.7.2 alone, never 0.7.1 itself.
        check = stable_signer_script.check_key_trust
        check(["stable-2026-10"], "0.7.0")
        check(["stable-2026-10"], "0.7.1")
        check(["stable-2026-12"], "0.7.2")
        check(["stable-ci-2027-01"], "0.7.2")
        for version in ("0.7.0", "0.7.1"):
            with self.assertRaisesRegex(ValueError, r"stable-2026-12 \(trusted from v0\.7\.1\)"):
                check(["stable-2026-12"], version)
            with self.assertRaisesRegex(ValueError, r"stable-ci-2027-01 \(trusted from v0\.7\.1\)"):
                check(["stable-ci-2027-01"], version)
        check(["stable-2026-10", "stable-ci-2027-01"], "0.7.1")

        # 0.7.0 clients do not trust the standby key: alone it is refused,
        # beside stable-2026-10 it signs too.
        fixture = self.stable_signing("0.7.0", latest="v0.6.2")
        with self.assertRaisesRegex(ValueError, "trust none of the signing keys"):
            self.sign_stable(fixture, "stable-2026-12")
        self.assertEqual(fixture.events, [])
        report = self.sign_stable(fixture, "stable-2026-10", "stable-2026-12")
        self.assertEqual(report["action"], "signed")
        self.assertEqual(report["signature_key_ids"], ["stable-2026-10", "stable-2026-12"])
        self.assertEqual(fixture.signatures, [["stable-2026-10", "stable-2026-12"]])

    @unittest.skipUnless(hasattr(os, "openpty"), "needs a pseudo-terminal")
    def test_stable_signer_terminal_works_on_a_real_terminal(self) -> None:
        # Opening a terminal "r+" in text mode always fails, which made every
        # real signing run refuse with "without a terminal".
        controller, device = os.openpty()
        self.addCleanup(os.close, controller)
        self.addCleanup(os.close, device)
        terminal = stable_signer_script.Terminal(os.ttyname(device))
        self.addCleanup(terminal.close)
        self.assertTrue(terminal.available)
        os.write(controller, b"yes\n")
        self.assertEqual(terminal.ask("Sign? "), "yes")
        self.assertIn(b"Sign? ", os.read(controller, 1024))
        terminal.close()
        self.assertFalse(terminal.available)

        missing = stable_signer_script.Terminal(str(self.output / "no-such-tty"))
        self.assertFalse(missing.available)

    def test_stable_signer_takes_the_commit_from_the_local_annotated_tag(self) -> None:
        cases = [
            ({"annotated": False}, {}, "is lightweight"),
            ({"subject": "Changelog: not a release"}, {}, "not 'release: Vulcan 1.2.3'"),
            ({"on_main": False}, {}, "first-parent history of origin/main"),
            ({}, {"tag_object": "f" * 40}, "is not the local annotated tag object"),
            ({}, {"expected_commit": "e" * 40}, "does not match local tag"),
        ]
        for git_options, overrides, message in cases:
            with self.subTest(message=message):
                fixture = self.stable_signing(**git_options)
                options = {}
                if "tag_object" in overrides:
                    fixture.github.tag_object = overrides["tag_object"]
                if "expected_commit" in overrides:
                    options["expected_commit"] = overrides["expected_commit"]
                with self.assertRaisesRegex(ValueError, message):
                    self.sign_stable(fixture, **options)
                self.assertEqual(fixture.signatures, [])
                self.assertNotIn("release", fixture.events)
                shutil.rmtree(fixture.repository)
                shutil.rmtree(self.output)

        # Without a local tag only an independent --expected-commit will do.
        fixture = self.stable_signing()
        subprocess.run(
            ["git", "-C", str(fixture.repository), "tag", "-d", fixture.tag],
            check=True,
            capture_output=True,
        )
        with self.assertRaisesRegex(ValueError, "no local tag v1.2.3"):
            self.sign_stable(fixture)
        report = self.sign_stable(fixture, expected_commit=fixture.commit, dry_run=True)
        self.assertEqual((report["action"], report["tag_object"]), ("would_sign", None))

    def test_stable_signer_starts_publication_only_when_the_tag_is_latest(self) -> None:
        # Re-signing an older tag leaves `latest` alone and dispatches nothing.
        fixture = self.stable_signing(latest="v9.0.0")
        report = self.sign_stable(fixture)
        self.assertEqual(report["action"], "signed")
        self.assertEqual(fixture.github.latest, "v9.0.0")
        self.assertEqual(fixture.github.dispatched, [])
        self.assertEqual(
            report["package_publication"],
            {"status": "not_started", "reason": "v1.2.3 is not the latest release"},
        )
        self.assertIn(
            ("await", rolling_signer_script.public_descriptor_url("tionis/vulcan", "v1.2.3")),
            fixture.events,
        )

    def test_stable_signer_opt_out_skips_publication(self) -> None:
        fixture = self.stable_signing()
        report = self.sign_stable(fixture, publish_packages=False)
        self.assertEqual(fixture.github.latest, "v1.2.3")
        self.assertEqual(fixture.github.dispatched, [])
        self.assertEqual(report["package_publication"]["reason"], "--no-publish-packages")

    def test_stable_signer_dispatches_before_the_public_descriptor_wait(self) -> None:
        fixture = self.stable_signing()
        fixture.propagation_error = True
        report = self.sign_stable(fixture)
        self.assertEqual(report["action"], "signed")
        self.assertEqual(len(fixture.github.dispatched), 2)
        self.assertIsNone(report["public_propagation_seconds"])
        self.assertIn("still did not serve it", report["public_propagation_error"])
        self.assertTrue(stable_signer_script.failed(report))

    def test_stable_signer_keeps_the_signature_when_a_dispatch_fails(self) -> None:
        fixture = self.stable_signing()
        fixture.github.dispatch_failures.add("apt-repository.yml")
        report = self.sign_stable(fixture)
        self.assertEqual(report["action"], "signed")
        self.assertEqual(fixture.github.uploads, [update_channel_script.CANONICAL_DESCRIPTOR])
        self.assertEqual(fixture.github.latest, "v1.2.3")
        publication = report["package_publication"]
        self.assertEqual(publication["status"], "failed")
        self.assertEqual(
            publication["run_instead"],
            ["gh workflow run apt-repository.yml --repo tionis/vulcan --ref main -f channel=stable"],
        )
        self.assertIn("Actions write permission", publication["note"])
        # The container image still started.
        self.assertEqual([entry[0] for entry in fixture.github.dispatched], ["container-image.yml"])
        self.assertTrue(stable_signer_script.failed(report))

    def test_stable_signer_pairs_key_ids_with_public_key_files(self) -> None:
        directory = self.root / "release-signing"
        directory.mkdir()
        (directory / "stable-2026-10.pub").write_text("ssh-ed25519 AAAA\n", encoding="utf-8")
        signers = stable_signer_script.stable_signers(["stable-2026-10"], [], directory)
        self.assertEqual(signers[0].path, directory / "stable-2026-10.pub")
        self.assertEqual(signers[0].algorithm, rolling_signer_script.SSHSIG_ALGORITHM)
        with self.assertRaisesRegex(ValueError, "no public key for stable-2026-12"):
            stable_signer_script.stable_signers(["stable-2026-12"], [], directory)
        with self.assertRaisesRegex(ValueError, "once per --key-id"):
            stable_signer_script.stable_signers(
                ["stable-2026-10", "stable-2026-12"], [directory / "a.pub"], directory
            )
        explicit = stable_signer_script.stable_signers(
            ["stable-2026-12"], [directory / "elsewhere.pub"], directory
        )
        self.assertEqual(explicit[0].path, (directory / "elsewhere.pub").resolve())

    # Stable signer, CI mode ---------------------------------------------------

    CI_ENVIRONMENT = {
        "GITHUB_ACTIONS": "true",
        "GITHUB_SERVER_URL": "https://github.com",
        "GITHUB_REPOSITORY": "tionis/vulcan",
        "GITHUB_RUN_ID": "4242",
    }

    def sign_ci(self, fixture: types.SimpleNamespace, **options: object) -> dict:
        tag = options.pop("tag", fixture.tag)
        arguments = {
            "validate_only": False,
            "github": fixture.github,
            "key_ring": fixture.key_ring,
            "sign": fixture.sign,
            "await_public": fixture.await_public,
            "environ": self.CI_ENVIRONMENT,
            "show": fixture.terminal.show,
            **options,
        }
        if not arguments["validate_only"]:
            arguments.setdefault("signing_key", fixture.keys["stable-ci-2027-01"])
        return stable_signer_script.sign_stable_release_ci("tionis/vulcan", tag, **arguments)

    def validate_ci(self, fixture: types.SimpleNamespace, **options: object) -> dict:
        return self.sign_ci(fixture, validate_only=True, **options)

    def approved(self, fixture: types.SimpleNamespace) -> dict:
        """The summary the validate job prints, round-tripped as the job output."""
        report = self.validate_ci(fixture)
        fixture.events.clear()
        fixture.terminal.shown.clear()
        return json.loads(json.dumps(report["approval_summary"]))

    def test_ci_validate_only_needs_no_key_file_and_never_signs(self) -> None:
        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        fixture.keys["stable-ci-2027-01"].unlink()
        report = self.validate_ci(fixture)
        self.assertEqual(report["action"], "would_sign")
        self.assertTrue(report["dry_run"])
        self.assertTrue(report["validate_only"])
        self.assertEqual(report["mode"], "ci")
        self.assertIsNone(report["signed_by"])
        self.assertEqual(report["run_url"], "https://github.com/tionis/vulcan/actions/runs/4242")
        self.assertEqual(fixture.signatures, [])
        self.assertEqual(fixture.github.uploads, [])
        self.assertEqual(fixture.github.latest, "v0.7.1")
        self.assertEqual(fixture.github.dispatched, [])
        self.assertEqual(
            report["package_publication"], {"status": "not_started", "reason": "validation only"}
        )
        self.assertIn("NOT SIGNED", fixture.terminal.shown[-1])

        # The extended summary (§4): tag, tag object, commit, subject, version,
        # latest, and every manifest artifact's name, size and SHA-256.
        summary = report["approval_summary"]
        manifest = json.loads((self.output / "vulcan-0.7.2-manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(
            {
                key: summary[key]
                for key in ("tag", "tag_object", "source_commit", "subject", "version", "latest_tag")
            },
            {
                "tag": "v0.7.2",
                "tag_object": fixture.tag_object,
                "source_commit": fixture.commit,
                "subject": "release: Vulcan 0.7.2",
                "version": "0.7.2",
                "latest_tag": "v0.7.1",
            },
        )
        self.assertEqual(
            summary["assets"],
            [
                {"name": record["name"], "size": record["size"], "sha256": record["sha256"]}
                for record in sorted(manifest["artifacts"], key=lambda record: record["name"])
            ],
        )
        self.assertIn(fixture.tag_object, fixture.terminal.shown[0])

        # A validation-only run takes no key or approval.
        with self.assertRaisesRegex(ValueError, "takes neither"):
            self.validate_ci(fixture, signing_key=self.root / "key.pem")
        with self.assertRaisesRegex(ValueError, "takes neither"):
            self.validate_ci(fixture, approved_summary=summary)

    def test_ci_signs_once_when_the_approved_summary_matches(self) -> None:
        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        approved = self.approved(fixture)
        report = self.sign_ci(fixture, approved_summary=approved)
        self.assertEqual(report["action"], "signed")
        self.assertEqual(fixture.signatures, [["stable-ci-2027-01"]])
        self.assertEqual(report["signature_key_ids"], ["stable-ci-2027-01"])
        self.assertEqual(report["signed_by"], "ci")
        self.assertEqual(report["approval_summary"], approved)
        self.assertEqual(report["run_url"], "https://github.com/tionis/vulcan/actions/runs/4242")
        # Validate, compare, recheck, sign, upload, promote, dispatch, then wait.
        self.assertEqual(
            fixture.events,
            [
                "release",
                "release",
                "sign",
                "upload",
                "promote",
                ("dispatch", "apt-repository.yml"),
                ("dispatch", "container-image.yml"),
                ("await", rolling_signer_script.latest_descriptor_url("tionis/vulcan")),
            ],
        )
        self.assertEqual(report["package_publication"]["status"], "dispatched")
        self.assertEqual(fixture.github.latest, "v0.7.2")
        descriptor = self.root / "uploaded.json"
        descriptor.write_bytes(fixture.github.files[update_channel_script.CANONICAL_DESCRIPTOR])
        self.assertEqual(
            rolling_signer_script.verified_descriptor_commit(
                descriptor, stable_signer_script.expected_stable_keys(fixture.key_ring)
            ),
            fixture.commit,
        )

        # A rerun finds it signed and never signs again.
        fixture.events.clear()
        report = self.validate_ci(fixture)
        self.assertEqual(report["action"], "already_signed")
        self.assertEqual(report["signed_by"], "ci")
        self.assertIsNone(report["approval_summary"])
        self.assertEqual(fixture.signatures, [["stable-ci-2027-01"]])

    def test_ci_refuses_any_difference_from_the_approved_summary(self) -> None:
        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        approved = self.approved(fixture)
        changes = {
            "tag_object": lambda summary: summary.update(tag_object="f" * 40),
            "source_commit": lambda summary: summary.update(source_commit="e" * 40),
            "subject": lambda summary: summary.update(subject="release: Vulcan 0.7.3"),
            "assets": lambda summary: summary["assets"][0].update(sha256="0" * 64),
            "latest_tag": lambda summary: summary.update(latest_tag="v0.6.9"),
            "version": lambda summary: summary.update(version="0.7.3"),
        }
        for field, change in changes.items():
            with self.subTest(field=field):
                stale = json.loads(json.dumps(approved))
                change(stale)
                with self.assertRaisesRegex(
                    ValueError, rf"no longer matches the approved summary \({field} changed\)"
                ):
                    self.sign_ci(fixture, approved_summary=stale)
                self.assertEqual(fixture.signatures, [])
                self.assertEqual(fixture.github.uploads, [])
                self.assertEqual(fixture.github.latest, "v0.7.1")
                self.assertEqual(fixture.github.dispatched, [])
        # An extra or missing field differs too.
        with self.assertRaisesRegex(ValueError, r"\(extra changed\)"):
            self.sign_ci(fixture, approved_summary={**approved, "extra": 1})

        # Another release promoted while the approval waited.
        fixture.github.latest = "v0.7.1-other"
        with self.assertRaisesRegex(ValueError, r"\(latest_tag changed\)"):
            self.sign_ci(fixture, approved_summary=approved)
        self.assertEqual(fixture.signatures, [])

    def test_ci_signing_needs_a_key_file_and_an_approved_summary(self) -> None:
        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        approved = self.approved(fixture)
        with self.assertRaisesRegex(ValueError, "needs --signing-key and --approved-summary"):
            self.sign_ci(fixture)
        with self.assertRaisesRegex(ValueError, "needs --signing-key and --approved-summary"):
            self.sign_ci(fixture, signing_key=None, approved_summary=approved)
        # The key file must hold the pinned CI key.
        with self.assertRaisesRegex(ValueError, "does not match the compiled stable-channel"):
            self.sign_ci(fixture, signing_key=self.pem_key("other"), approved_summary=approved)
        self.assertEqual(fixture.events, [])
        self.assertEqual(fixture.signatures, [])

    def test_ci_requires_github_actions(self) -> None:
        fixture = self.stable_signing("0.7.1", latest="v0.7.0")
        for environ in ({}, {"GITHUB_ACTIONS": "false"}, {"GITHUB_ACTIONS": "1"}):
            with self.subTest(environ=environ):
                with self.assertRaisesRegex(ValueError, "only in GitHub Actions"):
                    self.validate_ci(fixture, environ=environ)
        self.assertEqual(fixture.events, [])

    def test_ci_signs_only_with_pem_held_keys_the_release_trusts(self) -> None:
        fixture = self.stable_signing("0.7.1", latest="v0.7.0")
        for key_id in ("stable-2026-10", "stable-2026-12"):
            with self.subTest(key_id=key_id):
                with self.assertRaisesRegex(ValueError, f"{key_id} signs only locally"):
                    self.validate_ci(fixture, key_id=key_id)
        with self.assertRaisesRegex(ValueError, "does not accept key ID stable-2026-09"):
            self.validate_ci(fixture, key_id="stable-2026-09")
        self.assertEqual(fixture.events, [])
        self.assertEqual(stable_signer_script.CI_SIGNING_KEY_IDS, ["stable-ci-2027-01"])

        # 0.7.0 clients do not trust the CI key, and CI signs alone.
        fixture = self.stable_signing("0.7.0", latest="v0.6.2")
        with self.assertRaisesRegex(ValueError, r"stable-ci-2027-01 \(trusted from v0\.7\.1\)"):
            self.validate_ci(fixture)
        self.assertEqual(fixture.events, [])

    def test_ci_treats_an_operator_signature_as_already_signed(self) -> None:
        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        self.presign(fixture, "stable-2026-10")
        report = self.validate_ci(fixture)
        self.assertEqual(report["action"], "already_signed")
        self.assertEqual(report["signature_key_ids"], ["stable-2026-10"])
        self.assertEqual(report["signed_by"], "operator")
        self.assertIsNone(report["approval_summary"])
        self.assertEqual(fixture.github.latest, "v0.7.1")
        self.assertIn("already signed by stable-2026-10", fixture.terminal.shown[-1])

        # The sign job, approved before the operator signed, completes the
        # promotion and publication without signing again.
        report = self.sign_ci(fixture, approved_summary={"stale": True})
        self.assertEqual(report["action"], "already_signed")
        self.assertEqual(fixture.signatures, [])
        self.assertEqual(fixture.github.uploads, [])
        self.assertEqual(fixture.github.latest, "v0.7.2")
        self.assertEqual(len(fixture.github.dispatched), 2)

    def test_local_signer_reports_a_ci_signature_as_signed_by_ci(self) -> None:
        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        self.presign(fixture, "stable-ci-2027-01")
        self.assertEqual(self.sign_stable(fixture)["signed_by"], "ci")
        shutil.rmtree(fixture.repository)
        shutil.rmtree(self.output)
        fixture = self.stable_signing("0.7.2", latest="v0.7.2")
        self.assertEqual(self.sign_stable(fixture)["signed_by"], "operator")

    def test_ci_checks_the_tag_through_the_github_api(self) -> None:
        def lightweight(github: FakeGitHub) -> None:
            github.tag_type = "commit"

        def wrong_subject(github: FakeGitHub) -> None:
            github.message = "Changelog: not a release\n"

        def merged_side_branch(github: FakeGitHub) -> None:
            # Reachable from main, but only through a merge's second parent.
            github.main_history = [
                ("c" * 40, ["d" * 40, github.commit_id]),
                (github.commit_id, ["d" * 40]),
                ("d" * 40, []),
            ]

        def off_main(github: FakeGitHub) -> None:
            github.main_history = [("c" * 40, ["d" * 40]), ("d" * 40, [])]

        def no_release_run(github: FakeGitHub) -> None:
            github.run_list = []

        def failed_release_run(github: FakeGitHub) -> None:
            github.run_list = [
                {
                    "headSha": github.commit_id,
                    "headBranch": github.release_data["tag_name"],
                    "status": "completed",
                    "conclusion": "failure",
                    "event": "push",
                }
            ]

        def dispatched_release_run(github: FakeGitHub) -> None:
            github.run_list = [
                {
                    "headSha": github.commit_id,
                    "headBranch": github.release_data["tag_name"],
                    "status": "completed",
                    "conclusion": "success",
                    "event": "workflow_dispatch",
                }
            ]

        cases = [
            (lightweight, "is lightweight"),
            (wrong_subject, "not 'release: Vulcan 0.7.2'"),
            (merged_side_branch, "not on the first-parent history of main"),
            (off_main, "not on the first-parent history of main"),
            (no_release_run, "no successful completed stable release run"),
            (failed_release_run, "no successful completed stable release run"),
            (dispatched_release_run, "no successful completed stable release run"),
        ]
        for change, message in cases:
            with self.subTest(message=message, change=change.__name__):
                fixture = self.stable_signing("0.7.2", latest="v0.7.1")
                change(fixture.github)
                with self.assertRaisesRegex(ValueError, message):
                    self.validate_ci(fixture)
                self.assertEqual(fixture.signatures, [])
                shutil.rmtree(fixture.repository)
                shutil.rmtree(self.output)

        fixture = self.stable_signing("0.7.2", latest="v0.7.1")
        for tag in ("v0.7", "0.7.2", "v0.7.2-rc.1", "rolling-main"):
            with self.subTest(tag=tag):
                with self.assertRaisesRegex(ValueError, "exactly v<major>.<minor>.<patch>"):
                    self.validate_ci(fixture, tag=tag)
        self.assertEqual(fixture.events, [])

        # The walk follows first parents across pages.
        fixture.github.main_history = [
            (f"{index:040x}", [f"{index + 1:040x}"]) for index in range(1, 250)
        ] + [(f"{250:040x}", [fixture.commit]), (fixture.commit, [])]
        self.assertEqual(self.validate_ci(fixture)["action"], "would_sign")
        self.assertFalse(
            stable_signer_script.on_first_parent_history(fixture.github, "9" * 40, max_pages=3)
        )
        with self.assertRaisesRegex(ValueError, "newest 200 commits"):
            stable_signer_script.on_first_parent_history(fixture.github, "9" * 40, max_pages=2)

    def test_ci_accepts_only_successful_release_push_runs_on_a_version_tag(self) -> None:
        good = {
            "workflow_run": {
                "path": ".github/workflows/release.yml",
                "event": "push",
                "conclusion": "success",
                "head_branch": "v0.7.2",
            }
        }
        self.assertEqual(stable_signer_script.workflow_run_tag(good), "v0.7.2")
        cases = [
            ({"event": "workflow_dispatch"}, "not a push"),
            ({"event": "pull_request"}, "not a push"),
            ({"conclusion": "failure"}, "concluded 'failure'"),
            ({"conclusion": "cancelled"}, "concluded 'cancelled'"),
            ({"head_branch": "main"}, "not a v<major>.<minor>.<patch> tag"),
            ({"head_branch": "v0.7.2-rc.1"}, "not a v<major>.<minor>.<patch> tag"),
            ({"head_branch": None}, "not a v<major>.<minor>.<patch> tag"),
            ({"path": ".github/workflows/ci.yml"}, "not .github/workflows/release.yml"),
        ]
        for change, message in cases:
            with self.subTest(change=change):
                event = {"workflow_run": {**good["workflow_run"], **change}}
                with self.assertRaisesRegex(ValueError, message):
                    stable_signer_script.workflow_run_tag(event)
        with self.assertRaisesRegex(ValueError, "not a workflow_run event"):
            stable_signer_script.workflow_run_tag({"inputs": {"tag": "v0.7.2"}})

        # From the job's environment: only workflow_run jobs read the event.
        event_path = self.root / "event.json"
        event_path.write_text(json.dumps(good), encoding="utf-8")
        environ = {"GITHUB_EVENT_NAME": "workflow_run", "GITHUB_EVENT_PATH": str(event_path)}
        self.assertEqual(stable_signer_script.event_tag(environ), "v0.7.2")
        self.assertIsNone(
            stable_signer_script.event_tag({**environ, "GITHUB_EVENT_NAME": "workflow_dispatch"})
        )
        event_path.write_text(
            json.dumps({"workflow_run": {**good["workflow_run"], "conclusion": "failure"}}),
            encoding="utf-8",
        )
        with self.assertRaisesRegex(ValueError, "concluded 'failure'"):
            stable_signer_script.event_tag(environ)

    def test_stable_signer_command_line_keeps_the_modes_apart(self) -> None:
        script = SCRIPT_ROOT / "sign_stable_release.py"
        environment = {
            key: value for key, value in os.environ.items() if not key.startswith("GITHUB_")
        }

        def invoke(*arguments: str) -> subprocess.CompletedProcess:
            return subprocess.run(
                [sys.executable, str(script), *arguments],
                env=environment,
                capture_output=True,
                text=True,
                stdin=subprocess.DEVNULL,
            )

        cases = [
            (["--tag", "v0.7.2", "--validate-only"], "--validate-only needs --ci"),
            (["--tag", "v0.7.2", "--approved-summary", "{}"], "--approved-summary needs --ci"),
            (["--tag", "v0.7.2", "--key-id", "stable-ci-2027-01"], "signs only in CI"),
            (["--ci", "--validate-only", "--tag", "v0.7.2", "--dry-run"], "does not take --dry-run"),
            (["--ci", "--tag", "v0.7.2", "--approved-summary", "[1]"], "must be a JSON object"),
            (["--ci", "--validate-only"], "--tag is required outside a workflow_run job"),
            (["--ci", "--validate-only", "--tag", "v0.7.2"], "only in GitHub Actions"),
        ]
        for arguments, message in cases:
            with self.subTest(arguments=arguments):
                result = invoke(*arguments)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertEqual(result.stdout, "")

    def test_release_workflows_publish_bounded_update_channels(self) -> None:
        workflows = SCRIPT_ROOT.parents[1] / ".github/workflows"
        stable = (workflows / "release.yml").read_text(encoding="utf-8")
        rolling = (workflows / "rolling-release.yml").read_text(encoding="utf-8")
        signer = (workflows / "sign-rolling-release.yml").read_text(encoding="utf-8")

        self.assertIn("scripts/release/update_channel.py", stable)
        self.assertIn("--channel stable", stable)
        self.assertNotIn("--signing-key", stable)
        self.assertIn("make_latest: false", stable)
        self.assertIn('cron: "17 3 * * *"', rolling)
        self.assertIn("workflow_dispatch:", rolling)
        self.assertIn('cron: "17 15 * * *"', rolling)
        self.assertIn("ref: ${{ github.sha }}", rolling)
        self.assertIn("scripts/release/rolling_gate.py", rolling)
        self.assertIn("dry_run:", rolling)
        self.assertIn("name: rolling-release-gate", rolling)
        self.assertIn("VULCAN_UPDATE_CHANNEL: main", rolling)
        self.assertIn("--channel main", rolling)
        self.assertIn("refs/tags/rolling-main", rolling)
        self.assertIn("tag_name: rolling-main", rolling)
        self.assertIn("target_commitish: ${{ needs.gate.outputs.source_commit }}", rolling)
        self.assertIn("Ensure the fixed rolling channel tag exists", rolling)
        self.assertIn("releases/download/rolling-main", rolling)
        self.assertIn("git push origin :refs/tags/main", rolling)
        self.assertNotIn("git tag --force main", rolling)
        self.assertNotIn("git tag --force rolling-main", rolling)
        self.assertNotIn("refs/tags/rolling-main --force", rolling)
        self.assertNotIn("git push origin refs/tags/main --force", rolling)
        self.assertNotIn("tag_name: main", rolling)
        self.assertIn("retention-days: 1", rolling)
        self.assertIn("scripts/release/rolling_prune.py", rolling)
        self.assertIn("rolling_prune.py verify", rolling)
        self.assertIn("rolling_prune.py prune", rolling)
        self.assertLess(
            rolling.index("Verify the uploaded rolling assets"),
            rolling.index("Prune superseded rolling assets"),
        )
        self.assertIn("--staged", rolling)
        self.assertIn("vulcan-update-channel.unsigned.json", rolling)
        self.assertIn("hosted signing workflow", rolling)
        self.assertNotIn("--signing-key", rolling)
        self.assertNotIn("cargo test --workspace", rolling)
        self.assertIn("workflow_run:", signer)
        self.assertIn("Rolling main release", signer)
        self.assertIn("environment: rolling-release-signing", signer)
        self.assertIn("VULCAN_MAIN_UPDATE_SIGNING_KEY_PEM", signer)
        self.assertIn("github.event.workflow_run.conclusion == 'success'", signer)
        self.assertIn("github.event.workflow_run.head_sha", signer)
        self.assertIn('test "$WORKFLOW_BRANCH" = "main"', signer)
        self.assertIn("--name rolling-release-gate", signer)
        self.assertIn("ref: ${{ steps.source.outputs.run_commit }}", signer)
        self.assertIn("git rev-list --first-parent HEAD", signer)
        self.assertIn("--rolling-run-commit", signer)
        self.assertIn("$RUNNER_TEMP/vulcan-main-update-signing-key.pem", signer)
        self.assertIn("unset VULCAN_MAIN_UPDATE_SIGNING_KEY_PEM", signer)
        self.assertIn("trap 'rm -f", signer)
        self.assertIn("--expected-commit", signer)
        self.assertIn("scripts/release/sign_rolling_release.py", signer)
        self.assertNotIn("systemctl", signer)
        self.assertNotIn("main-2026-09.pem", signer)
        self.assertLess(
            rolling.index("Publish rolling prerelease"),
            rolling.index("Prune superseded rolling assets"),
        )

    def test_android_release_builds_enable_full_features_and_compiler_workarounds(
        self,
    ) -> None:
        workflows = SCRIPT_ROOT.parents[1] / ".github/workflows"
        for name in ("release.yml", "rolling-release.yml"):
            workflow = (workflows / name).read_text(encoding="utf-8")
            android_matrix = workflow.split(
                "- target: aarch64-linux-android", maxsplit=1
            )[1].split("- target: x86_64-apple-darwin", maxsplit=1)[0]
            self.assertIn("cargo_flags: --features rquickjs/bindgen", android_matrix)
            self.assertNotIn("--no-default-features", android_matrix)

            android_setup = workflow.split(
                "- name: Configure Android NDK toolchain", maxsplit=1
            )[1].split("- name: Cache cargo registry", maxsplit=1)[0]
            self.assertIn('for candidate in "$host_root/lib" "$host_root/lib64"', android_setup)
            self.assertIn('if [[ -e "$candidate/libclang.so" ]]', android_setup)
            self.assertIn('test -n "$libclang"', android_setup)
            self.assertNotIn('libclang="$ANDROID_NDK_LATEST_HOME', android_setup)
            self.assertIn("LIBCLANG_PATH=$libclang", android_setup)
            self.assertIn(
                "BINDGEN_EXTRA_CLANG_ARGS=--sysroot=$sysroot --target=aarch64-linux-android24",
                android_setup,
            )
            self.assertIn(
                "RUSTFLAGS=-Cllvm-args=--vectorize-slp=false", android_setup
            )

            android_linkage = workflow.split(
                "- name: Verify Android architecture and QuickJS linkage", maxsplit=1
            )[1].split("- name: Build canonical archive", maxsplit=1)[0]
            self.assertIn("llvm-readelf", android_linkage)
            self.assertIn("Machine:.*AArch64", android_linkage)
            self.assertIn("JS_NewRuntime", android_linkage)
            self.assertIn("JS_Eval", android_linkage)

    def test_android_ndk_setup_accepts_current_and_legacy_libclang_layouts(
        self,
    ) -> None:
        workflows = SCRIPT_ROOT.parents[1] / ".github/workflows"
        for name in ("release.yml", "rolling-release.yml"):
            workflow = (workflows / name).read_text(encoding="utf-8")
            android_setup = workflow.split(
                "- name: Configure Android NDK toolchain", maxsplit=1
            )[1].split("- name: Cache cargo registry", maxsplit=1)[0]
            script = textwrap.dedent(android_setup.split("run: |", maxsplit=1)[1])

            for library_directory in ("lib", "lib64"):
                ndk = self.root / f"{name}-{library_directory}"
                host_root = ndk / "toolchains/llvm/prebuilt/linux-x86_64"
                toolchain = host_root / "bin"
                toolchain.mkdir(parents=True)
                (host_root / "sysroot").mkdir()
                libclang = host_root / library_directory
                libclang.mkdir()
                (libclang / "libclang.so").touch()
                clang = toolchain / "aarch64-linux-android24-clang"
                clang.touch()
                clang.chmod(0o755)
                github_env = self.root / f"{name}-{library_directory}.env"
                environment = os.environ.copy()
                environment["ANDROID_NDK_LATEST_HOME"] = str(ndk)
                environment["GITHUB_ENV"] = str(github_env)

                subprocess.run(
                    ["bash", "-eu", "-o", "pipefail", "-c", script],
                    check=True,
                    env=environment,
                )

                self.assertIn(
                    f"LIBCLANG_PATH={libclang}",
                    github_env.read_text(encoding="utf-8"),
                )

    def test_android_termux_smoke_exercises_full_feature_binary(self) -> None:
        smoke = SCRIPT_ROOT / "smoke_android_termux.sh"
        subprocess.run(["sh", "-n", str(smoke)], check=True)

        fake_bin = self.root / "android-smoke-bin"
        fake_bin.mkdir()
        uname = fake_bin / "uname"
        uname.write_text(
            '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; *) exit 2 ;; esac\n',
            encoding="utf-8",
        )
        uname.chmod(0o755)
        git = fake_bin / "git"
        git.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        git.chmod(0o755)
        vulcan = fake_bin / "vulcan"
        vulcan.write_text(
            """#!/usr/bin/env python3
import sys

if "--version" in sys.argv:
    print("vulcan 1.2.3")
elif "run" in sys.argv:
    print("2")
""",
            encoding="utf-8",
        )
        vulcan.chmod(0o755)
        prefix = self.root / "data/data/com.termux/files/usr"
        (prefix / "tmp").mkdir(parents=True)
        environment = os.environ.copy()
        environment["PATH"] = f"{fake_bin}{os.pathsep}{environment['PATH']}"
        environment["PREFIX"] = str(prefix)

        result = subprocess.run(
            ["sh", str(smoke), str(vulcan)],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=environment,
        )

        self.assertIn("Android runtime smoke passed", result.stdout)
        self.assertIn("QuickJS, vectors, and sync doctor", result.stdout)

        environment["PREFIX"] = str(self.root / "ordinary-prefix")
        rejected = subprocess.run(
            ["sh", str(smoke), str(vulcan)],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=environment,
        )
        self.assertEqual(rejected.returncode, 2)
        self.assertIn("must run inside Termux", rejected.stderr)


if __name__ == "__main__":
    unittest.main()
