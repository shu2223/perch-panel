"""Two supervised versions, loopback only. Pass current and next executables."""

from fleet_update import Supervised, b64, until, BIN
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from contextlib import ExitStack, closing
from pathlib import Path
import http.client, json, subprocess, sys, tempfile, urllib.parse, re, time, sqlite3
import platform as host

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
from sign_update import publish


def page(node, **fields):
    conn = http.client.HTTPConnection("127.0.0.1", node.web, timeout=20)
    try:
        conn.request(
            "POST" if fields else "GET",
            "/fleet/updates",
            urllib.parse.urlencode(fields, doseq=True) if fields else None,
            {
                "Origin": node.origin,
                "Cookie": node.cookie,
                "Content-Type": "application/x-www-form-urlencoded",
            },
        )
        r = conn.getresponse()
        return r.status, r.read().decode()
    finally:
        conn.close()


def version(path):
    return subprocess.check_output([path, "--version"], text=True).split()[-1]


def local_platform():
    machine = host.machine().lower()
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    return f"{host.system().lower()}-{arch}"


def run(root, stack, new, account=False):
    key = Ed25519PrivateKey.generate()
    a, b, c = [Supervised(root, name) for name in ("center", "one", "two")]
    for n in (a, b, c):
        stack.callback(n.stop)
        n.env["PERCH_UPDATE_PUBLIC_KEY"] = b64(key.public_key().public_bytes_raw())
    source = root / "feed"
    a.env["PERCH_FLEET_RELEASES"] = str(source)
    a.id = a.cli("--fleet-init")
    a.start()
    until(a.login)
    if account:
        password = "supervised-test-only-password"
        form = urllib.parse.urlencode(dict(username="sample", password=password,
                                          repeat=password, current=a.token))
        conn = http.client.HTTPConnection("127.0.0.1", a.web, timeout=30)
        try:
            conn.request("POST", "/system/access/account", form, {
                "Origin": a.origin, "Cookie": a.cookie,
                "Content-Type": "application/x-www-form-urlencoded",
            })
            assert conn.getresponse().status == 303
        finally:
            conn.close()
        saved = a.key.read_bytes()
        assert password.encode() not in saved and a.token.encode() not in saved

        def sign_in():
            return a.post("/login", urllib.parse.urlencode(
                dict(username="sample", password=password)))[0] == 303
        assert sign_in()
    else:
        sign_in = a.login
    a.add(b, "first")
    a.add(c, "second")
    platform = until(lambda: (a.peer(b.id)["info"] or {}).get("platform"))
    assert "更新中心" in page(a)[1]
    target = version(new)
    assert version(BIN) != target

    def check():
        return page(a, op="check")[0]

    publish(source, Ed25519PrivateKey.generate(), target, "fake", {platform: b"bad"})
    assert check() == 400 and "fake" not in page(a)[1]
    source.rename(root / "wrong-key")
    publish(source, key, target, "test notes", {platform: new.read_bytes()})
    assert check() == 303
    html = page(a)[1]
    assert "test notes" in html
    stamp = re.search('name="stamp" value="([^"]+)"', html)[1]
    context = dict(leader=a.id, epoch=a.info()["epoch"])

    def update(op, ids, **extra):
        return page(a, op=op, ids=ids, stamp=stamp, confirm="yes", **context, **extra)[0]

    assert update("agents", [b.id] * 100) == 400
    assert page(a, op="agents", ids=b.id, stamp=stamp)[0] == 400
    assert page(a, op="agents", ids=b.id, stamp="stale", confirm="yes", **context)[0] == 400
    source.rename(root / "disconnected")
    assert check() == 400
    assert update("agents", [b.id, c.id]) == 400
    (root / "disconnected").rename(source)
    assert check() == 303
    assert update("agents", [b.id, c.id]) == 303
    until(lambda: (a.peer(c.id)["info"] or {}).get("version") == target, 120)
    until(lambda: "批次完成" in page(a)[1])
    assert a.peer(b.id)["info"]["version"] == target
    assert update("center", a.id) == 303

    def verified_restart(message, expected):
        until(lambda: page(a)[0] == 303 and sign_in(), 90)
        if account:
            assert a.key.read_bytes() == saved
            assert not a.login()
            assert any(p.read_bytes() == saved for p in a.dir.glob("backup-*/login"))
        until(lambda: message in page(a)[1], 60)
        assert a.peer(a.id)["info"]["version"] == expected

    verified_restart("更新成功 · 已通过启动检查", target)
    if tuple(map(int, target.split("."))) >= (0, 26, 0):
        until(lambda: page(a)[1].count("监督程序 " + target + " · ") == 3)
        for agent in (b, c):
            assert a.peer(agent.id)["info"]["update"]["supervisor"] == target
    assert list(a.dir.glob("backup-*/fleet.sqlite"))
    code, response = page(a, op="rollback", ids=a.id, confirm="yes", previous="0", **context)
    assert code == 303, (code, re.findall('class="warn">([^<]+)', response))
    verified_restart("回退成功 · 已通过启动检查", version(BIN))
    until(lambda: "已恢复原程序" not in page(a)[1] and "试运行中" not in page(a)[1])
    print("PASS signed feed, interrupted check, pinned targets, serial Agents and center restart")


def failures(root, stack):
    key = Ed25519PrivateKey.generate()
    a, b, c = [Supervised(root, n) for n in ("center", "first", "next")]
    for n in (a, b, c):
        n.env["PERCH_UPDATE_PUBLIC_KEY"] = b64(key.public_key().public_bytes_raw())
        stack.callback(n.stop)
    source = root / "feed"
    a.env["PERCH_FLEET_RELEASES"] = str(source)
    a.id = a.cli("--fleet-init")
    a.start()
    until(a.login)
    if tuple(map(int, version(BIN).split("."))) >= (0, 26, 0):
        assert "监督程序 " + version(BIN) + " · 版本一致" in page(a)[1]
    a.add(b, "one")
    a.add(c, "two")
    platform = until(lambda: (a.peer(b.id)["info"] or {}).get("platform"))
    bad = b"invalid binary for failed trial"
    publish(source, key, "999.1.2", "failure test", {platform: bad})
    assert page(a, op="check")[0] == 303
    stamp = re.search('name="stamp" value="([^"]+)"', page(a)[1])[1]
    args = dict(stamp=stamp, leader=a.id, epoch=a.info()["epoch"], confirm="yes")
    assert page(a, op="schedule-agents", hour=24, ids=[b.id, c.id], **args)[0] == 400
    assert page(a, op="schedule-agents", hour=3, ids=[b.id, c.id], **args)[0] == 303
    assert "03:00 UTC" in page(a)[1]
    assert page(a, op="cancel")[0] == 303
    package = next(f for f in source.iterdir() if len(f.name) == 64)
    package.write_bytes(b"x" * len(bad))
    assert page(a, op="agents", ids=[b.id, c.id], **args)[0] == 303
    until(lambda: "SHA-256 不符" in page(a)[1])
    package.write_bytes(bad)
    assert page(a, op="agents", ids=[b.id, c.id], **args)[0] == 303
    until(lambda: "试启动失败" in page(a)[1], 100)
    assert a.peer(b.id)["info"]["update"]["result"] == "rolled_back"
    assert a.peer(c.id)["info"]["update"]["result"] == "original"
    assert page(a, op="schedule-center", hour=(time.gmtime().tm_hour + 1) % 24, ids=a.id, **args)[0] == 303
    assert page(a, op="center", ids=a.id, **args)[0] == 303
    until(lambda: page(a)[0] == 303 and a.login(), 90)
    assert "已恢复原程序" in page(a)[1] and "定时安装已关闭" in page(a)[1]
    assert a.peer(a.id)["info"]["version"] == version(BIN)
    print("PASS corrupt package, batch halted, failed trial recovery and schedule controls")


def scheduled(root, stack, new=None):
    a = Supervised(root, "center")
    stack.callback(a.stop)
    key = Ed25519PrivateKey.generate()
    a.env["PERCH_UPDATE_PUBLIC_KEY"] = b64(key.public_key().public_bytes_raw())
    source = root / "feed"
    a.env["PERCH_FLEET_RELEASES"] = str(source)
    a.id = a.cli("--fleet-init")
    a.start()
    until(a.login)
    assert page(a, op="off")[0] == 303
    if new:
        target = version(new)
        publish(source, key, target, "scheduled", {local_platform(): new.read_bytes()})
    # The first scheduler tick happens eight seconds after startup.
    assert (
        page(
            a,
            op="schedule-center",
            hour=time.gmtime(time.time() + 8).tm_hour,
            ids=a.id,
            confirm="yes",
            leader=a.id,
            epoch=a.info()["epoch"],
        )[0]
        == 303
    )
    if new:
        until(lambda: page(a)[0] == 303 and a.login(), 110)
        until(lambda: "更新成功 · 已通过启动检查" in page(a)[1])
        assert a.peer(a.id)["info"]["version"] == target
        assert "监督程序 " + target + " · " in page(a)[1]
        print("PASS scheduled center upgrade includes supervisor")
        return
    until(lambda: "定时安装检查失败" in page(a)[1], 85)
    assert "定时安装已关闭" in page(a)[1]
    print("PASS scheduled check runs and pauses on missing feed")


def interrupted_supervisor(root, stack):
    a = Supervised(root, "recovery")
    stack.callback(a.stop)
    a.env["PERCH_FLEET_RELEASES"] = str(root / "offline")
    a.env["PERCH_UPDATE_PUBLIC_KEY"] = b64(Ed25519PrivateKey.generate().public_key().public_bytes_raw())
    a.cli("--fleet-init")
    a.start()
    until(a.login)
    assert "监督程序 " + version(BIN) + " · 版本一致" in page(a)[1]
    a.stop()
    # Simulate loss of the new supervisor between exec and health commit.
    with closing(sqlite3.connect(a.dir / "upgrade.sqlite")) as db, db:
        db.execute("UPDATE versions SET trial=270000,ready=1,result='staged'")
        db.execute("INSERT INTO preferences VALUES('supervisor_trial','270000')")
        db.execute("INSERT OR REPLACE INTO preferences VALUES('schedule','interrupted')")
    a.start()
    until(a.login)
    html = page(a)[1]
    assert "监督程序试运行中断" in html and "定时安装已关闭" in html
    with closing(sqlite3.connect(a.dir / "upgrade.sqlite")) as db:
        assert db.execute("SELECT current,trial,ready,result FROM versions").fetchone() == (0,0,0,"rolled_back")
        assert not db.execute("SELECT 1 FROM preferences WHERE key='supervisor_trial'").fetchone()
    print("PASS interrupted handoff rejected, original pair and disabled schedule verified")


if __name__ == "__main__":
    if len(sys.argv) > 2:
        new = Path(sys.argv[2]).resolve()
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            run(Path(tmp), stack, new, "--account" in sys.argv[3:])
        if tuple(map(int, version(new).split("."))) >= (0, 26, 0):
            with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
                scheduled(Path(tmp), stack, new)
    else:
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            interrupted_supervisor(Path(tmp), stack)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        failures(Path(tmp), stack)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        scheduled(Path(tmp), stack)
