"""Destructive installation test. Only run in an opt-in disposable Ubuntu VM."""
import contextlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile

from fleet import Node, until
from enrollment import request
from ssh_live import generate


def test(root, stack):
    a = Node(root, "center")
    a.env["PERCH_FLEET_ADDR"] = "127.0.0.1:9443"
    assert a.tls != 9443
    a.cli("--fleet-init")
    a.start()
    stack.callback(a.stop)
    until(a.login)
    address = "192.0.2.73"
    fp = generate(root / "server", "rsa", 3072)
    login_fp = generate(root / "client", "ed25519", 256)
    secret = (root / "client").read_text()
    # Even GatewayPorts=yes must not turn a private route into a public listener.
    config = root / "sshd_config"
    config.write_text(f"""Port 2022
ListenAddress {address}
HostKey {root}/server
HostKeyAlgorithms rsa-sha2-512
GatewayPorts yes
UsePAM yes
PasswordAuthentication no
PermitRootLogin prohibit-password
Match User root
    AuthorizedKeysFile {root}/client.pub
""")
    sshd = subprocess.Popen(["/usr/sbin/sshd", "-D", "-e", "-f", config])
    stack.callback(sshd.terminate)

    def post(op, **kw):
        return request(a, "/fleet/add", dict(op=op, host=address, port="2022", **kw))

    keys = until(lambda: post("scan").get("keys"))
    assert len(keys) == 1 and keys[0]["fingerprint"] == fp

    def install():
        result = post("install", user="root", auth="key", secret=secret, name="LA-lab",
                      level="full", fingerprint=fp)
        assert "job" in result, result.get("error")

        def done():
            status = post("status", job=result["job"])
            return status if status["state"] in ("ready", "failed") else None
        return until(done, timeout=320)

    result = install()
    print("Tunnel installation", result, flush=True)
    assert result["state"] == "ready", result
    assert secret.splitlines()[3] not in str(a.api("audit"))
    member = next(n for n in a.info()["nodes"] if n["name"] == "LA-lab")
    assert member["online"] and member["tunnel"]
    folder, = (a.dir / "tunnels").iterdir()
    dedicated = subprocess.check_output(["ssh-keygen", "-lf", folder / "identity"], text=True).split()[1]
    assert dedicated != login_fp
    assert all(secret.splitlines()[3].encode() not in p.read_bytes() for p in folder.iterdir())
    port = json.loads((folder / "route").read_text())["listen"]

    def listening():
        rows = subprocess.check_output(["ss", "-Hlnt", "sport", "=", ":" + str(port)], text=True)
        if not rows:
            return False
        assert [row.split()[3] for row in rows.splitlines()] == [f"127.0.0.1:{port}"]
        return True

    assert listening()
    assert "未覆盖" in install()["message"]
    assert a.peer(member["id"])["online"]
    print("DUPLICATE-PASS", flush=True)

    def ssh_pid():
        for process in Path("/proc").glob("[0-9]*/cwd"):
            try:
                if process.readlink() == folder:
                    return int(process.parent.name)
            except OSError:
                pass
    pid = until(ssh_pid)
    os.kill(pid, signal.SIGKILL)
    until(lambda: ssh_pid() and ssh_pid() != pid and listening(), timeout=100)
    a.stop()
    until(lambda: not listening(), timeout=80)
    a.start()
    until(a.login)
    until(lambda: a.peer(member["id"])["online"], timeout=100)
    print("RECONNECT-PASS", flush=True)
    a.api("revoke", id=member["id"], name=member["name"], pending=False, confirm=True)
    until(lambda: not a.peer(member["id"]))
    until(lambda: not folder.exists() and not listening())
    until(lambda: not Path("/var/lib/perch-tunnel/.ssh/authorized_keys").read_bytes())
    print("REVOKE-PASS", flush=True)


if __name__ == "__main__":
    if os.environ.get("PERCH_DISPOSABLE_VM") != "1" or os.geteuid() or socket.gethostname() != "perch-lab":
        raise SystemExit("Disposable perch-lab VM only. See tests/ssh_live.py.")
    with tempfile.TemporaryDirectory(dir="/run") as d, contextlib.ExitStack() as stack:
        test(Path(d), stack)
