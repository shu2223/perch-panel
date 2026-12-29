"""Integration test for single and grouped signed updates, includes a failed launch.
Requires python cryptography. Never touches the installed release or the user's keys.
"""

from fleet import BIN, Node, until
import contextlib, tempfile, pathlib, os, signal, subprocess, base64, json, hashlib
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey


class Supervised(Node):
    def start(self):
        self.proc = subprocess.Popen(
            [BIN, "--fleet-supervise", "--port", str(self.web)],
            env=self.env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            start_new_session=os.name != "nt",
        )

    def stop(self):
        if not self.proc or self.proc.poll() is not None:
            return
        if os.name == "nt":
            subprocess.run(
                ["taskkill.exe", "/pid", str(self.proc.pid), "/T", "/F"],
                check=True,
                stdout=subprocess.DEVNULL,
            )
        else:
            os.killpg(self.proc.pid, signal.SIGTERM)
        self.proc.wait(timeout=10)


def b64(data):
    return base64.b64encode(data).decode()


def release(root, key, serial, platform, data):
    digest = hashlib.sha256(data).hexdigest()
    text = f"perch-update-v1\n{serial}\n{platform}\n{len(data)}\n{digest}\n".encode()
    doc = dict(
        serial=serial,
        platform=platform,
        bytes=len(data),
        sha256=digest,
        signature=b64(key.sign(text)),
    )
    (root / digest).write_bytes(data)
    (root / (platform + ".json")).write_text(json.dumps(doc))


def run(root, stack):
    key = Ed25519PrivateKey.generate()
    a = Node(root, "central")
    b = Supervised(root, "remote")
    c = Node(root, "unprivileged", "read")
    for n in [a, b, c]:
        n.env.update(PERCH_UPDATE_PUBLIC_KEY=b64(key.public_key().public_bytes_raw()))
        stack.callback(n.stop)
    a.env.update(PERCH_FLEET_RELEASES=str(root))
    a.id = a.cli("--fleet-init")
    a.start()
    until(a.login)
    a.add(b, "remote")
    a.add(c, "restricted")
    platform = until(lambda: a.peer(b.id).get("info", {}).get("platform"))

    def status():
        return (a.peer(b.id).get("info") or {}).get("update") or {}

    release(root, Ed25519PrivateKey.generate(), 1, platform, b"untrusted")
    assert "error" in a.api("update", ids=[b.id], confirm=True)["outcomes"][0]["result"]
    print("unsigned by local publisher, refused OK", flush=True)
    release(root, key, 1, platform, b"intentionally invalid test executable")
    result = a.api("update", ids=[b.id], confirm=True)["outcomes"][0]["result"]
    assert result.get("status") == 202, result
    until(lambda: status().get("result") == "rolled_back")
    print("failed launch -> rollback OK", flush=True)
    release(root, key, 2, platform, BIN.read_bytes())
    results = a.api("update", ids=[b.id, c.id], confirm=True)["outcomes"]
    assert results[0]["result"]["status"] == 202 and "error" in results[1]["result"]
    until(lambda: status().get("current") == 2, timeout=70)
    print("signed binary installed and reconnected, read-only node skipped OK", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        run(pathlib.Path(tmp), stack)
