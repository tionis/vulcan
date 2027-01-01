from __future__ import annotations

import base64
import importlib.util
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


SCRIPT_ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPT_ROOT))


def load_script(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPT_ROOT / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


apt = load_script("apt_repository")
package_script = load_script("package")
package_deb_script = load_script("package_deb")
HAS_DPKG = shutil.which("dpkg-deb") is not None and shutil.which("dpkg") is not None
HAS_APT = HAS_DPKG and shutil.which("apt-get") is not None and shutil.which("gpg") is not None


def generate_gpg_key(home: pathlib.Path) -> tuple[str, str]:
    """A throwaway signing key: returns (fingerprint, armored private key)."""
    home.mkdir(mode=0o700)
    env = {**os.environ, "GNUPGHOME": str(home)}
    subprocess.run(
        ["gpg", "--batch", "--quiet", "--passphrase", "", "--quick-gen-key",
         "Vulcan apt test", "ed25519", "sign", "never"],
        env=env, check=True, capture_output=True,
    )
    listed = subprocess.run(
        ["gpg", "--batch", "--with-colons", "--list-secret-keys"],
        env=env, check=True, capture_output=True, text=True,
    ).stdout
    fingerprint = next(line.split(":")[9] for line in listed.splitlines() if line.startswith("fpr:"))
    private = subprocess.run(
        ["gpg", "--batch", "--armor", "--export-secret-keys", fingerprint],
        env=env, check=True, capture_output=True, text=True,
    ).stdout
    public = subprocess.run(
        ["gpg", "--batch", "--armor", "--export", fingerprint],
        env=env, check=True, capture_output=True, text=True,
    ).stdout
    (home / "public.asc").write_text(public, encoding="ascii")
    return fingerprint, private


def stanza(version: str, architecture: str = "amd64") -> "apt.Stanza":
    filename = f"vulcan_{version}_{architecture}.deb".replace("~", ".")
    return apt.stanza_from_text(
        f"Package: vulcan\nVersion: {version}\nArchitecture: {architecture}\n"
        f"Filename: {filename}\nSHA256: {'0' * 64}\n"
    )


class AptRepositoryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def build_deb(self, version: str, target: str = "x86_64-unknown-linux-gnu") -> pathlib.Path:
        source = self.root / "source"
        assets = self.root / "assets"
        if not source.exists():
            (source / "docs").mkdir(parents=True)
            for name in ("README.md", "LICENSE-MIT", "LICENSE-APACHE"):
                (source / name).write_text(name + "\n", encoding="utf-8")
            (source / "docs/installation.md").write_text("Install\n", encoding="utf-8")
            for name in package_script.ASSET_FILES:
                path = assets / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(name + "\n", encoding="utf-8")
        binary = self.root / "vulcan"
        header = bytearray(64)
        header[:6] = b"\x7fELF\x02\x01"
        header[18:20] = package_deb_script.TARGET_ELF_MACHINES[target].to_bytes(2, "little")
        binary.write_bytes(header)
        os.chmod(binary, 0o755)
        output = self.root / f"out-{version}-{target}"
        return package_deb_script.package(binary, assets, source, output, target, version)

    def test_a_half_pruned_rolling_release_names_the_recovery(self) -> None:
        release = {
            "tag_name": "rolling-main",
            "assets": [{"name": apt.signer.CANONICAL_DESCRIPTOR, "label": ""}],
        }
        failure = ValueError("rolling release carries more than one Vulcan manifest: a, b")
        for channel, recovery in (("rolling", True), ("stable", False)):
            with (
                mock.patch.object(apt, "gh"),
                mock.patch.object(apt, "verified_descriptor_commit", return_value="a" * 40),
                mock.patch.object(
                    apt.signer, "validate_downloaded_release", side_effect=failure
                ),
                self.assertRaises(ValueError) as raised,
            ):
                apt.validated_packages(
                    "tionis/vulcan", apt.CHANNELS[channel], release, "a" * 40, self.root
                )
            message = str(raised.exception)
            self.assertIn("more than one Vulcan manifest: a, b", message)
            self.assertEqual("rerun that run's failed jobs" in message, recovery, message)

    def test_the_committed_public_key_is_the_pinned_signing_key(self) -> None:
        if shutil.which("gpg") is None:
            self.skipTest("gpg is not installed")
        shown = subprocess.run(
            ["gpg", "--batch", "--with-colons", "--import-options", "show-only", "--import",
             str(apt.KEYRING_PATH)],
            check=True, capture_output=True, text=True,
        ).stdout
        fingerprints = [line.split(":")[9] for line in shown.splitlines() if line.startswith("fpr:")]
        self.assertEqual(fingerprints[0], apt.APT_KEY_FINGERPRINT)

    @unittest.skipUnless(HAS_DPKG, "dpkg is not installed")
    def test_merge_keeps_the_newest_builds_per_architecture(self) -> None:
        existing = [stanza(f"0.4.1~dev.2026120{day}.1.gabc-1") for day in range(1, 6)]
        existing.append(stanza("0.4.1~dev.20261201.1.gabc-1", "arm64"))
        new = [stanza("0.4.1~dev.20261206.1.gabc-1")]
        kept, pruned = apt.merge(existing, new, keep=3)
        self.assertEqual(
            [entry.version for entry in kept if entry.architecture == "amd64"],
            [f"0.4.1~dev.2026120{day}.1.gabc-1" for day in (6, 5, 4)],
        )
        self.assertEqual([entry.architecture for entry in kept].count("arm64"), 1)
        self.assertEqual(
            pruned,
            [f"vulcan_0.4.1.dev.2026120{day}.1.gabc-1_amd64.deb" for day in (1, 2, 3)],
        )
        # A stable release sorts after its own prereleases.
        kept, _ = apt.merge([stanza("0.5.0~dev.20261230.9.gabc-1")], [stanza("0.5.0-1")], keep=1)
        self.assertEqual(kept[0].version, "0.5.0-1")

    def test_release_lists_every_index_with_its_hashes(self) -> None:
        channel = apt.CHANNELS["rolling"]
        files = apt.repository_files(channel, [stanza("1.0.0-1")], "Sun, 06 Dec 2026 00:00:00 GMT")
        release = files["Release"].decode()
        self.assertIn("Suite: rolling\n", release)
        self.assertIn("Architectures: amd64 arm64\n", release)
        self.assertNotIn("Valid-Until", release)
        for name in ("Packages", "Packages.gz"):
            self.assertIn(f" {len(files[name])} {name}\n", release)
        self.assertEqual(apt.parse_packages(files["Packages"].decode())[0].version, "1.0.0-1")

    def test_descriptor_signatures_must_be_valid_and_from_the_channel_key(self) -> None:
        private = self.root / "key.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-out", str(private)],
                       check=True, capture_output=True)
        der = subprocess.run(["openssl", "pkey", "-in", str(private), "-pubout", "-outform", "DER"],
                             check=True, capture_output=True).stdout
        public = base64.b64encode(der[-32:]).decode()
        commit = "a" * 40
        payload = json.dumps({"source_commit": commit}, separators=(",", ":")).encode()
        signature = apt.signer.update_channel.sign_payload(payload, private)

        def descriptor(body: bytes, key_id: str = "test") -> pathlib.Path:
            path = self.root / "descriptor.json"
            path.write_text(json.dumps({
                "schema_version": 1,
                "payload": base64.b64encode(body).decode(),
                "signatures": [{"algorithm": "ed25519", "key_id": key_id,
                                "signature": base64.b64encode(signature).decode()}],
            }), encoding="utf-8")
            return path

        keys = {"test": ("ed25519", public)}
        self.assertEqual(apt.verified_descriptor_commit(descriptor(payload), keys), commit)
        tampered = payload.replace(b"a", b"b")
        with self.assertRaisesRegex(ValueError, "signature is invalid"):
            apt.verified_descriptor_commit(descriptor(tampered), keys)
        with self.assertRaisesRegex(ValueError, "unexpected key"):
            apt.verified_descriptor_commit(descriptor(payload, "other"), keys)
        unsigned = self.root / "unsigned.json"
        unsigned.write_text(json.dumps({"schema_version": 1, "payload": "", "signatures": []}))
        with self.assertRaisesRegex(ValueError, "not signed"):
            apt.verified_descriptor_commit(unsigned, keys)

    def test_stable_channel_accepts_a_descriptor_signed_only_by_the_ci_key(self) -> None:
        # The CI key signs with raw ed25519, the card keys with sshsig: the stable
        # channel verifies each with its own algorithm.
        keys = dict(apt.CHANNELS["stable"].expected_keys)
        self.assertEqual(keys["stable-ci-2027-01"][0], "ed25519")
        self.assertEqual(keys["stable-2026-10"][0], "sshsig-ed25519")
        private = self.root / "ci.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-out", str(private)],
                       check=True, capture_output=True)
        der = subprocess.run(["openssl", "pkey", "-in", str(private), "-pubout", "-outform", "DER"],
                             check=True, capture_output=True).stdout
        keys["stable-ci-2027-01"] = ("ed25519", base64.b64encode(der[-32:]).decode())
        commit = "c" * 40
        payload = json.dumps({"source_commit": commit}, separators=(",", ":")).encode()
        signature = apt.signer.update_channel.sign_payload(payload, private)
        path = self.root / "ci-descriptor.json"
        path.write_text(json.dumps({
            "schema_version": 1,
            "payload": base64.b64encode(payload).decode(),
            "signatures": [{"algorithm": "ed25519", "key_id": "stable-ci-2027-01",
                            "signature": base64.b64encode(signature).decode()}],
        }), encoding="utf-8")
        self.assertEqual(apt.verified_descriptor_commit(path, keys), commit)

    @unittest.skipUnless(HAS_APT, "apt-get, dpkg and gpg are needed")
    def test_apt_accepts_the_signed_repository_and_rejects_a_tampered_one(self) -> None:
        fingerprint, private = generate_gpg_key(self.root / "gnupg")
        with self.assertRaisesRegex(ValueError, "pinned fingerprint"):
            apt.AptSigner(private, fingerprint="0" * 40)

        repository = self.root / "repository"
        repository.mkdir()
        stanzas = []
        for version, target in (
            ("0.4.1-dev.20261205.124.g50fe49c0", "x86_64-unknown-linux-gnu"),
            ("0.4.1-dev.20261206.125.g61dde9b1", "x86_64-unknown-linux-gnu"),
            ("0.4.1-dev.20261206.125.g61dde9b1", "aarch64-unknown-linux-gnu"),
        ):
            deb = self.build_deb(version, target)
            name = deb.name.replace("~", ".")
            shutil.copy(deb, repository / name)
            stanzas.append(apt.package_stanza(repository / name, name))
        kept, _ = apt.merge([], stanzas, keep=5)
        files = apt.repository_files(apt.CHANNELS["rolling"], kept, "Sun, 06 Dec 2026 00:00:00 GMT")
        apt_signer = apt.AptSigner(private, fingerprint=fingerprint)
        try:
            files.update(apt_signer.sign(files["Release"]))
        finally:
            apt_signer.close()
        for name, data in files.items():
            (repository / name).write_bytes(data)

        state = self.root / "apt"
        for directory in ("lists/partial", "cache/archives/partial", "sources.list.d", "trusted.gpg.d"):
            (state / directory).mkdir(parents=True)
        (state / "status").write_text("")
        (state / "sources.list.d/vulcan.sources").write_text(
            f"Types: deb\nURIs: file:{repository}/\nSuites: ./\n"
            f"Signed-By: {self.root / 'gnupg/public.asc'}\n",
            encoding="utf-8",
        )
        options = [
            "-o", f"Dir::State={state}", "-o", f"Dir::State::Lists={state / 'lists'}",
            "-o", f"Dir::State::status={state / 'status'}",
            "-o", f"Dir::Cache={state / 'cache'}",
            "-o", "Dir::Etc::sourcelist=/dev/null",
            "-o", f"Dir::Etc::sourceparts={state / 'sources.list.d'}",
            "-o", f"Dir::Etc::trustedparts={state / 'trusted.gpg.d'}",
            "-o", "Dir::Etc::preferencesparts=/dev/null",
            "-o", "APT::Architecture=amd64", "-o", "APT::Architectures::=arm64",
            "-o", "Debug::NoLocking=1",
            "-o", f"APT::Sandbox::User={os.environ.get('USER') or 'root'}",
        ]

        def update() -> subprocess.CompletedProcess:
            return subprocess.run(["apt-get", *options, "update"], capture_output=True, text=True)

        updated = update()
        self.assertEqual(updated.returncode, 0, updated.stdout + updated.stderr)
        self.assertNotIn("W:", updated.stdout + updated.stderr)
        madison = subprocess.run(["apt-cache", *options, "madison", "vulcan"],
                                 capture_output=True, text=True, check=True).stdout
        self.assertIn("0.4.1~dev.20261206.125.g61dde9b1-1", madison)
        self.assertIn("0.4.1~dev.20261205.124.g50fe49c0-1", madison)

        # An index that does not match the signed Release is refused.
        shutil.rmtree(state / "lists")
        (state / "lists/partial").mkdir(parents=True)
        packages = repository / "Packages"
        packages.write_text(packages.read_text().replace("Priority:", "Priority:  "))
        (repository / "Packages.gz").unlink()
        tampered = update()
        self.assertNotEqual(tampered.returncode, 0)
        self.assertIn("Err:2", tampered.stdout)
        self.assertIn("Some index files failed to download", tampered.stderr)


if __name__ == "__main__":
    unittest.main()
