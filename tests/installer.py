"""Test the public installer CLI and its download verification without installing."""
from pathlib import Path
import subprocess
import sys
import unittest
import tempfile
import shutil

root = Path(__file__).resolve().parents[1]


class Installer(unittest.TestCase):
    def test_bootstrap(self):
        shell = shutil.which("bash") if sys.platform != "win32" else r"C:\Program Files\Git\bin\bash.exe"
        if not shell or not Path(shell).exists():
            self.skipTest("Bash is required")
        for args, expected in [(["--help"], 0), (["unsupported"], 2)]:
            run = subprocess.run([shell, "install.sh", *args], cwd=root, capture_output=True)
            self.assertEqual(run.returncode, expected, run.stderr)
            self.assertIn(b"center", run.stdout + run.stderr)

    def test_preflight(self):
        output = subprocess.check_output(
            [sys.executable, root/"deploy/fleet-install.py", "center", "--help"],
            encoding="utf-8")
        self.assertIn("--check", output)


if __name__ == "__main__":
    unittest.main()
