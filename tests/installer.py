"""Check the public installer CLI without installing a service."""
from pathlib import Path
import subprocess
import sys
import unittest
import os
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

    @unittest.skipUnless(sys.platform == "linux" and os.getuid() != 0, "requires an ordinary Linux user")
    def test_existing_state_blocks_both_entry_points(self):
        commands = [
            ["bash", "install.sh", "--check", "--offline", "missing"],
            [sys.executable, "deploy/fleet-install.py", "center", "--bind", "127.0.0.1:9443",
             "--address", "127.0.0.1:9443", "--binary", sys.executable, "--check"],
        ]
        for name in [".config/perch-panel", ".config/systemd/user/perch-panel.service",
                     ".local/share/perch-fleet", ".config/systemd/user/perch-fleet.service"]:
            with tempfile.TemporaryDirectory() as home:
                path = Path(home) / name
                path.parent.mkdir(parents=True)
                path.symlink_to("absent")
                for cmd in commands:
                    with self.subTest(name=name, entry=cmd[0]):
                        run = subprocess.run(cmd, cwd=root, env=dict(os.environ, HOME=home),
                                             capture_output=True, text=True)
                        self.assertNotEqual(run.returncode, 0)
                        self.assertIn("检测到" if cmd[0] == "bash" or "perch-panel" in name else "不会覆盖",
                                      run.stderr)
                        self.assertTrue(path.is_symlink())

    def test_preflight(self):
        output = subprocess.check_output(
            [sys.executable, root/"deploy/fleet-install.py", "center", "--help"],
            encoding="utf-8")
        self.assertIn("--check", output)


if __name__ == "__main__":
    unittest.main()
