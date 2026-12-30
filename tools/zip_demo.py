"""Package only verified demo files for GitHub Releases."""
from pathlib import Path
import sys
import tomllib
from zipfile import ZIP_DEFLATED, ZipFile

source, target = map(Path, sys.argv[1:])
version = tomllib.loads((Path(__file__).resolve().parents[1] / "Cargo.toml").read_text("utf-8"))["package"]["version"]
target.mkdir(parents=True, exist_ok=True)
with ZipFile(target / f"perch-{version}-windows-x86_64.zip", "x", ZIP_DEFLATED) as archive:
    for name in ("LICENSE", "Perch-Demo.exe", "使用说明.md", "THIRD-PARTY-NOTICES.txt", "SHA256SUMS"):
        archive.write(source / name, name)
