#!/usr/bin/env python3
"""Check every archive without unpacking or running target binaries."""
import hashlib
import json
from pathlib import Path
import stat
import sys
import tarfile
import zipfile

from package import ROOT, VERSION
from public_docs import DOCUMENTS
from release_assets import TARGETS, archive_name, sha


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def lock_hashes(target):
    lock = (ROOT / "Cargo.lock").read_bytes().replace(b"\r\n", b"\n")
    hashes = {hashlib.sha256(lock).hexdigest()}
    if target.endswith("windows-msvc"):
        # Older native Windows checkouts used core.autocrlf. Accept exactly
        # the same lock with CRLF, never a change to the dependency content.
        hashes.add(hashlib.sha256(lock.replace(b"\n", b"\r\n")).hexdigest())
    return hashes


def matches_cpu(data, target):
    cpu = target.split("-")[0]
    if "windows" in target:
        pe = int.from_bytes(data[60:64], "little")
        return data.startswith(b"MZ") and data[pe:pe+6] == b"PE\0\0\x64\x86"
    if "darwin" in target:
        expected = {"x86_64": 0x01000007, "aarch64": 0x0100000C}
        return data.startswith(b"\xcf\xfa\xed\xfe") and int.from_bytes(data[4:8], "little") == expected[cpu]
    expected = {"x86_64": 62, "aarch64": 183, "armv7": 40, "riscv64gc": 243}
    return data.startswith(b"\x7fELF") and int.from_bytes(data[18:20], "little") == expected[cpu]


def verify(target, directory):
    windows = "windows" in target
    worker = "musl" in target
    archive = directory / archive_name("v" + VERSION, target)
    stem = archive.name.removesuffix(".zip" if windows else ".tar.gz")
    digest = sha(archive) + "  " + archive.name
    require(Path(str(archive) + ".sha256").read_text().strip() == digest, archive.name)
    with (zipfile.ZipFile(archive) if windows else tarfile.open(archive)) as bundle:
        if windows:
            require(all(not stat.S_ISLNK(f.external_attr >> 16) for f in bundle.infolist()),
                    "Unexpected zip link")
            names = bundle.namelist()
            read = bundle.read
        else:
            folders = {stem, stem + "/docs", stem + "/web"}
            require(all(f.isfile() or (f.isdir() and f.name in folders) for f in bundle),
                    "Unexpected archive member")
            names = [f.name for f in bundle if f.isfile()]

            def read(path):
                return bundle.extractfile(path).read()

        manifest = json.loads(read(stem + "/manifest.json"))
        require(manifest["version"] == VERSION and manifest["target"] == target
                and manifest["worker_only"] == worker and manifest["cargo_lock"] in lock_hashes(target),
                f"Incorrect manifest for {target}")
        files = manifest["files"]
        expected = {"symbiote-worker.exe" if windows else "symbiote-worker"}
        if not worker:
            expected.update(["symbiote.exe", "symbioted.exe"] if windows else ["symbiote", "symbioted"])
        if "darwin" in target:
            expected.add("symbiote-attended")
        contents = expected | set(DOCUMENTS) | {"web/licenses.txt", "service.ps1" if windows else "service.py"}
        if not windows and not worker:
            contents.add("gateway-state.py")
        require(set(files) == contents, f"Incorrect package file list for {target}")
        require(sorted(names) == sorted(stem + "/" + path for path in [*files, "manifest.json"]),
                "Unexpected archive contents")
        for path, checksum in files.items():
            require(".." not in path.split("/") and not path.startswith("/") and "\\" not in path,
                    "Unsafe archive path")
            data = read(stem + "/" + path)
            require(hashlib.sha256(data).hexdigest() == checksum, path)
            if path in expected:
                require(matches_cpu(data, target), f"Unexpected binary architecture for {target}: {path}")
    return digest


if __name__ == "__main__":
    tag, directory = sys.argv[1], Path(sys.argv[2])
    require(tag == "v" + VERSION, "Tag must match the workspace version")
    sums = sorted(verify(target, directory) for target in TARGETS)
    require(len(list(directory.glob("*.zip"))) + len(list(directory.glob("*.tar.gz"))) == len(sums),
            "Unexpected extra archive")
    (directory / "SHA256SUMS").write_bytes(("\n".join(sums) + "\n").encode("ascii"))
    (ROOT / "target").mkdir(exist_ok=True)
    (ROOT / "target/release-notes.txt").write_text(
        f"[Choose your download and set up a device](https://github.com/poisson-fish/symbiote/tree/{tag}#download)\n\n"
        "Start typing while [Nexus](https://symbiote.nexus/) connects. Drafts stay in the tab "
        "and reconnecting never resends a turn.\n\n"
        f"[Use the gateway as a worker](https://github.com/poisson-fish/symbiote/blob/{tag}/docs/gateway.md#use-the-gateway-as-a-worker) "
        "to share one project folder without a separate registration. Access starts read-only.\n\n"
        f"[Manage providers](https://github.com/poisson-fish/symbiote/blob/{tag}/docs/gateway.md#configure-a-model-provider) "
        "from the model picker or Nexus gateway settings. Upgrade the gateway, open local setup and opt in "
        "under Model providers. Choose a streaming OpenAI-compatible endpoint or a preset. Eligible owners "
        "can link a personal ChatGPT plan from local setup for prompt-only sessions. Gemini uses an AI Studio "
        "API key. Live subscriptions and paid endpoints were not tested.\n\n"
        "Choose Local only, Local network, Nexus relay or Tailscale during "
        f"[guided setup](https://github.com/poisson-fish/symbiote/blob/{tag}/docs/gateway.md#guided-setup). "
        "Nexus relay connects over outbound HTTPS. Register the gateway, workers and desktop chat "
        "clients with your [Nexus team](https://symbiote.nexus/). Local and LAN modes handle "
        "certificates automatically. Existing Tailscale setups can keep their settings.\n\n"
        "Windows x64, Linux GNU and macOS include the gateway, chat, terminal and worker. "
        "Use the MSVC zip for Windows, or Linux GNU inside WSL 2. "
        "The four musl archives contain static workers only.\n\n"
        "Shared workers support optional [agent commands]"
        f"(https://github.com/poisson-fish/symbiote/blob/{tag}/docs/gateway.md#agent-commands). "
        "Commands start disabled. Choose a disposable Docker sandbox or the worker account’s "
        "full PowerShell or Unix shell access. Review each script, approve a single task, "
        "or explicitly grant unattended execution. Full host commands can access credentials "
        "and change the account’s Symbiote settings.\n\n"
        "Before extracting, save the [public key](https://symbiote.nexus/.well-known/symbiote.pub) "
        "as `symbiote.pub` alongside `SHA256SUMS` and `SHA256SUMS.minisig`. "
        "Run `minisign -V -p symbiote.pub -m SHA256SUMS`, then compare the SHA-256 "
        "of your exact archive with its entry. Stop if either check fails.\n\n"
        "Run `./symbioted shared setup-gateway ~/.symbiote-gateway` or "
        "`./symbiote-worker shared setup-worker ~/.symbiote-worker` on the respective machine. "
        'In Windows PowerShell run `.\\symbioted.exe shared setup-gateway "$HOME\\.symbiote-gateway"` '
        'or `.\\symbiote-worker.exe shared setup-worker "$HOME\\.symbiote-worker"`. '
        "Use the one-time link printed locally. Never share this link.\n\n"
        "Experimental builds without Apple Developer ID, notarization or Windows Authenticode. "
        "Cross-builds do not establish hardware support.\n")
