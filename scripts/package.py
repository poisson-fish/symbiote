#!/usr/bin/env python3
"""Build versioned archives from an explicit file list. Never copy a state directory."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

from public_docs import DOCUMENTS

ROOT = Path(__file__).resolve().parents[1]


def workspace_version():
    metadata = subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps",
                                        "--format-version", "1"], cwd=ROOT)
    return next(p["version"] for p in json.loads(metadata)["packages"] if p["name"] == "symbioted")


VERSION = workspace_version()
TARGETS = ["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu",
           "aarch64-unknown-linux-gnu", "x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc",
           "aarch64-unknown-linux-musl", "riscv64gc-unknown-linux-musl",
           "armv7-unknown-linux-musleabihf", "x86_64-unknown-linux-musl"]


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def public_metadata(entry):
    entry.uid = entry.gid = 0
    entry.uname = entry.gname = ""
    return entry


def build_environment(target):
    # Rust embeds source paths in diagnostics, even with stripped symbols.
    env = os.environ.copy()
    key = "CARGO_TARGET_" + target.upper().replace("-", "_") + "_RUSTFLAGS"
    if "CARGO_ENCODED_RUSTFLAGS" in env:
        flags = env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
    else:
        flags = env.get("RUSTFLAGS", env.get(key, "")).split()
    if "musl" in target:
        # Encoded flags take precedence over the target flags in build-worker.sh.
        flags.append("-Ctarget-feature=+crt-static")
    for path, label in [(Path.home(), "/build"), (ROOT, "/src"),
                        (env.get("CARGO_HOME"), "/cargo"), (env.get("RUSTUP_HOME"), "/rustup")]:
        if path:
            flags.append(f"--remap-path-prefix={path}={label}")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(filter(None, flags))
    return env


def package(target, worker_only, output):
    windows = "windows" in target
    mac = "darwin" in target
    static = "musl" in target
    worker_only = worker_only or static
    suffix = ".exe" if windows else ""
    role = "worker" if worker_only else "symbiote"
    name = f"{role}-{VERSION}-{target}"
    output.mkdir(parents=True, exist_ok=True)
    env = build_environment(target)
    build_dir = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / target / "release"
    build = ["cargo", "build", "--locked", "--release", "--target", target]
    if not static and "linux" in target and "host: " + target in subprocess.check_output(["rustc", "-vV"], text=True):
        build_dir = build_dir.parent.parent / "release"
        build = build[:-2]
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        stage = Path(tmp) / name
        stage.mkdir()
        if not worker_only:
            if not windows and not os.environ.get("SYMBIOTE_WEB_WASM"):
                libdir = subprocess.check_output(["rustc", "--target", "wasm32-unknown-unknown",
                                                  "--print", "target-libdir"], text=True).strip()
                if not Path(libdir).is_dir():
                    raise SystemExit("Install the wasm32-unknown-unknown target first.")
            if not windows and not Path("web/dist/app.js").is_file():
                raise SystemExit("Build the chat UI with npm --prefix web ci && npm --prefix web run build first.")
            roles = [] if windows else ["-p", "symbioted", "--features", "symbioted/remote-provider"]
            subprocess.run(build + ["-p", "symbiote"] + roles, env=env, check=True)
            shutil.copy(build_dir / ("symbiote" + suffix), stage)
            if not windows:
                shutil.copy(build_dir / "symbioted", stage)
                shutil.copy("scripts/gateway-state.py", stage)
        if static:
            subprocess.run(["scripts/build-worker.sh", target], env=env, check=True)
        else:
            subprocess.run(build + ["-p", "symbioted", "--no-default-features", "--features", "remote-worker"],
                           env=env, check=True)
        shutil.copy(build_dir / ("symbioted" + suffix), stage / ("symbiote-worker" + suffix))
        if mac:
            arch = "arm64" if target.startswith("aarch64") else "x86_64"
            subprocess.run(["swiftc", "-O", "-target", arch + "-apple-macos14.0",
                            "packaging/attended.swift", "-o", stage / "symbiote-attended"], check=True)
        shutil.copy("packaging/service.ps1" if windows else "packaging/service.py", stage)
        # Skip the GitHub banner so offline packages don't need the full-size artwork.
        readme = Path("README.md").read_text(encoding="utf-8")
        if readme.startswith("!["):
            readme = readme.partition("\n")[2].lstrip()
        (stage / "README.md").write_text(readme, encoding="utf-8")
        for guide in (*DOCUMENTS, "web/licenses.txt"):
            if guide == "README.md":
                continue  # Written above without the banner.
            destination = stage / guide
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(guide, destination)
        files = {file.relative_to(stage).as_posix(): sha(file)
                 for file in sorted(stage.rglob("*")) if file.is_file()}
        manifest = dict(version=VERSION, target=target, worker_only=worker_only,
                        validation="deferred", cargo_lock=sha(Path("Cargo.lock")),
                        files=files)
        (stage / "manifest.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
        archive = output / (name + (".zip" if windows else ".tar.gz"))
        temp = Path(tmp) / archive.name
        if windows:
            with zipfile.ZipFile(temp, "x", zipfile.ZIP_DEFLATED) as z:
                for path in sorted(stage.rglob("*")):
                    if path.is_file():
                        z.write(path, path.relative_to(tmp).as_posix())
        else:
            with tarfile.open(temp, "w:gz") as tar:
                tar.add(stage, arcname=name, filter=public_metadata)
        os.replace(temp, archive)
        checksum = sha(archive)
        (output / (archive.name + ".sha256")).write_text(checksum + "  " + archive.name + "\n", encoding="ascii")
        print(archive.name, checksum)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--worker-only", action="store_true")
    parser.add_argument("--output", default=Path("target/packages"), type=Path)
    args = parser.parse_args()
    os.chdir(ROOT)
    package(args.target, args.worker_only, args.output)
