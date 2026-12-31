#!/usr/bin/env python3
"""Download a single authenticated release archive. Never execute or replace files."""
import argparse
import os
from pathlib import Path
import platform
import subprocess
import tempfile

from release_assets import REPO, TARGETS, archive_name, signed_checksums, verify_digest


def native_target():
    machine = platform.machine().lower()
    cpu = {"arm64": "aarch64", "amd64": "x86_64"}.get(machine, machine)
    system = platform.system()
    if system == "Darwin":
        target = cpu + "-apple-darwin"
    elif system == "Windows":
        target = cpu + "-pc-windows-msvc"
    elif system == "Linux" and cpu in ("x86_64", "aarch64"):
        target = cpu + "-unknown-linux-gnu" if platform.libc_ver()[0] == "glibc" else None
    else:
        target = None
    if target not in TARGETS:
        raise ValueError("Cannot select a full package for this system. Choose an explicit --target.")
    return target


def fetch(directory, tag, *names):
    args = ["gh", "release", "download", tag, "--repo", REPO, "--dir", directory]
    for name in names:
        args.extend(["--pattern", name])
    subprocess.run(args, check=True)


def download(tag, target, output):
    name = archive_name(tag, target)
    destination = output / name
    if destination.exists():
        raise FileExistsError(f"Already exists: {destination}")
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        stage = Path(tmp)
        fetch(stage, tag, "SHA256SUMS", "SHA256SUMS.minisig")
        hashes = signed_checksums(stage, tag)
        fetch(stage, tag, name)
        verify_digest(stage / name, hashes)
        # Atomic and exclusive, even if the destination appeared during download.
        os.link(stage / name, destination)
    return destination


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag", help="exact desired version, e.g. v0.1.0-alpha.14")
    parser.add_argument("--target", choices=TARGETS, help="defaults to the native full package")
    parser.add_argument("--output", type=Path, default=Path.cwd(), help="existing private directory")
    args = parser.parse_args()
    try:
        print("Verified", download(args.tag, args.target or native_target(), args.output))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"Download refused: {error}") from None
