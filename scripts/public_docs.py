"""The README and product guides shipped in source and binary distributions."""
import os
from pathlib import Path
import subprocess


DOCUMENTS = (
    "README.md",
    "docs/chat.md",
    "docs/gateway.md",
    "docs/hosts.md",
    "docs/operations.md",
    "docs/optional-features.md",
    "docs/provider-testing.md",
    "docs/relay.md",
    "docs/relay-traffic.md",
    "docs/windows-and-wsl.md",
)


def check_index():
    root = Path(__file__).resolve().parents[1]
    files = subprocess.check_output(["git", "ls-files", "-z"], cwd=root)
    tracked = {os.fsdecode(name) for name in files.split(b"\0") if name}
    markdown = {name for name in tracked if name.lower().endswith(
        (".md", ".mdx", ".markdown", ".mdown", ".mkd", ".mkdn", ".mdwn"))}
    unexpected = sorted(markdown.difference(DOCUMENTS))
    missing = sorted(set(DOCUMENTS) - tracked)
    if unexpected or missing:
        raise SystemExit(f"Unexpected Markdown files {unexpected!r}\nMissing product guides {missing!r}")


if __name__ == "__main__":
    check_index()
