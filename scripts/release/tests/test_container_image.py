from __future__ import annotations

import importlib.util
import pathlib
import sys
import unittest


SCRIPT_ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPT_ROOT))


def load_script(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPT_ROOT / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


image = load_script("container_image")


class ContainerImageTests(unittest.TestCase):
    def test_rolling_builds_get_their_version_and_rolling(self) -> None:
        self.assertEqual(
            image.image_tags("rolling", "0.4.1-dev.20261206.125.g61dde9b1", "img"),
            ["img:0.4.1-dev.20261206.125.g61dde9b1", "img:rolling"],
        )
        with self.assertRaises(ValueError):
            image.image_tags("rolling", "0.4.1", "img")

    def test_stable_releases_get_their_version_minor_and_latest(self) -> None:
        self.assertEqual(
            image.image_tags("stable", "0.4.0", "img"), ["img:0.4.0", "img:0.4", "img:latest"]
        )
        with self.assertRaises(ValueError):
            image.image_tags("stable", "0.4.1-dev.20261206.125.g61dde9b1", "img")

    def test_packages_are_named_by_the_architecture_buildx_passes(self) -> None:
        self.assertEqual(
            image.deb_architecture(pathlib.Path("vulcan_0.4.0-1_arm64.deb")), "arm64"
        )
        with self.assertRaises(ValueError):
            image.deb_architecture(pathlib.Path("vulcan_0.4.0-1_riscv64.deb"))

    def test_the_containerfile_installs_the_package_for_the_target_architecture(self) -> None:
        containerfile = image.CONTAINERFILE.read_text(encoding="utf-8")
        self.assertIn("COPY vulcan_${TARGETARCH}.deb", containerfile)
        self.assertIn('ENTRYPOINT ["/usr/bin/tini", "--", "vulcan"]', containerfile)
        self.assertIn('CMD ["daemon", "start"]', containerfile)
        self.assertIn("USER vulcan", containerfile)


if __name__ == "__main__":
    unittest.main()
