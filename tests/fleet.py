"""Run against the real binary. Only loopback, private temporary state, no real writes to managed resources."""

import re, base64, contextlib, http.client, json, os, pathlib, secrets, socket, subprocess, sys, tempfile, time

BIN = pathlib.Path(sys.argv[1]).resolve()


def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def until(fn, timeout=35):
    end = time.monotonic() + timeout
    last = None
    while time.monotonic() < end:
        try:
            last = fn()
            if last:
                return last
        except (OSError, http.client.HTTPException) as ex:
            last = ex
        time.sleep(0.25)
    raise AssertionError(str(last)[:200])


class Node:
    def __init__(self, root, name, level="full"):
        self.dir = root / name
        self.dir.mkdir(mode=0o700)
        self.web, self.tls = port(), port()
        self.token = secrets.token_hex(32)
        self.key = self.dir / "login"
        self.key.write_text(self.token)
        self.key.chmod(0o600)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("PERCH_")}
        self.env.update(
            PERCH_TOKEN_FILE=str(self.key),
            PERCH_FLEET_DIR=str(self.dir),
            PERCH_FLEET_BIND=f"127.0.0.1:{self.tls}",
            PERCH_FLEET_ADDR=f"127.0.0.1:{self.tls}",
            PERCH_FLEET_LEVEL=level,
        )
        self.proc = None
        self.cookie = ""
        self.origin = f"http://127.0.0.1:{self.web}"

    def cli(self, command, data="", ok=True):
        run = subprocess.run(
            [BIN, command],
            env=self.env,
            input=data,
            text=True,
            capture_output=True,
            encoding="utf8",
            timeout=10,
        )
        assert (run.returncode == 0) == ok, run.stderr[:400]
        return run.stdout.strip()

    def start(self):
        self.proc = subprocess.Popen(
            [BIN, "--port", str(self.web)],
            env=self.env,
            stdout=subprocess.DEVNULL,
            stdin=subprocess.DEVNULL,
        )

    def stop(self):
        if self.proc is not None:
            self.proc.terminate()
            self.proc.wait(timeout=8)
            self.proc = None

    def post(self, path, body):
        c = http.client.HTTPConnection("127.0.0.1", self.web, timeout=40)
        try:
            c.request(
                "POST",
                path,
                body,
                {
                    "Content-Type": (
                        "application/json"
                        if path != "/login"
                        else "application/x-www-form-urlencoded"
                    ),
                    "Origin": self.origin,
                    "Cookie": self.cookie,
                },
            )
            r = c.getresponse()
            if r.getheader("Set-Cookie"):
                self.cookie = r.getheader("Set-Cookie").split(";")[0]
            return r.status, r.read()
        finally:
            c.close()

    def login(self):
        return self.post("/login", "token=" + self.token)[0] == 303

    def api(self, op, ok=True, **kwargs):
        code, body = self.post("/api/fleet", json.dumps(dict(op=op, **kwargs)))
        assert (code == 200) == ok, (op, code, body[:180])
        return json.loads(body)

    def info(self):
        return self.api("list")

    def peer(self, i):
        return next((x for x in self.info()["nodes"] if x["id"] == i), {})

    def add(self, other, name, level="full"):
        ticket = self.api("invite", name=name, level=level)
        other.id = other.cli("--fleet-join", json.dumps(ticket))
        if level == "full" and other.env["PERCH_FLEET_LEVEL"] == "full":
            other.recovery = other.cli("--fleet-arm")
        other.start()
        until(lambda: self.peer(other.id).get("pending"))
        self.api("approve", id=other.id)
        until(lambda: self.peer(other.id).get("online"))
        return ticket


def test(root, stack):
    a, b, c = [Node(root, x) for x in "abc"]
    # Keep the signed-release check isolated from the public update feed.
    a.env["PERCH_FLEET_RELEASES"] = str(root / "no-releases")
    for n in [a, b, c]:
        stack.callback(n.stop)
    a.id = a.cli("--fleet-init")
    a.recovery = a.cli("--fleet-arm")
    a.start()
    assert until(lambda: a.post("/api/fleet", '{"op":"list"}')[0]) == 303
    until(a.login)
    assert a.info()["leader"] == a.id
    ticket = a.add(b, "tokyo")
    assert len(a.info()["nodes"]) == 2
    b.stop()
    until(lambda: not a.peer(b.id)["online"])
    b.start()
    until(lambda: a.peer(b.id)["online"])
    c.env["PERCH_FLEET_LEVEL"] = "read"
    c.env["PERCH_FLEET_ADDR"] = f"localhost:{c.tls}"
    a.add(c, "reader")
    a.api("label", ids=[b.id, c.id], group="asia", tags=["edge"])
    assert a.peer(c.id)["tags"] == ["edge"]
    assert a.peer(c.id)["level"] == "read"
    ids = [a.id, b.id, c.id]

    def batch(call, ids=ids, **kw):
        return [r["result"] for r in a.api("batch", ids=ids, call=call, **kw)["outcomes"]]

    first = batch({"path": "/system"})
    assert all(r["status"] == 200 for r in first)
    check = batch({"path": "/@result/" + first[1]["job"]}, [b.id])[0]
    assert check.get("response_status") == 200 and check["target"] == b.id, check
    assert all("error" in r for r in batch({"path": "/system/access"}))
    alerts = batch({"path": "/notifications"}, ids[:2])
    forms = {}
    for host, r in zip(ids, alerts):
        rev = (
            re.search(rb'name="revision" value="([0-9]+)"', base64.b64decode(r["body64"]))
            .group(1)
            .decode()
        )
        forms[host] = {
            "path": "/notifications/rules",
            "form": f"revision={rev}&cpu=86&memory=87&disk=88&stage=apply",
        }
    changed = a.api("batch", calls=forms, ids=ids[:2], confirm=True)
    assert all(r["result"]["status"] == 303 for r in changed["outcomes"])
    conflict = a.api("batch", calls=forms, ids=ids[:2], confirm=True, stop_on_error=True)
    assert [r["result"]["stage"] for r in conflict["outcomes"]] == ["rejected", "skipped"]
    print("per-node alert writes, stale forms and stop-on-error OK", flush=True)
    preview = {"path": "/docker/new/nginx", "form": "name=perchtest&port=18079"}
    a.api("batch", ids=ids, call=preview, ok=False)
    results = batch(preview, confirm=True)
    assert "error" in results[2] and results[1]["status"] == 200
    a.api("policy", id=b.id, level="read")
    assert "error" in batch(preview, [b.id], confirm=True)[0]
    a.api("policy", id=b.id, level="full")
    outsider = Node(root, "duplicate")
    stack.callback(outsider.stop)
    outsider.id = outsider.cli("--fleet-join", json.dumps(ticket))
    outsider.start()
    time.sleep(3)
    assert not a.peer(outsider.id)
    outsider.stop()
    print("three nodes, local grant and center policy OK", flush=True)
    b.stop()
    until(lambda: not a.peer(b.id)["online"])
    assert "error" in batch(preview, [b.id], confirm=True)[0]
    b.start()
    until(lambda: a.peer(b.id)["online"])
    print("pair, approval, independent identity and reconnect OK", flush=True)

    a.api("retention", days=1, mib=8)
    assert a.api("storage")["limit"] == 8 * 1024 * 1024
    until(lambda: a.api("history", id=b.id)["samples"])
    before = a.api("history", id=b.id)["samples"][-1]["ts"]
    a.stop()
    time.sleep(17)
    offline_end = int(time.time())
    a.start()
    until(a.login)
    until(
        lambda: any(
            before < sample["ts"] <= offline_end for sample in a.api("history", id=b.id)["samples"]
        )
    )
    print("offline metrics recovered OK", flush=True)

    until(lambda: a.peer(b.id)["online"] and a.peer(c.id)["online"])
    updates = a.api("update", ids=[b.id, c.id], confirm=True)["outcomes"]
    assert [r["result"]["stage"] for r in updates] == ["rejected", "skipped"]
    assert updates[0]["result"].get("error") and updates[1]["result"]["skipped"]
    denied = a.api("update", ids=[c.id], confirm=True)["outcomes"][0]["result"]
    assert denied["stage"] == "rejected" and "完全管理" in denied["error"]
    assert len(a.api("audit")) > 0

    a.api("standby", id=c.id, ok=False)
    until(lambda: a.peer(b.id)["candidate"])
    a.api("standby", id=b.id)
    until(lambda: a.peer(b.id)["synchronized"])
    a.api("standby", id=None, expected=c.id, ok=False)
    assert a.info()["standby"] == b.id
    a.api("standby", id=None, expected=b.id)
    until(lambda: a.info()["retiring"] is None)
    a.api("migrate", id=b.id, confirm=True)
    until(b.login)
    assert b.info()["leader"] == b.id
    until(lambda: b.peer(a.id)["online"] and b.peer(c.id)["online"])
    assert b.peer(c.id)["tags"] == ["edge"]
    assert any(r["batch"] == changed["batch"] for r in b.api("receipts"))
    assert b.api("history", id=b.id)["samples"]
    print("handoff, former leader and third node follow OK", flush=True)
    until(lambda: b.peer(a.id)["candidate"])
    b.api("standby", id=a.id)
    until(lambda: b.peer(a.id)["synchronized"] and b.peer(c.id)["following"])
    b.stop()
    a.stop()
    a.cli("--fleet-takeover", a.recovery, ok=False)
    a.cli("--fleet-takeover-fenced", "wrong", ok=False)
    a.cli("--fleet-takeover-fenced", a.recovery)
    a.start()
    until(a.login)
    until(lambda: a.peer(c.id)["online"])
    assert a.info()["epoch"] == 3
    b.cli("--fleet-follow", b.recovery)
    b.start()
    until(lambda: a.peer(b.id)["online"])
    print("standby, fencing, recovery and old primary rejoin OK", flush=True)
    a.api("revoke", id=b.id, name=a.peer(b.id)["name"], pending=False, confirm=True)
    until(lambda: not a.peer(b.id))
    d = Node(root, "d")
    stack.callback(d.stop)
    d.id = d.cli("--fleet-join", json.dumps(ticket))
    d.start()
    time.sleep(3)
    assert not a.peer(d.id)
    print("revocation and invitation replay rejected OK", flush=True)
    e = Node(root, "readonly", "read")
    stack.callback(e.stop)
    e.id = e.cli("--fleet-init")
    e.start()
    until(e.login)
    assert e.peer(e.id)["level"] == "read"
    denied = e.api("batch", ids=[e.id], call=preview, confirm=True)
    assert denied["outcomes"][0]["result"]["stage"] == "rejected"
    print("local read-only policy OK", flush=True)


def recovery(root, stack):
    import sqlite3
    center, agent = Node(root, "center"), Node(root, "agent", "read")
    for node in (center, agent):
        stack.callback(node.stop)
    center.id = center.cli("--fleet-init")
    center.start()
    until(center.login)
    name = "edge"
    center.add(agent, name, "read")
    original = until(lambda: center.api("history", id=agent.id)["samples"])
    revoke = dict(id=agent.id, name=name, pending=False, confirm=True)
    assert center.post("/api/fleet", json.dumps(dict(op="revoke", id=agent.id)))[0] == 422
    for change in (dict(name="other"), dict(pending=True), dict(confirm=False)):
        center.api("revoke", ok=False, **(revoke | change))
    assert center.peer(agent.id)["online"]
    with contextlib.closing(sqlite3.connect(center.dir / "fleet.sqlite")) as db:
        db.execute("CREATE TRIGGER fail BEFORE INSERT ON audit BEGIN SELECT RAISE(ABORT,'full'); END")
        center.api("revoke", ok=False, **revoke)
        db.execute("DROP TRIGGER fail")
    center.stop()
    center.start()
    until(center.login)
    until(lambda: center.peer(agent.id).get("online"))
    center.api("revoke", **revoke)
    time.sleep(3)
    assert not center.peer(agent.id)
    until(lambda: agent.id in center.info()["unauthorized"])
    events = [e["entry"] for e in center.api("audit")]
    assert sum(e.get("stage") == "revoke" and e["id"] == agent.id for e in events) == 1
    assert sum(e.get("stage") == "missing_member" for e in events) == 1
    def backlog():
        with contextlib.closing(sqlite3.connect(agent.dir / "metrics.sqlite")) as db:
            return db.execute("SELECT ts FROM history WHERE pending=1").fetchone()
    queued = until(backlog)[0]
    agent.stop()
    ticket = center.api("invite", name=name, level="read")
    wrong = dict(ticket, leader=dict(ticket["leader"], cert="wrong"))
    agent.cli("--fleet-repair", json.dumps(wrong), ok=False)
    assert agent.cli("--fleet-repair", json.dumps(ticket)) == agent.id
    agent.start()
    until(lambda: center.peer(agent.id).get("pending"))
    assert agent.id not in center.info()["unauthorized"]
    assert not center.peer(agent.id)["online"] and backlog()
    center.api("approve", id=agent.id)
    until(lambda: center.peer(agent.id)["online"] and not backlog())
    stamps = {s["ts"] for s in center.api("history", id=agent.id)["samples"]}
    assert {original[0]["ts"], queued} <= stamps
    assert ticket["code"] not in json.dumps(center.api("audit"))
    print("revocation, atomic audit, original identity and backlog recovery OK", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        recovery(pathlib.Path(tmp), stack)
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        test(pathlib.Path(tmp), stack)
