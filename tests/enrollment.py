"""Isolated live center. Never use a real login or install a service on the test host."""
from fleet import Node, until, contextlib, pathlib, tempfile, json, base64
import hashlib, http.client, ssl, socket, struct, re, urllib.parse


def request(a, path, fields=None):
    conn = http.client.HTTPConnection("127.0.0.1", a.web, timeout=240)
    try:
        conn.request("POST" if fields else "GET", path, urllib.parse.urlencode(fields or {}),
                     {"Origin": a.origin, "Cookie": a.cookie, "Content-Type": "application/x-www-form-urlencoded"})
        r = conn.getresponse()
        body = r.read().decode()
        assert r.status == 200, r.status
        return json.loads(body) if fields else body
    finally:
        conn.close()


def test(root, stack):
    a, b, c = [Node(root, x, "read") for x in "abc"]
    for n in (a,b,c):
        stack.callback(n.stop)
    a.cli("--fleet-init")
    a.start()
    until(a.login)
    existing = []
    for name in ("existing-1", "existing-2"):
        node = Node(root, name, "read")
        stack.callback(node.stop)
        a.add(node, name, "read")
        existing.append((node.id, name))
    page = request(a, "/fleet/add")
    assert "全自动安装" in page and "一条命令安装" in page
    post = lambda **kw: request(a, "/fleet/add", kw)
    assert "error" in post(op="scan", host="-oProxyCommand", port="22")
    assert "error" in post(op="command", name="", level="read")
    assert "error" in post(op="command", name="invalid", level="root")
    issued = post(op="command", name="Tokyo", level="read")
    job = issued["job"]
    assert post(op="status", job=job)["state"] == "waiting"
    payload = json.loads(base64.b64decode(re.search(r"<<<'([^']+)'", issued["command"])[1]))
    def claim():
        with socket.create_connection(("127.0.0.1", a.tls), timeout=20) as raw:
            with ssl._create_unverified_context().wrap_socket(raw) as sock:
                assert hashlib.sha256(sock.getpeercert(True)).hexdigest() == payload["pin"]
                assert payload["pin"] in page and "openssl s_client" in page
                f = sock.makefile("rb")
                def read():
                    return json.loads(f.read(struct.unpack(">I", f.read(4))[0]))
                read()
                data = json.dumps({"bootstrap":payload["code"],"arch":"test"}).encode()
                sock.sendall(struct.pack(">I", len(data))+data)
                return read()
    assert claim()["level"] == "read"
    assert post(op="status",job=job)["state"] == "installing"
    assert post(op="cancel",job=job)["state"] == "expired"
    issued = post(op="command", name="Tokyo", level="read")
    job = issued["job"]
    payload = json.loads(base64.b64decode(re.search(r"<<<'([^']+)'", issued["command"])[1]))
    ticket = claim()["ticket"]
    assert ticket["code"] != payload["code"]
    assert ticket["code"] not in json.dumps(a.api("audit"))
    try:
        claim()
        raise AssertionError("command reused")
    except (OSError, struct.error):
        pass
    for n in (b,c):
        n.env.pop("PERCH_FLEET_BIND")
        n.env.pop("PERCH_FLEET_ADDR")
        n.id = n.cli("--fleet-join", json.dumps(ticket))
        n.start()
    until(lambda: post(op="status", job=job)["state"] == "ready")
    assert len(a.info()["nodes"]) == 4
    for identity, name in existing:
        peer = a.peer(identity)
        assert peer["online"] and peer["name"] == name and peer["level"] == "read"
    assert all(not n["pending"] for n in a.info()["nodes"])
    print("automatic pairing, single use and two existing agents unchanged OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        test(pathlib.Path(tmp), stack)
