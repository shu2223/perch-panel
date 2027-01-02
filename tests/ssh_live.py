"""Run as root in a disposable Ubuntu VM with openssh-server and /run/sshd.

ip addr add 192.0.2.73/32 dev lo
python3 tests/ssh_live.py /path/to/perch-panel
Only an ephemeral test public key is allowed. ForceCommand prevents installation.
"""
import contextlib
import io
import json
import os
import pathlib
import runpy
import socket
import subprocess
import sys
import tempfile
from unittest.mock import patch

from enrollment import request
from fleet import Node, port, until


def changed_during_handshake(root, host, number, fp):
    # Replay only the last scan. The actual SSH handshake sees a different host key.
    algorithm, blob, *_ = (root / "rsa.pub").read_text().split()
    previous = f"{host} {algorithm} {blob}\n".encode()
    real_run = subprocess.run

    def with_previous_scan(args, **kwargs):
        if args[0] == "/usr/bin/ssh-keyscan":
            return subprocess.CompletedProcess(args, 0, previous)
        return real_run(args, **kwargs)

    data = dict(op="install", host=host, port=str(number), user="root", auth="key",
                secret=(root / "client").read_text(), fingerprint=fp, payload="", launcher="true")
    helper = pathlib.Path(__file__).resolve().parents[1] / "deploy/enroll-ssh.py"
    with patch("subprocess.run", with_previous_scan), patch.object(sys, "stdin", io.StringIO(json.dumps(data))):
        try:
            runpy.run_path(str(helper), run_name="__main__")
        except SystemExit as error:
            assert error.code == 11, error.code
        else:
            raise AssertionError("host key changed after scanning")


def generate(path, kind, bits):
    subprocess.run(["ssh-keygen", "-q", "-N", "", "-t", kind, "-b", str(bits), "-f", path], check=True)
    return subprocess.check_output(["ssh-keygen", "-lf", str(path) + ".pub", "-E", "sha256"],
                                   text=True).split()[1]


@contextlib.contextmanager
def server(root, host, number, names, algorithms=None):
    config = [
        f"ListenAddress {host}", f"Port {number}", f"PidFile {root}/pid",
        f"AuthorizedKeysFile {root}/client.pub", "AllowUsers root", "PermitRootLogin prohibit-password",
        "AuthenticationMethods publickey", "UsePAM yes", "DisableForwarding yes",
        "ForceCommand exit 23", "LogLevel VERBOSE",
    ]
    config.extend(f"HostKey {root}/{name}" for name in names)
    if algorithms:
        config.append(f"HostKeyAlgorithms {algorithms}")
    (root / "sshd_config").write_text("\n".join(config) + "\n")
    with subprocess.Popen(["/usr/sbin/sshd", "-D", "-e", "-f", root / "sshd_config"],
                          stderr=subprocess.PIPE) as proc:
        try:
            def ready():
                assert proc.poll() is None, "sshd failed to start"
                with socket.create_connection((host, number), timeout=1):
                    return True
            until(ready)
            yield
        finally:
            proc.terminate()
            proc.wait(timeout=5)


def test(root):
    host = "192.0.2.73"  # assign this address to lo inside the isolated guest
    number = port()
    center = Node(root, "center")
    center.cli("--fleet-init")
    center.start()
    try:
        until(center.login)
        def post(op, **data):
            return request(center, "/fleet/add", dict(op=op, host=host, port=number, **data))

        def attempt(fp, expected, identity="client"):
            secret = (root / identity).read_text()
            result = post("install", user="root", auth="key", level="read", secret=secret, fingerprint=fp)
            def finished():
                status = post("status", job=result["job"])
                return status if status["state"] == "failed" else None
            status = until(finished, timeout=60)
            assert expected in status["message"] and not status["paired"], status
            assert secret.splitlines()[1] not in json.dumps(center.api("audit"))

        keys = {name: generate(root / name, kind, bits) for name, kind, bits in [
            ("client", "ed25519", 256), ("ed", "ed25519", 256), ("ec", "ecdsa", 256),
            ("rsa", "rsa", 3072), ("weak", "rsa", 1024), ("replacement", "rsa", 2048)]}
        with server(root, host, number, ["rsa"], "rsa-sha2-256"):
            assert post("scan")["keys"] == [dict(algorithm="ssh-rsa", bits=3072, fingerprint=keys["rsa"])]
            attempt(keys["rsa"], "未覆盖")
            attempt(keys["rsa"], "认证失败", "ed")
        with server(root, host, number, ["replacement"]):
            attempt(keys["rsa"], "指纹变化")
            changed_during_handshake(root, host, number, keys["rsa"])
        with server(root, host, number, ["weak"]):
            assert "error" in post("scan")
        with server(root, host, number, ["rsa"], "ssh-rsa"):
            # Older ssh-keyscan can obtain the public key even on SHA-1-only hosts.
            if "keys" in post("scan"):
                attempt(keys["rsa"], "协商安全")
        with server(root, host, number, ["rsa", "ec", "ed"]):
            assert {k["fingerprint"] for k in post("scan")["keys"]} == {keys[n] for n in ("rsa", "ec", "ed")}
            for name in ("ed", "ec", "rsa"):
                attempt(keys[name], "未覆盖")
        assert "error" in post("scan")
        print("PASS /fleet/add real SSH signatures, authentication, rotation, weak and unavailable hosts", flush=True)
    finally:
        center.stop()


if __name__ == "__main__":
    assert os.geteuid() == 0
    with tempfile.TemporaryDirectory(dir="/run") as folder:
        test(pathlib.Path(folder))
