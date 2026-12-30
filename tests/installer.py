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
            ["bash", "install.sh", "agent", "--check", "--offline", "missing"],
            [sys.executable, "deploy/fleet-install.py", "agent", "--binary", sys.executable, "--check"],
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

    def test_agent_bootstrap_extracts_dependencies(self):
        import ast
        import hashlib
        import io
        import tarfile
        from types import SimpleNamespace

        # Exercise the offline extractor with a disposable archive on all hosts.
        code = (root / "install.sh").read_text(encoding="utf-8").split("<<'PY'\n",1)[1].split("\nPY\n",1)[0]
        tree = ast.parse(code)
        version = next(n.value.value for n in tree.body if isinstance(n, ast.Assign)
                       and n.targets[0].id == "VERSION")
        defs = [n for n in tree.body if isinstance(n, (ast.Import, ast.ImportFrom, ast.FunctionDef))]
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "out"
            dest.mkdir()
            stem = f"perch-panel-{version}-linux-x86_64"
            archive = Path(tmp) / (stem + ".tar.gz")
            with tarfile.open(archive, "w:gz") as tar:
                for name in ["perch-panel", "fleet-install.py", "agent-access.py", "docker-read.py"]:
                    entry = tarfile.TarInfo(stem + "/" + name)
                    entry.size = len(name)
                    tar.addfile(entry, io.BytesIO(name.encode()))
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            (Path(tmp) / "SHA256SUMS").write_text(f"{digest}  {archive.name}\n")
            env = dict(args=SimpleNamespace(role="agent", offline=Path(tmp)), VERSION=version)
            exec(compile(ast.Module(body=defs, type_ignores=[]), "installer", "exec"), env)
            env["subprocess"] = SimpleNamespace(check_output=lambda *a, **kw: "perch-panel " + version)
            env["unpack"](dest, "x86_64")
            for name in ["fleet-install.py", "agent-access.py", "docker-read.py"]:
                self.assertEqual((dest / name).read_text(), name)

    def test_preflight(self):
        output = subprocess.check_output(
            [sys.executable, root/"deploy/fleet-install.py", "center", "--help"],
            encoding="utf-8")
        self.assertIn("--check", output)


if __name__ == "__main__":
    unittest.main()
