"""Run in an isolated directory next to a signed ARM64 companion, no service installation."""
import base64
import hashlib
import json
from pathlib import Path
import re
import shutil
import socket
import ssl
import tempfile
import struct
from fleet import Node, until
from enrollment import request


def check(root):
    center = Node(root, "smoke")
    center.cli("--fleet-init")
    directory = next(Path.cwd().glob("enroll-[0-9]*"))
    dest = center.dir / directory.name
    shutil.copytree(directory, dest)
    entry = json.loads((dest / "linux-aarch64.json").read_text())
    center.start()
    try:
        until(center.login)

        def claim():
            issued = request(center, "/fleet/add", dict(op="command", name="offline-arm", level="read"))
            payload = json.loads(base64.b64decode(re.search(r"<<<'([^']+)'", issued["command"])[1]))
            with socket.create_connection(("127.0.0.1", center.tls), timeout=20) as raw:
                with ssl._create_unverified_context().wrap_socket(raw) as channel:
                    assert hashlib.sha256(channel.getpeercert(binary_form=True)).hexdigest() == payload["pin"]
                    with channel.makefile("rb") as stream:
                        def frame():
                            length = struct.unpack(">I", stream.read(4))[0]
                            assert 0 < length <= 1048576
                            return json.loads(stream.read(length))
                        assert frame().startswith("perch/v1/")
                        msg = json.dumps(dict(bootstrap=payload["code"], arch="aarch64")).encode()
                        channel.sendall(struct.pack(">I", len(msg)) + msg)
                        assert frame()["native"] is True
                        size = struct.unpack(">Q", stream.read(8))[0]
                        assert size == entry["bytes"]
                        assert hashlib.sha256(stream.read(size)).hexdigest() == entry["sha256"]

        claim()
        print("ARM64 signed offline delivery verified")
        with (dest / entry["sha256"]).open("r+b") as file:
            file.write(b"BAD")
        try:
            claim()
        except (OSError, struct.error):
            print("Corrupted offline package refused")
        else:
            raise AssertionError("unexpected acceptance")
    finally:
        center.stop()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as d:
        check(Path(d))
