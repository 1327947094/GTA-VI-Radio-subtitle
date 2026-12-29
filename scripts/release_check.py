"""Check a tag and optionally verify its platform archive, using Python 3.11+."""
from pathlib import Path
import hashlib
import plistlib
import re
import sys
import tomllib
import zipfile

root = Path(__file__).resolve().parents[1]
version = tomllib.loads((root / "Cargo.toml").read_text("utf8"))["package"]["version"]


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def check(tag, archive=None):
    require(re.fullmatch(r"\d+\.\d+\.\d+", version) and tag == "v" + version,
            "Tag must match Cargo.toml: v" + version)
    lock = tomllib.loads((root / "Cargo.lock").read_text("utf8"))
    versions = [pkg["version"] for pkg in lock["package"] if pkg["name"] == "veyrasub"]
    require(versions == [version], "Cargo.lock version mismatch")
    changelog = (root / "CHANGELOG.md").read_text("utf8")
    entries = changelog.split("\n## ")
    require(len(entries) > 1 and entries[1].startswith(version + "\n"), "Update CHANGELOG.md")
    notes = entries[1].split("\n", 1)[1].strip()
    require(notes, "Empty release notes")
    if archive:
        path = Path(archive)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        require(Path(str(path) + ".sha256").read_text("ascii").strip() == f"{digest}  {path.name}",
                "Checksum mismatch")
        with zipfile.ZipFile(path) as z:
            require(z.testzip() is None, "Damaged archive")
            names = set(z.namelist())
            require(len(names) == len(z.infolist()), "Duplicate archive entries")
            for name in names:
                require(not name.lower().endswith((".ttf", ".otf", ".ttc", ".woff", ".woff2")),
                        "Unexpected font file: " + name)
                parts = set(name.lower().replace("\\", "/").split("/"))
                require(not parts.intersection({"gamesub", "data", "runtime", "..", "resources.json"}),
                        "Unexpected archive entry: " + name)
            if path.name == f"VeyraSub-{version}-macos-arm64.zip":
                base = "VeyraSub.app/Contents/"
                log = base + "Resources/CHANGELOG.md"
                info = plistlib.loads(z.read(base + "Info.plist"))
                require(all(info[key] == version for key in ("CFBundleVersion", "CFBundleShortVersionString")),
                        "macOS version mismatch")
                expected = {base + p for p in ("MacOS/veyrasub", "MacOS/veyrasub-core",
                                               "Resources/CHANGELOG.md", "Resources/LICENSE")}
            else:
                require(path.name == f"VeyraSub-{version}-windows-x64-rust.zip", "Bad package name")
                log = "VeyraSub/CHANGELOG.md"
                expected = {"VeyraSub/" + p for p in ("VeyraSub.exe", "bin/veyrasub-core.exe",
                                                       "CHANGELOG.md", "README.md", "LICENSE")}
            require(expected <= names, "Missing files: " + str(expected - names))
            require(z.read(log).decode("utf8").replace("\r\n", "\n") == changelog,
                    "Packaged changelog mismatch")
    return notes


if __name__ == "__main__":
    print(check(*sys.argv[1:]))
