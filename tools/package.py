"""Build both static Linux targets, verify package contents and write to a new directory."""
from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TARGETS = {"x86_64": 62, "aarch64": 183}


# Rust panic locations can include absolute paths to dependencies. Replace
# those prefixes at compile time and reject binaries with a local path left.
def source_paths():
    locations = [(Path.home(), "/build/home"), (ROOT, "/build/perch"),
                 (Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")), "/build/cargo")]
    for path, label in locations:
        path = path.resolve()
        if path.parent == path:
            continue
        for form in dict.fromkeys((str(path), path.as_posix())):
            yield form, label


def cargo(*args):
    env = os.environ.copy()
    if args[0] == "build":
        flags = env.get("CARGO_ENCODED_RUSTFLAGS")
        if flags is None:
            flags = "\x1f".join(env.get("RUSTFLAGS", "").split())
        remap = [f"--remap-path-prefix={prefix}={label}" for prefix, label in source_paths()]
        env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(filter(None, [flags, *remap]))
    return subprocess.check_output(["cargo", *args], cwd=ROOT, env=env)


def check_paths(data):
    for prefix, _ in source_paths():
        for sep in ("/", "\\"):
            if any((prefix + sep).encode(codec) in data for codec in ("utf-8", "utf-16-le")):
                raise ValueError("A local build path is present in the package")


def notices(metadata, version, system="Linux"):
    credits = [f"Perch {version} · Rust dependencies for {system}\n"]
    licenses = {}
    for pkg in metadata["packages"]:
        if not pkg["source"] and pkg["name"] != "aerop3":
            continue
        name = f"{pkg['name']} {pkg['version']}"
        url = "https://github.com/shu2223/AeroP" if pkg["name"] == "aerop3" else pkg.get("repository") or "https://crates.io/crates/" + pkg["name"]
        credits.append(f"{name} | {pkg['license']} | {url}")
        crate = Path(pkg["manifest_path"]).parent
        for file in sorted(crate.iterdir()):
            if file.is_file() and file.name.startswith(("LICENSE", "NOTICE", "COPYING")):
                text = file.read_text(encoding="utf-8-sig").strip()
                licenses.setdefault(text, []).append(name + " — " + file.name)
    credits.append("\nThe Apache License, Version 2.0 below also applies to bollard-stubs, maud and maud_macros.")
    for text, names in licenses.items():
        credits.extend(["\n" + "-" * 60, "\n".join(names), "\n" + text + "\n"])
    result = "\n".join(credits)
    if "Apache License" not in result or str(Path.home()) in result:
        raise ValueError("Check the dependency notices")
    return result.encode()


def verify_elf(data, machine):
    if data[:6] != b"\x7fELF\x02\x01" or int.from_bytes(data[18:20], "little") != machine:
        raise ValueError("Unexpected executable architecture")
    offset = struct.unpack_from("<Q", data, 32)[0]
    size, count = struct.unpack_from("<HH", data, 54)
    if not count or any(struct.unpack_from("<I", data, offset + i * size)[0] == 3 for i in range(count)):
        raise ValueError("Expected static Linux binary")


def archive(prefix, contents):
    stream = io.BytesIO()
    with gzip.GzipFile(fileobj=stream, mode="wb", mtime=0) as gz:
        with tarfile.open(mode="w", fileobj=gz) as tar:
            for name, data in contents.items():
                info = tarfile.TarInfo(prefix + "/" + name)
                info.size = len(data)
                info.mode = 0o755 if name == "perch-panel" else 0o644
                tar.addfile(info, io.BytesIO(data))
    data = stream.getvalue()
    with tarfile.open(mode="r:gz", fileobj=io.BytesIO(data)) as check:
        if check.getnames() != [prefix + "/" + name for name in contents]:
            raise ValueError("Unexpected files")
        for name, original in contents.items():
            member = check.getmember(prefix + "/" + name)
            if not member.isfile() or check.extractfile(member).read() != original:
                raise ValueError("Corrupt archive entry " + name)
            if name == "perch-panel" and member.mode != 0o755:
                raise ValueError("Missing execute bit")
    return data


def package(dest: Path, arch=None):
    if dest.exists():
        raise FileExistsError(dest)
    version = tomllib.loads((ROOT / "Cargo.toml").read_text("utf-8"))["package"]["version"]
    # Deployment guides share one directory with the fleet docs in an archive.
    def guide(name):
        data = (ROOT / "deploy" / name).read_bytes()
        return data.replace(b"](../docs/fleet/", b"](").replace(b"](../docs/AeroP31.md)", b"](AeroP31.md)").replace(b"](../install.sh)", b"](install.sh)")

    manual = guide("使用说明.md")
    if version.encode() not in manual.splitlines()[0]:
        raise ValueError("Update the deployment manual before packaging")
    result, sums = {}, []
    selected = [arch] if arch else TARGETS
    for arch in selected:
        machine = TARGETS[arch]
        target = arch + "-unknown-linux-musl"
        cargo("build", "--release", "--locked", "--target", target)
        meta = json.loads(cargo("metadata", "--locked", "--format-version", "1", "--filter-platform", target))
        binary = (Path(meta["target_directory"]) / target / "release" / "perch-panel").read_bytes()
        verify_elf(binary, machine)
        check_paths(binary)
        prefix = f"perch-panel-{version}-linux-{arch}"
        name = prefix + ".tar.gz"
        result[name] = archive(prefix, {
            "perch-panel": binary,
            "快速安装.md": guide("快速安装.md"),
            "install.sh": (ROOT / "install.sh").read_bytes(),
            "migrate-updates.py": (ROOT / "deploy/migrate-updates.py").read_bytes(),
            "fleet-install.py": (ROOT / "deploy/fleet-install.py").read_bytes(),
            "agent-access.py": (ROOT / "deploy/agent-access.py").read_bytes(),
            "docker-read.py": (ROOT / "deploy/docker-read.py").read_bytes(),
            "center-access.py": (ROOT / "deploy/center-access.py").read_bytes(),
            "fleetctl.py": (ROOT / "tools/fleetctl.py").read_bytes(),
            **{name: (ROOT / "docs/fleet" / name).read_bytes()
               for name in ("运行与交接.md", "接口契约.md", "整合使用与验收.md", "更新中心.md")},
            "perch-panel.service": (ROOT / "deploy/perch-panel.service").read_bytes(),
            "perch-web.service": (ROOT / "deploy/perch-web.service").read_bytes(),
            "perch-web@.service": (ROOT / "deploy/perch-web@.service").read_bytes(),
            "使用说明.md": manual,
            "AeroP31.md": (ROOT / "docs/AeroP31.md").read_bytes(),
            "Kubernetes.md": (ROOT / "deploy/Kubernetes.md").read_bytes(),
            "perch-reader.yaml": (ROOT / "deploy/perch-reader.yaml").read_bytes(),
            "LICENSE": (ROOT / "LICENSE").read_bytes(),
            "THIRD-PARTY-NOTICES.txt": notices(meta, version),
        })
        sums.append(hashlib.sha256(result[name]).hexdigest() + "  " + name)
        print(name, "ELF bytes:", len(binary), "archive bytes:", len(result[name]))
    result["SHA256SUMS"] = ("\n".join(sums) + "\n").encode()
    dest.mkdir(parents=True, exist_ok=False)
    for name, output in result.items():
        with (dest / name).open("xb") as stream:
            stream.write(output)
        if (dest / name).read_bytes() != output:
            raise OSError("Output verification failed: " + name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dest", type=Path, help="New output directory")
    parser.add_argument("--arch", choices=TARGETS)
    package(**vars(parser.parse_args()))
