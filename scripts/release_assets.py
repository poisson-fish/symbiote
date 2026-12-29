"""Shared release naming and verification. No build toolchain required."""
import hashlib
from pathlib import Path
import re
import subprocess

REPO = "poisson-fish/symbiote"
PUBLIC_KEY = Path(__file__).resolve().parents[1] / "packaging/symbiote.pub"
TARGETS = ["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu",
           "aarch64-unknown-linux-gnu", "x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc",
           "aarch64-unknown-linux-musl", "riscv64gc-unknown-linux-musl",
           "armv7-unknown-linux-musleabihf", "x86_64-unknown-linux-musl"]


def archive_name(tag, target):
    if target not in TARGETS or not re.fullmatch(r"v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?", tag, re.ASCII):
        raise ValueError("Expected an exact release tag and supported platform")
    role = "worker" if "musl" in target else "symbiote"
    return f"{role}-{tag[1:]}-{target}" + (".zip" if "windows" in target else ".tar.gz")


def sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def signed_checksums(directory, tag):
    # Consume only bytes emitted by Minisign on success. Never trust a key
    # provided alongside the download or use filenames from the manifest as paths.
    sums = directory / "SHA256SUMS"
    result = subprocess.run(
        ["minisign", "-V", "-H", "-q", "-o", "-p", PUBLIC_KEY,
         "-m", sums, "-x", directory / "SHA256SUMS.minisig"],
        stdout=subprocess.PIPE, check=True,
    )
    expected = {archive_name(tag, target) for target in TARGETS}
    hashes = {}
    for line in result.stdout.decode("ascii").splitlines():
        digest, _, name = line.partition("  ")
        if name not in expected or name in hashes or not re.fullmatch("[0-9a-f]{64}", digest):
            raise ValueError(f"Invalid checksum entry or wrong release for {tag}")
        hashes[name] = digest
    if hashes.keys() != expected:
        raise ValueError(f"Incomplete signed manifest for {tag}")
    return hashes


def verify_digest(path, hashes):
    if sha(path) != hashes[path.name]:
        raise ValueError(f"Incorrect SHA-256 for {path.name}")
