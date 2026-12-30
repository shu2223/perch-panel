"""Check a packaged release using only the public download layout."""
import hashlib
import pathlib
import re
import sys
import tarfile
import tomllib

root = pathlib.Path(__file__).resolve().parents[1]
version = tomllib.loads((root / "Cargo.toml").read_text("utf-8"))["package"]["version"]
directory = pathlib.Path(sys.argv[1])
targets = sys.argv[2:] or ["x86_64", "aarch64"]
if not sys.argv[2:]:
    assert not list(directory.glob("*.zip")), "Only Linux packages are distributed"

# The standalone bootstrap may receive documentation fixes after the archives ship.
bootstrap = directory / "install.sh"
if bootstrap.exists():
    assert bootstrap.read_bytes() == (root / "install.sh").read_bytes()
    files = {bootstrap.name, *(f"perch-panel-{version}-linux-{a}.tar.gz" for a in targets)}
    sums = (directory / "SHA256SUMS").read_text().splitlines()
    expected = [hashlib.sha256((directory / name).read_bytes()).hexdigest() + "  " + name
                for name in files]
    assert sorted(sums) == sorted(expected)

for arch in targets:
    prefix = f"perch-panel-{version}-linux-{arch}"
    path = directory / (prefix + ".tar.gz")
    with tarfile.open(path) as tar:
        assert all(m.isfile() and m.name.startswith(prefix + "/") and ".." not in m.name
                   for m in tar)
        for component in ("agent-access.py", "docker-read.py"):
            assert tar.extractfile(prefix + "/" + component).read() == (root / "deploy" / component).read_bytes()
        assert tar.extractfile(prefix + "/center-access.py").read() == (root / "deploy/center-access.py").read_bytes()
        for guide in ("快速安装.md", "使用说明.md"):
            text = tar.extractfile(prefix + "/" + guide).read().decode()
            for link in re.findall(r"\]\(([^)]+)\)", text):
                if not link.startswith(("http:", "https:", "#")):
                    tar.getmember(prefix + "/" + link.split("#")[0])
        embedded = tar.extractfile(prefix + "/install.sh").read()
        if embedded != (root / "install.sh").read_bytes():
            # Published v0.21.0 tarballs retain their original platform hint.
            assert bootstrap.exists() and version == "0.21.0"
            assert hashlib.sha256(embedded).hexdigest() == (
                "99b3416169e576c0d48823c8c13824e391b42ed350acf5ed13274006e37fd66a"
            )
        for name in ("快速安装.md", "fleet-install.py", "migrate-updates.py", "更新中心.md", "fleetctl.py", "perch-panel", "LICENSE",
                     "使用说明.md", "运行与交接.md", "THIRD-PARTY-NOTICES.txt"):
            entry = tar.getmember(prefix + "/" + name)
            assert entry.size > 0
        assert tar.getmember(prefix + "/perch-panel").mode & 0o111
        assert tar.extractfile(prefix + "/fleet-install.py").read() == (root / "deploy/fleet-install.py").read_bytes()
        binary = tar.extractfile(prefix + "/perch-panel").read(20)
        assert binary[:6] == b"\x7fELF\x02\x01"
        assert int.from_bytes(binary[18:20], "little") == {"x86_64": 62, "aarch64": 183}[arch]
    print("verified", path.name)
