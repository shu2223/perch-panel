"""Offline release step. Keep the Ed25519 PEM outside the checkout and build workers."""

import argparse
import base64
import getpass
import hashlib
import json
from pathlib import Path
import re
import tarfile
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import load_pem_private_key


def b64(data):
    return base64.b64encode(data).decode("ascii")


def publish(dest, key, version, notes, binaries):
    if not re.fullmatch(r"(?:0|[1-9][0-9]{0,3})(?:\.(?:0|[1-9][0-9]{0,3})){2}", version):
        raise ValueError("Expected a stable major.minor.patch")
    major, minor, patch = map(int, version.split("."))
    serial = (major * 10000 + minor) * 10000 + patch
    if not serial or not notes.strip() or len(notes.encode()) > 8192 or not binaries:
        raise ValueError("Missing version, target or release notes (max 8 KiB)")
    dest.mkdir(mode=0o700, parents=True, exist_ok=False)
    releases = {}
    for platform, data in binaries.items():
        if not re.fullmatch("[a-z0-9_-]{1,63}", platform) or not 0 < len(data) <= 256 * 1024**2:
            raise ValueError("Unexpected platform or file size")
        digest = hashlib.sha256(data).hexdigest()
        msg = f"perch-update-v2\n{version}\n{serial}\n{platform}\n{len(data)}\n{digest}\n"
        releases[platform] = dict(
            version=version,
            serial=serial,
            platform=platform,
            bytes=len(data),
            sha256=digest,
            signature=b64(key.sign(msg.encode())),
        )
        (dest / digest).write_bytes(data)
    payload = json.dumps(
        dict(version=version, notes=notes, releases=releases),
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )
    signature = b64(key.sign(("perch-stable-v1\n" + payload).encode()))
    (dest / "perch-stable.json").write_text(
        json.dumps(dict(payload=payload, signature=signature), ensure_ascii=False), "utf8"
    )


def main():
    from package import TARGETS, verify_elf

    p = argparse.ArgumentParser(description="Sign reviewed Linux archives for Perch stable")
    p.add_argument("version")
    p.add_argument("archives", type=Path)
    p.add_argument("notes", type=Path)
    p.add_argument("dest", type=Path)
    p.add_argument("--key", type=Path, required=True, help="Encrypted Ed25519 private PEM")
    p.add_argument("--public", required=True, help="Pinned public key (Base64)")
    args = p.parse_args()
    binaries = {}
    for arch, machine in TARGETS.items():
        name = f"perch-panel-{args.version}-linux-{arch}"
        with tarfile.open(args.archives / (name + ".tar.gz")) as archive:
            binary = archive.getmember(name + "/perch-panel")
            if not binary.isfile() or not 0 < binary.size <= 256 * 1024**2:
                p.error("Unexpected package member")
            data = archive.extractfile(binary).read()
            verify_elf(data, machine)
            binaries["linux-" + arch] = data
    key = load_pem_private_key(args.key.read_bytes(), getpass.getpass("PEM password: ").encode())
    if not isinstance(key, Ed25519PrivateKey) or b64(key.public_key().public_bytes_raw()) != args.public:
        p.error("Signer differs from the pinned publisher")
    publish(args.dest, key, args.version, args.notes.read_text("utf8"), binaries)


if __name__ == "__main__":
    main()
