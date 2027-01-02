"""Check the install layout and launcher in private directories without installing anything."""
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch


loader = SourceFileLoader("personal_package", str(Path(__file__).resolve().parents[1] / "package-zed-personal"))
package = module_from_spec(spec_from_loader(loader.name, loader))
loader.exec_module(package)

PROBE = """#!/usr/bin/python3 -I
import json, os, sys
print(json.dumps([sys.argv[1:], os.environ['ZED_RELEASE_CHANNEL'],
                  'WAYLAND_DISPLAY' in os.environ, 'WAYLAND_SOCKET' in os.environ]))
"""


def stage_probe(_, destination):
    package.write(destination, PROBE, 0o755)
    return sorted(package.RUNTIME)


class PackageTest(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.output = self.root / "packaging output"
        webrtc = self.root / "test-notice"
        webrtc.write_text("WebRTC project authors (test notice)")
        self.options = SimpleNamespace(output_dir=self.output, binary=self.root / "fixture", format="both",
                                       licenses=None, webrtc_license=webrtc)
        self.environment = dict(PATH="/usr/bin:/bin", HOME=str(self.root), DISPLAY=":99",
                                WAYLAND_DISPLAY="test", WAYLAND_SOCKET="test")

    def test_reject_missing_notices_and_private_paths(self):
        file = self.root / "example"
        file.write_text("/build/.cache/zed-personal/cargo/registry/src")
        package.check_private_paths(file)
        file.write_text("/Users/you/Documents/GitHub/worktrees/some-monorepo/working-tree-three/packages/deeply/nested/service/backend/src")
        package.check_private_paths(file)
        for path in [f"{Path.home()}/.cache", "/build/Documents/someone/zed-personal/target",
                     "/Users/you/Documents/other-project/main.rs",
                     "/home/builder/.cache/zed-personal/test"]:
            file.write_text("builder=" + path)
            with self.subTest(path=path), self.assertRaises(ValueError):
                package.check_private_paths(file)
        with self.assertRaises(ValueError):
            package.third_party(file)

    def test_launcher_preserves_paths_and_enforces_a_separate_profile(self):
        executable = self.root / "bin/zed-personal"
        package.copy(package.ASSETS / "zed-personal", executable, 0o755)
        stage_probe(None, self.root / "libexec/zed-editor")
        profile_base = self.root / "custom data"
        args = ["--", "--user-data-dir", "工作区/one two", "/absolute/file"]
        output = subprocess.check_output([executable, *args], cwd=self.root,
                                         env=dict(self.environment, XDG_DATA_HOME=str(profile_base)))
        received, channel, wayland, socket = json.loads(output)
        self.assertEqual(received, ["--user-data-dir", str(profile_base / "zed-personal"), "--",
                                    str(self.root / "--user-data-dir"), str(self.root / "工作区/one two"),
                                    "/absolute/file"])
        self.assertEqual((channel, wayland, socket), ("dev", False, False))
        self.assertEqual((profile_base / "zed-personal").stat().st_mode & 0o777, 0o700)
        self.assertFalse((self.root / ".config/zed").exists())
        for values in (dict(XDG_DATA_HOME="relative"), dict(DISPLAY="")):
            result = subprocess.run([executable], cwd=self.root, env={**self.environment, **values},
                                    capture_output=True)
            self.assertNotEqual(result.returncode, 0)

    def test_both_archives_have_expected_layout_permissions_and_checksums(self):
        with patch.object(package, "prepare_editor", stage_probe), patch.object(package, "third_party", return_value="test"), \
                patch.dict(os.environ, SOURCE_DATE_EPOCH="0"):
            package.package(self.options)
        self.assertEqual({item.name for item in self.output.iterdir()},
                         {name + suffix for name in (package.PACKAGE, package.ARCHIVE) for suffix in ("", ".sha256")})
        deb = self.output / package.PACKAGE
        tar = self.output / package.ARCHIVE
        subprocess.run(["sha256sum", "-c", deb.name + ".sha256", tar.name + ".sha256"],
                       cwd=self.output, check=True)
        subprocess.run(["dpkg-deb", "-x", deb, self.root / "install"], check=True)
        subprocess.run(["tar", "--zstd", "-xf", tar, "-C", self.root], check=True)
        info = subprocess.check_output(["dpkg-deb", "-f", deb, "Architecture", "Version"], text=True)
        self.assertIn("Architecture: amd64", info)
        self.assertIn(f"Version: {package.VERSION}", info)
        installed = self.root / "install"
        local = self.root / "zed-personal"
        for command, share in [(installed / "usr/bin/zed-personal", installed / "usr/share"),
                               (local / "bin/zed-personal", local / "share")]:
            self.assertTrue(command.resolve().is_relative_to(self.root))
            self.assertEqual(subprocess.check_output([command, "--version"], text=True).strip(),
                             f"Zed Personal {package.VERSION}")
            received = subprocess.check_output([command], env=self.environment)
            self.assertEqual(json.loads(received)[0], ["--user-data-dir", str(self.root / ".local/share/zed-personal"), "--"])
            self.assertTrue((share / "icons/hicolor/512x512/apps/zed-personal.png").is_file())
            docs = share / "doc/zed-personal"
            for file in ("copyright", "LICENSE-GPL", "LICENSE-APACHE", "third-party.md", "WebRTC.md", "USAGE.zh-CN.md"):
                self.assertTrue((docs / file).is_file())
            self.assertIn("gir1.2-webkit2-4.1", (docs / "dependencies.txt").read_text())
            self.assertFalse(any(p.name in (".git", ".ssh", ".codex") for p in share.rglob("*")))
        desktop = installed / "usr/share/applications/zed-personal.desktop"
        self.assertIn("Exec=/usr/bin/zed-personal %F", desktop.read_text())
        self.assertTrue((installed / "opt/zed-personal/crates/zed/src/zed/paper_translate.py").is_file())


if __name__ == "__main__":
    unittest.main()
