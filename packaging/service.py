#!/usr/bin/env python3
"""Manage the Symbiote user service. Install into a stable, owner-controlled directory."""
import argparse
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("action", choices=["install", "start", "stop", "restart", "remove"])
parser.add_argument("state", nargs="?", type=Path, default=Path.home() / ".symbiote")
parser.add_argument("--root", type=Path, help="Optional base directory for Nexus folder browsing")
args = parser.parse_args()
os.umask(0o077)
name = "org.symbiote.agent"
directory = Path(__file__).resolve().parent
binary = directory / "symbioted"
install = args.action == "install"
if install:
    if not binary.is_file():
        parser.error("Run this script from an extracted Symbiote package containing symbioted.")
    args.state.mkdir(parents=True, exist_ok=True, mode=0o700)
    state = args.state.resolve(strict=True)
    meta = state.stat()
    if not state.is_dir() or meta.st_uid != os.getuid() or meta.st_mode & 0o077:
        parser.error("Use a private state directory owned by the service account.")
    command = [str(binary), "up", str(state)]
    if args.root:
        command += ["--root", str(args.root.resolve(strict=True))]


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        tmp.write(data)
    os.replace(tmp.name, path)


def run(*cmd, required=True):
    return subprocess.run(cmd, check=required).returncode


if sys.platform == "darwin":
    path = Path.home() / "Library/LaunchAgents" / (name + ".plist")
    domain = "gui/" + str(os.getuid())
    job = domain + "/" + name
    if install or args.action in ("remove", "stop", "restart"):
        run("launchctl", "bootout", job, required=False)
    if install:
        write(path, plistlib.dumps(dict(Label=name, ProgramArguments=command, RunAtLoad=True,
                                         KeepAlive=True, ThrottleInterval=10, Umask=0o077)))
    if args.action == "remove":
        path.unlink(missing_ok=True)
    elif args.action != "stop":
        run("launchctl", "bootstrap", domain, str(path))
elif sys.platform.startswith("linux"):
    path = Path.home() / ".config/systemd/user" / (name + ".service")
    ctl = ["systemctl", "--user"]
    if install:
        def quoted(s):
            if any(ord(c) < 32 for c in s):
                raise SystemExit("Invalid service path.")
            return '"' + s.replace('\\', '\\\\').replace('"', '\\"').replace('%', '%%').replace('$', '$$') + '"'
        line = " ".join(map(quoted, command))
        write(path, f"""[Unit]
Description=Symbiote agent
After=network-online.target

[Service]
ExecStart={line}
UMask=0077
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=default.target
""".encode())
        run(*ctl, "daemon-reload")
        run(*ctl, "enable", path.name)
        run(*ctl, "restart", path.name)
    elif args.action == "remove":
        run(*ctl, "disable", "--now", path.name)
        path.unlink()
        run(*ctl, "daemon-reload")
    else:
        run(*ctl, args.action, path.name)
else:
    parser.error("Use service.ps1 on Windows.")
