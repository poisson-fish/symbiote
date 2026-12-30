#!/usr/bin/env python3
"""Smoke-test a locally built universal app without opening Nexus or a native prompt."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


def run(*args):
    subprocess.run(args, check=True)


def check(root, archive):
    run("ditto", "-x", "-k", archive, root)
    app = root / "Symbiote.app"
    run("codesign", "--verify", "--deep", "--strict", app)
    run("plutil", "-lint", app / "Contents/Info.plist")
    folder = app / "Contents/MacOS"
    helper = folder / "symbiote-desktop"
    for binary in [helper, folder / "symbioted"]:
        run("lipo", binary, "-verify_arch", "x86_64", "arm64")
    assert subprocess.run([helper, "open", "https://localhost/"]).returncode == 1
    assert subprocess.run([helper, "trust", "!"]).returncode == 1
    # Use a separate copy with a non-interactive sibling for the launch test.
    daemon = root / "symbioted"
    shutil.copy(folder / "symbioted", daemon)
    sibling = root / "symbiote-desktop"
    sibling.write_text('#!/bin/sh\ntest "$1" = open && printf "%s" "$2" >"$(dirname "$0")/launch"\n')
    sibling.chmod(0o700)
    env = dict(os.environ, SYMBIOTE_NEXUS_ORIGIN="https://localhost:1", SYMBIOTE_DESKTOP_PIPE="1")
    proc = subprocess.Popen([daemon, "shared", "desktop", root / "state"],
                            env=env, stdin=subprocess.PIPE)
    try:
        for _ in range(100):
            if (root / "launch").exists():
                break
            time.sleep(0.05)
        assert (root / "launch").read_text().startswith("https://localhost:1/#connect=gateway.")
        time.sleep(0.5)
        assert proc.poll() is None
        listing = subprocess.run(["lsof", "-nP", "-a", "-p", str(proc.pid), "-iTCP", "-sTCP:LISTEN"],
                                 capture_output=True)
        assert listing.returncode == 1 and not listing.stdout and not listing.stderr, listing
        proc.stdin.close()
        assert proc.wait(timeout=4) == 0
        print("PASS  universal app, helper input checks, no listening socket and launcher pipe shutdown")
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temporary:
        check(Path(temporary), sys.argv[1])
