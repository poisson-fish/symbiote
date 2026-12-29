#!/usr/bin/env python3
"""Check every archive without unpacking or running target binaries."""
import hashlib
import json
from pathlib import Path
import sys
import tarfile
import zipfile

from package import ROOT, TARGETS, VERSION, sha


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def verify(target, directory):
    windows = "windows" in target
    worker = "musl" in target
    stem = f"{'worker' if worker else 'symbiote'}-{VERSION}-{target}"
    archive = directory / (stem + (".zip" if windows else ".tar.gz"))
    digest = sha(archive) + "  " + archive.name
    require(Path(str(archive) + ".sha256").read_text().strip() == digest, archive.name)
    with (zipfile.ZipFile(archive) if windows else tarfile.open(archive)) as bundle:
        if windows:
            names = bundle.namelist()
            read = bundle.read
        else:
            require(all(f.isfile() or f.isdir() for f in bundle), "Unexpected archive member")
            names = [f.name for f in bundle if f.isfile()]

            def read(path):
                return bundle.extractfile(path).read()

        manifest = json.loads(read(stem + "/manifest.json"))
        require(manifest["version"] == VERSION and manifest["target"] == target
                and manifest["worker_only"] == worker and manifest["cargo_lock"] == sha(ROOT / "Cargo.lock"),
                f"Incorrect manifest for {target}")
        files = manifest["files"]
        expected = {"symbiote-worker.exe" if windows else "symbiote-worker"}
        if not worker:
            expected.update(["symbiote.exe"] if windows else ["symbiote", "symbioted"])
        require(expected <= set(files), f"Missing binaries for {target}")
        require(sorted(names) == sorted(stem + "/" + path for path in [*files, "manifest.json"]),
                "Unexpected archive contents")
        for path, checksum in files.items():
            require(".." not in path.split("/") and not path.startswith("/") and "\\" not in path,
                    "Unsafe archive path")
            data = read(stem + "/" + path)
            require(hashlib.sha256(data).hexdigest() == checksum, path)
            if path in expected:
                magic = b"MZ" if windows else b"\xcf\xfa\xed\xfe" if "darwin" in target else b"\x7fELF"
                require(data.startswith(magic), f"Invalid binary {path}")
    return digest


if __name__ == "__main__":
    tag, directory = sys.argv[1], Path(sys.argv[2])
    require(tag == "v" + VERSION, "Tag must match the workspace version")
    sums = sorted(verify(target, directory) for target in TARGETS)
    require(len(list(directory.glob("*.zip"))) + len(list(directory.glob("*.tar.gz"))) == len(sums),
            "Unexpected extra archive")
    (directory / "SHA256SUMS").write_text("\n".join(sums) + "\n")
    (ROOT / "target").mkdir(exist_ok=True)
    (ROOT / "target/release-notes.txt").write_text(
        f"[Choose your download and set up a device](https://github.com/poisson-fish/symbiote/tree/{tag}#download)\n\n"
        "Linux GNU and macOS include the gateway, chat, terminal and worker. "
        "Use the MSVC zip for Windows, or Linux GNU inside WSL 2. "
        "The four musl archives contain static workers only.\n\n"
        "Run `./symbioted shared setup-gateway ~/.symbiote-gateway` or "
        "`./symbiote-worker shared setup-worker ~/.symbiote-worker` on the respective machine. "
        "Use the one-time link printed locally. Never share this link.\n\n"
        "Experimental builds. Verify your archive against SHA256SUMS before extracting. "
        "These binaries have no publisher signature or notarization. "
        "Cross-builds do not establish hardware support.\n")

