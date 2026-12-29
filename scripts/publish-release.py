#!/usr/bin/env python3
"""Check a tagged workflow run locally. Signing and publication require an explicit key."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from release_assets import REPO, TARGETS, archive_name, sha, signed_checksums, verify_digest


ROOT = Path(__file__).resolve().parents[1]


def output(*cmd):
    return subprocess.check_output(cmd, cwd=ROOT, text=True).strip()


def check_run(tag, run_id):
    commit = output("git", "rev-parse", "HEAD")
    if output("git", "status", "--porcelain"):
        raise ValueError("Use a clean checkout of the reviewed release commit")
    run = json.loads(output("gh", "api", f"repos/{REPO}/actions/runs/{run_id}"))
    required = {"conclusion": "success", "event": "push", "path": ".github/workflows/release.yml",
                "head_branch": tag, "head_sha": commit}
    if any(run.get(k) != v for k, v in required.items()):
        raise ValueError(f"Expected the successful release workflow for {tag} at {commit}")
    if output("gh", "api", f"repos/{REPO}/commits/{tag}", "--jq", ".sha") != commit:
        raise ValueError("Remote release tag does not match the checkout")


def prepare(tag, run_id, stage):
    check_run(tag, run_id)
    subprocess.run(["gh", "run", "download", str(run_id), "--repo", REPO,
                    "--name", "release-candidate", "--dir", stage], check=True)
    names = {archive_name(tag, target) for target in TARGETS}
    expected = names | {name + ".sha256" for name in names} | {"SHA256SUMS"}
    if ({p.name for p in stage.iterdir()} != expected
            or any(p.is_symlink() or not p.is_file() for p in stage.iterdir())):
        raise ValueError("Unexpected candidate contents")
    manifest = stage / "SHA256SUMS"
    original = manifest.read_bytes()
    subprocess.run([sys.executable, ROOT / "scripts/verify-release.py", tag, stage], check=True)
    if manifest.read_bytes() != original:
        raise ValueError("Rebuilt manifest differs from CI")
    print(f"Checked {tag} ({len(names)} archives). SHA256SUMS digest {sha(manifest)}", flush=True)


def publish(tag, stage, key):
    manifest = stage / "SHA256SUMS"
    signature = stage / "SHA256SUMS.minisig"
    subprocess.run(["minisign", "-S", "-s", key, "-m", manifest, "-x", signature,
                    "-t", f"Symbiote {tag} SHA256SUMS"], check=True)
    hashes = signed_checksums(stage, tag)
    archives = [stage / name for name in sorted(hashes)]
    for archive in archives:
        verify_digest(archive, hashes)
    flags = ["--prerelease"] if "-" in tag else []
    subprocess.run(["gh", "release", "create", tag, "--verify-tag", "--repo", REPO,
                    "--title", f"Symbiote {tag}", "--notes-file", ROOT / "target/release-notes.txt",
                    *flags, *archives, manifest, signature], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run_id", type=int, help="GitHub Actions release run ID")
    parser.add_argument("--sign-and-publish", type=Path, metavar="KEY", help="local encrypted Minisign key")
    args = parser.parse_args()
    from package import VERSION
    tag = "v" + VERSION
    try:
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp)
            prepare(tag, args.run_id, stage)
            if args.sign_and_publish:
                publish(tag, stage, args.sign_and_publish)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"Release stopped: {error}") from None
