"""Exercise real Minisign with disposable test keys. Never use a maintainer key."""
from importlib import import_module
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import release_assets as assets

client = import_module("download-release")
publisher = import_module("publish-release")
TAG = "v0.1.0-alpha.1"
TARGET = "aarch64-apple-darwin"


def generate_test_key(directory):
    key, pub = directory / "test.key", directory / "test.pub"
    help_text = subprocess.run(["minisign", "-h"], capture_output=True, text=True)
    flags = ["-E"] if "-E " in help_text.stdout + help_text.stderr else []
    subprocess.run(["minisign", "-G", *flags, "-W", "-s", key, "-p", pub],
                   capture_output=True, check=True)
    return key, pub


class ReleaseTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.stage = self.root / "candidate"
        self.stage.mkdir()
        self.key, public_key = generate_test_key(self.root)
        self.enter_patch(patch.object(assets, "PUBLIC_KEY", public_key))
        self.archive = self.stage / assets.archive_name(TAG, TARGET)
        self.manifest = self.stage / "SHA256SUMS"
        self.signature = self.stage / "SHA256SUMS.minisig"
        lines = []
        for target in assets.TARGETS:
            path = self.stage / assets.archive_name(TAG, target)
            path.write_text(target)
            lines.append(f"{assets.sha(path)}  {path.name}\n")
        self.manifest.write_text("".join(lines))

        def fetch(directory, tag, *names):
            for name in names:
                shutil.copy(self.stage / name, directory / name)

        self.enter_patch(patch.object(client, "fetch", side_effect=fetch))

    def enter_patch(self, context):
        context.start()
        self.addCleanup(context.stop)

    def sign(self):
        subprocess.run(["minisign", "-S", "-s", self.key, "-m", self.manifest, "-x", self.signature],
                       capture_output=True, check=True)

    def download(self):
        return client.download(TAG, TARGET, self.root)

    def test_valid_download_never_overwrites(self):
        self.sign()
        dest = self.download()
        self.assertEqual(dest.read_bytes(), self.archive.read_bytes())
        dest.write_bytes(b"existing")
        with self.assertRaises(FileExistsError):
            self.download()
        self.assertEqual(dest.read_bytes(), b"existing")

    def test_signature_required_before_fetching_archive(self):
        with self.assertRaises(FileNotFoundError):
            self.download()
        self.sign()
        self.manifest.write_text(self.manifest.read_text() + "\n")
        with self.assertRaises(subprocess.CalledProcessError):
            self.download()
        self.assertFalse((self.root / self.archive.name).exists())
        self.assertEqual(client.fetch.call_count, 2)

    def test_wrong_signer(self):
        self.sign()
        with patch.object(assets, "PUBLIC_KEY", generate_test_key(self.stage)[1]):
            with self.assertRaises(subprocess.CalledProcessError):
                self.download()

    def test_replaced_archive(self):
        self.sign()
        self.archive.write_bytes(b"swapped archive")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            self.download()
        self.assertFalse((self.root / self.archive.name).exists())

    def test_signed_manifest_must_match_exact_tag_and_targets(self):
        self.sign()
        with self.assertRaises(ValueError):
            assets.signed_checksums(self.stage, "v0.1.0")
        original = self.manifest.read_text()
        first, remaining = original.split("\n", 1)
        for bad in (remaining, first + "\n" + original, original.replace("  ", "  ../", 1)):
            self.manifest.write_text(bad)
            self.sign()
            with self.assertRaises(ValueError):
                self.download()
        self.assertEqual(client.fetch.call_count, 3)

    def test_publication_requires_matching_successful_run(self):
        run = dict(event="push", path=".github/workflows/release.yml", conclusion="success",
                   head_sha="checked", head_branch=TAG)
        for edits in ({"head_sha": "wrong"}, {"event": "pull_request"}, {"path": "other"},
                      {"conclusion": "failure"}, {"head_branch": "main"}):
            with patch.object(publisher, "output", side_effect=["checked", "", json.dumps(run | edits)]):
                with self.assertRaises(ValueError):
                    publisher.check_run(TAG, 1)
        with patch.object(publisher, "output", side_effect=["checked", "", json.dumps(run), "moved"]):
            with self.assertRaises(ValueError):
                publisher.check_run(TAG, 1)

    def test_publication_checks_signature_and_each_archive(self):
        publish_calls = []
        real_run = subprocess.run

        def run(cmd, **kwargs):
            if cmd[0] == "gh":
                publish_calls.append(cmd)
            else:
                return real_run(cmd, **kwargs)

        with patch.object(subprocess, "run", side_effect=run):
            publisher.publish(TAG, self.stage, self.key)
            self.assertEqual(len(publish_calls), 1)
            self.assertIn("--prerelease", publish_calls[0])
            self.assertIn(self.signature, publish_calls[0])
            self.assertIn(self.manifest, publish_calls[0])
            self.assertNotIn(self.key, publish_calls[0])
            self.archive.write_bytes(b"replaced")
            with self.assertRaises(ValueError):
                publisher.publish(TAG, self.stage, self.key)
            self.assertEqual(len(publish_calls), 1)


if __name__ == "__main__":
    unittest.main()
