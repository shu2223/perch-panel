"""Build the optional, demo-only Windows executable into a new directory."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys
import tomllib

from package import ROOT, cargo, check_paths, notices

TARGET = "x86_64-pc-windows-msvc"


def package(dest: Path):
    if sys.platform != "win32":
        raise RuntimeError("Build and verify the Windows demo on Windows.")
    if dest.exists():
        raise FileExistsError(dest)
    version = tomllib.loads((ROOT / "Cargo.toml").read_text("utf-8"))["package"]["version"]
    features = ["--features", "desktop-demo"]
    cargo("build", "--release", "--locked", "--target", TARGET, *features)
    meta = json.loads(cargo("metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET, *features))
    executable = Path(meta["target_directory"]) / TARGET / "release" / "perch-panel.exe"
    raw = executable.read_bytes()
    check_paths(raw)
    pe_offset = struct.unpack_from("<I", raw, 60)[0]
    if raw[:2] != b"MZ" or raw[pe_offset:pe_offset + 6] != b"PE\0\0\x64\x86":
        raise ValueError("Unexpected Windows executable")
    if subprocess.check_output([executable, "--version"]).decode().strip() != "perch-panel " + version:
        raise ValueError("Unexpected version")
    if b"--no-browser" not in subprocess.check_output([executable, "--help"]):
        raise ValueError("The executable is not the dedicated preview build")
    files = {
        "Perch-Demo.exe": raw,
        "LICENSE": (ROOT / "LICENSE").read_bytes(),
        "THIRD-PARTY-NOTICES.txt": notices(meta, version, "Windows"),
        "使用说明.md": (ROOT / "deploy/Windows演示.md").read_bytes(),
    }
    if version.encode() not in files["使用说明.md"].splitlines()[0]:
        raise ValueError("Update the Windows demo guide before packaging")
    sums = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, data in files.items())
    dest.mkdir(parents=True, exist_ok=False)
    for name, data in {**files, "SHA256SUMS": sums.encode()}.items():
        with (dest / name).open("xb") as f:
            f.write(data)
        if (dest / name).read_bytes() != data:
            raise OSError("Verification failed for " + name)
    print(version, "Windows demo", len(raw), "bytes verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dest", type=Path, help="New output directory")
    package(parser.parse_args().dest)
