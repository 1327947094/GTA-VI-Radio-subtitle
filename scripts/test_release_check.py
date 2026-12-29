"""Focused validation of the release gate without building or publishing."""
import hashlib
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import release_check as gate


class ReleaseCheck(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.tag = "v" + gate.version
        self.log = f"# Changes\n\n## {gate.version}\n\n- Current\n"
        (self.root / "CHANGELOG.md").write_text(self.log, encoding="utf8")
        (self.root / "Cargo.lock").write_text(
            f'[[package]]\nname="veyrasub"\nversion="{gate.version}"\n', encoding="utf8"
        )
        mock = patch.object(gate, "root", self.root)
        mock.start()
        self.addCleanup(mock.stop)

    def archive(self, extra=None, version=None, log=None):
        path = self.root / f"VeyraSub-{gate.version}-macos-arm64.zip"
        base = "VeyraSub.app/Contents/"
        with zipfile.ZipFile(path, "w") as z:
            for name in ("MacOS/veyrasub", "MacOS/veyrasub-core", "Resources/LICENSE"):
                z.writestr(base + name, "fixture")
            z.writestr(base + "Resources/CHANGELOG.md", log or self.log)
            z.writestr(base + "Info.plist", plistlib.dumps({
                "CFBundleVersion": version or gate.version,
                "CFBundleShortVersionString": gate.version,
            }))
            if extra:
                z.writestr(extra, "fixture")
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        Path(str(path) + ".sha256").write_text(f"{digest}  {path.name}\n", encoding="ascii")
        return path

    def test_metadata(self):
        with self.assertRaisesRegex(SystemExit, "Tag"):
            gate.check("v" + gate.version + ".0")
        (self.root / "Cargo.lock").write_text("package=[]", encoding="utf8")
        with self.assertRaisesRegex(SystemExit, "Cargo.lock"):
            gate.check(self.tag)

    def test_archive(self):
        path = self.archive()
        self.assertEqual(gate.check(self.tag, path), "- Current")
        path.write_bytes(b"changed")
        with self.assertRaisesRegex(SystemExit, "Checksum"):
            gate.check(self.tag, path)
        with self.assertRaisesRegex(SystemExit, "Unexpected"):
            gate.check(self.tag, self.archive(extra="data/GameSub/resources.json"))
        with self.assertRaisesRegex(SystemExit, "Unexpected font"):
            gate.check(self.tag, self.archive(extra="assets/fonts/font.ttf"))
        with self.assertRaisesRegex(SystemExit, "macOS version"):
            gate.check(self.tag, self.archive(version="wrong"))
        with self.assertRaisesRegex(SystemExit, "changelog"):
            gate.check(self.tag, self.archive(log="old"))


if __name__ == "__main__":
    unittest.main()
