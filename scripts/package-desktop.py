#!/usr/bin/env python3
"""Build the universal menu bar app. Ad hoc output is for local tests only."""
import argparse
import hashlib
import os
from pathlib import Path
import plistlib
import subprocess
import tempfile

from package import ROOT, VERSION, build_environment


def run(*command, **kwargs):
    subprocess.run(command, cwd=ROOT, check=True, **kwargs)


def package(output, identity):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as temporary:
        build = Path(temporary)
        app = build / "Symbiote.app"
        binaries = app / "Contents/MacOS"
        binaries.mkdir(parents=True)
        plist = dict(
            CFBundleDisplayName="Symbiote",
            CFBundleName="Symbiote",
            CFBundleIdentifier="nexus.symbiote.desktop",
            CFBundlePackageType="APPL",
            CFBundleExecutable="symbiote-desktop",
            CFBundleShortVersionString=VERSION.split("-")[0],
            CFBundleVersion=VERSION.split("-")[0],
            LSMinimumSystemVersion="14.0",
            LSUIElement=True,
            NSDocumentsFolderUsageDescription="Read files in the project you chose to share.",
            NSDesktopFolderUsageDescription="Read files in the project you chose to share.",
            NSDownloadsFolderUsageDescription="Read files in the project you chose to share.",
        )
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps(plist))
        parts = {"symbioted": [], "symbiote-desktop": []}
        for rust, swift in [("aarch64", "arm64"), ("x86_64", "x86_64")]:
            target = rust + "-apple-darwin"
            run("cargo", "build", "--locked", "--release", "-p", "symbioted", "--bin",
                "symbioted", "--target", target, env=build_environment(target))
            cargo = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
            parts["symbioted"].append(cargo / target / "release/symbioted")
            helper = build / swift
            run("swiftc", "-O", "-target", swift + "-apple-macos14.0",
                "packaging/desktop.swift", "-o", helper)
            parts["symbiote-desktop"].append(helper)
        for name, paths in parts.items():
            run("lipo", "-create", *paths, "-output", binaries / name)
        for path in [binaries / "symbioted", app]:
            run("codesign", "--force", "--options", "runtime", "--sign", identity,
                *(["--timestamp"] if identity != "-" else []), path)
        run("codesign", "--verify", "--deep", "--strict", app)
        name = "Symbiote-local.zip" if identity == "-" else "Symbiote.zip"
        archive = output / name
        run("ditto", "-c", "-k", "--keepParent", app, build / name)
        os.replace(build / name, archive)
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        archive.with_suffix(".zip.sha256").write_text(f"{checksum}  {name}\n")
        print(archive, checksum)
        if identity == "-":
            print("Local ad hoc build. Do not distribute.")
        else:
            print("Notarization and stapling are required before release. Rehash the final archive.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "target/desktop")
    parser.add_argument("--identity", default="-", help="Developer ID Application signing identity")
    args = parser.parse_args()
    package(args.output.resolve(), args.identity)
