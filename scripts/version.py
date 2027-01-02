#!/usr/bin/env python3
"""Checks that every file that repeats the version of ReWiind has the one of the program.

usage: scripts/version.py [VERSION]

With VERSION it only checks that the program has that one, for a build of packages.
The version and the release tag are in blood/pkg/desktop/release.blood. The packages take them from there through this file."""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "blood/pkg/desktop/release.blood"


def of_program():
    """The version, as 0.1.8, and the release tag, as v0.1.8-preview.9 or v0.1.8."""
    text = SOURCE.read_text(encoding="utf-8")
    version = re.search(r'^pub const VERSION: str = "([0-9]+\.[0-9]+\.[0-9]+)"$', text, re.M)
    tag = re.search(r'^pub fn release_tag\(\) -> str \{ "v\$VERSION(-preview\.[1-9][0-9]*)?" \}$', text, re.M)
    if not version or not tag:
        sys.exit(f"Expected VERSION and release_tag() in {SOURCE.relative_to(ROOT)}.")
    return version[1], f"v{version[1]}{tag[1] or ''}"


def require(version):
    """Ends the program if a package is to get another version than the program in it."""
    own = of_program()[0]
    if version != own:
        sys.exit(f"The program is version {own}, not {version}. Change {SOURCE.relative_to(ROOT)} first.")


def differences():
    version, tag = of_program()
    preview = tag.partition("-preview.")[2]
    # What a file says, and what it has to say. A pattern that is found nowhere is a mistake too.
    expected = [
        ("scripts/windows/rewiind.manifest", r'<assemblyIdentity version="([0-9.]+)" processorArchitecture="amd64" name="ReWiind"', f"{version}.0"),
    ]
    for name in ("README.md", "docs/install.md"):
        expected.append((name, r"/releases/(?:tag|download)/(v[\w.-]+)", tag))
    if preview:
        expected += [("README.md", r"Download Preview ([0-9]+)", preview), ("docs/install.md", r"Setup for Preview ([0-9]+)", preview)]
    for name, commands in (("docs/install.md", r"(?:ReWiind-|rewiind[_-]|Before )"), ("docs/packaging.md", r"(?:ReWiind-|package\.py \w+ |VERSION=|--package |Before )"),
                           ("docs/build.md", r"(?:--package )")):
        expected.append((name, commands + r"([0-9]+\.[0-9]+\.[0-9]+)", version))
    for name, pattern, wanted in expected:
        text = (ROOT / name).read_text(encoding="utf-8")
        found = list(re.finditer(pattern, text))
        if not found:
            yield f"{name}: no version where {wanted} should be"
        for match in found:
            if match[1] != wanted:
                yield f"{name}:{text.count(chr(10), 0, match.start()) + 1}: {match[1]} should be {wanted}"


if __name__ == "__main__":
    if len(sys.argv) > 1:
        require(sys.argv[1])
    elif wrong := list(differences()):
        sys.exit("\n".join(wrong))
    print("version:", *of_program())
