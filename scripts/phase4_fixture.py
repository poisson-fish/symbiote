"""Copy as test_example.py into the disposable WSL test workspace."""
import os
from pathlib import Path
import shutil
import unittest


class Isolation(unittest.TestCase):
    def test_isolated(self):
        self.assertEqual(os.getcwd(), "/src")
        self.assertEqual(os.environ["PATH"], "/usr/bin")
        self.assertFalse(any(key.startswith("WSL") for key in os.environ))
        for path in ["/mnt/c", "/init", "/run/WSL", "/usr/lib/wsl", "/proc/sys/fs/binfmt_misc",
                     "/src/windows", "/mnt/c/Windows/System32/cmd.exe"]:
            self.assertFalse(Path(path).exists(), path)
        for executable in ["cmd.exe", "powershell.exe", "wsl.exe"]:
            self.assertIsNone(shutil.which(executable))
        print("isolated-ok")
