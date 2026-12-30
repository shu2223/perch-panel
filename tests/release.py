"""Check a packaged release using only the public download layout."""
import hashlib
import pathlib
import re
import sys
import tarfile
import tomllib
import zipfile

root = pathlib.Path(__file__).resolve().parents[1]
version = tomllib.loads((root / "Cargo.toml").read_text("utf-8"))["package"]["version"]
directory = pathlib.Path(sys.argv[1])
targets = sys.argv[2:] or ["x86_64", "aarch64", "windows"]
for arch in targets:
    if arch == "windows":
        path = directory / f"perch-{version}-windows-x86_64.zip"
        with zipfile.ZipFile(path) as z:
            assert not z.testzip()
            assert set(z.namelist()) == {"Perch-Demo.exe", "LICENSE", "使用说明.md",
                                         "THIRD-PARTY-NOTICES.txt", "SHA256SUMS"}
            for line in z.read("SHA256SUMS").decode().splitlines():
                digest, name = line.split("  ", 1)
                assert hashlib.sha256(z.read(name)).hexdigest() == digest
    else:
        prefix = f"perch-panel-{version}-linux-{arch}"
        path = directory / (prefix + ".tar.gz")
        with tarfile.open(path) as tar:
            assert all(m.isfile() and m.name.startswith(prefix + "/") and ".." not in m.name
                       for m in tar)
            for guide in ("快速安装.md", "使用说明.md"):
                text = tar.extractfile(prefix + "/" + guide).read().decode()
                for link in re.findall(r"\]\(([^)]+)\)", text):
                    if not link.startswith(("http:", "https:", "#")):
                        tar.getmember(prefix + "/" + link.split("#")[0])
            assert tar.extractfile(prefix + "/install.sh").read() == (root / "install.sh").read_bytes()
            for name in ("快速安装.md", "fleet-install.py", "fleetctl.py", "perch-panel", "LICENSE",
                         "使用说明.md", "运行与交接.md", "THIRD-PARTY-NOTICES.txt"):
                entry = tar.getmember(prefix + "/" + name)
                assert entry.size > 0
            assert tar.getmember(prefix + "/perch-panel").mode & 0o111
            assert tar.extractfile(prefix + "/fleet-install.py").read() == (root / "deploy/fleet-install.py").read_bytes()
            binary = tar.extractfile(prefix + "/perch-panel").read(20)
            assert binary[:6] == b"\x7fELF\x02\x01"
            assert int.from_bytes(binary[18:20], "little") == {"x86_64": 62, "aarch64": 183}[arch]
    print("verified", path.name)
