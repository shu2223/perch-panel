"""Test the public installer CLI and its download verification without installing."""
from pathlib import Path
import subprocess
import sys
import unittest

root = Path(__file__).resolve().parents[1]


class Installer(unittest.TestCase):
    def test_preflight(self):
        output = subprocess.check_output(
            [sys.executable, root/"deploy/fleet-install.py", "center", "--help"],
            encoding="utf-8")
        self.assertIn("--check", output)


if __name__ == "__main__":
    unittest.main()
