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
        self, version: str = "1.2.3"
    ) -> tuple[dict, str, str, str]:
        source_commit = "b" * 40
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

    def ssh_keypair(self, name: str) -> pathlib.Path:
        key = self.root / name
        subprocess.run(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", name, "-f", str(key)],
            check=True,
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
        self.assertIn(stable_signer_script.STABLE_KEY_ID, cli)
        self.assertIn(stable_signer_script.STABLE_PUBLIC_KEY, cli)
        # The retired file-held key must stay untrusted and unusable.
        self.assertNotIn('"stable-2026-09"', cli)
        self.assertNotIn("sOrBt76ruZ2kSR+4glX9k/ZjSoS1YSvmK9yMSVCiWpE=", cli)
        self.assertEqual(
            stable_signer_script.STABLE_KEYS,
            {"stable-2026-10": (rolling_signer_script.SSHSIG_ALGORITHM, stable_signer_script.STABLE_PUBLIC_KEY)},
        )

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
            rolling_prune_script.superseded_assets(release, current, retained),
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

        with self.assertRaisesRegex(ValueError, "exactly v"):
            stable_signer_script.sign_stable_release(
                "tionis/vulcan",
                "main",
                "a" * 40,
                self.root / "unused.pub",
                True,
            )
        with self.assertRaisesRegex(ValueError, "full lowercase"):
            stable_signer_script.sign_stable_release(
                "tionis/vulcan",
                "v1.2.3",
                "abc123",
                self.root / "unused.pub",
                True,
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
        self.assertIn("--published-descriptor", rolling)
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
