"""Disposable offline Ubuntu VM only. Use three binaries, 0.22.1, 0.25.0, 0.26.0.

Run with PERCH_DISPOSABLE_VM=1 in a fresh VM without Perch units.
As root this tests system services. As an ordinary user with a running
systemd user manager it tests the original user service and its permissions.
"""
import json
import os
import re
import shutil
import sqlite3
from contextlib import closing
import subprocess
import sys
import tempfile
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from fleet import Node, until, BIN
from update_center import page, publish, version, b64


def system(*args):
    cmd = ["systemctl"] if os.geteuid() == 0 else ["systemctl", "--user"]
    return subprocess.check_output([*cmd, *args], text=True).strip()


class Unit(Node):
    def __init__(self, root, name, key, feed):
        super().__init__(root, name)
        self.unit = "perch-" + name + ".service"
        self.config = Path("/run/systemd/system") / self.unit
        self.base = self.dir / "perch-panel"
        shutil.copyfile(BIN, self.base)
        self.base.chmod(0o700)
        if name == "agent":
            self.dir = self.dir / "state"
            self.dir.mkdir(mode=0o700)
            self.env["PERCH_FLEET_DIR"] = str(self.dir)
        if os.geteuid() == 0:
            self.env["PERCH_" + name.upper() + "_SYSTEM"] = "1"
        else:
            self.unit = "perch-fleet.service"
            self.config = Path(os.environ["XDG_RUNTIME_DIR"]) / "systemd/user" / self.unit
            self.config.parent.mkdir(exist_ok=True, parents=True)
        self.env["PERCH_UPDATE_PUBLIC_KEY"] = key
        self.env["PERCH_FLEET_RELEASES"] = str(feed)

    def start(self):
        if system("show", self.unit, "-p", "LoadState", "--value") != "not-found":
            raise RuntimeError("refusing to use an existing service")
        with self.config.open("x") as unit:
            unit.write("[Service]\nRestart=on-failure\nRestartSec=2\nNoNewPrivileges=yes\nUMask=0077\n")
            if self.unit == "perch-agent.service":
                unit.write("RuntimeDirectory=perch-agent\n")
            for key, value in self.env.items():
                if key.startswith("PERCH_"):
                    unit.write(f"Environment={key}={value}\n")
            unit.write(f"ExecStart={self.base} --fleet-supervise --port {self.web}\n")
        self.created = True
        system("daemon-reload")
        system("start", self.unit)

    def pair(self):
        pid = system("show", self.unit, "-p", "MainPID", "--value")
        parent = Path("/proc") / pid
        child = (parent / "task" / pid / "children").read_text().split()
        assert len(child) == 1, child
        return version(parent / "exe"), version(Path("/proc") / child[0] / "exe")

    def events(self):
        with closing(sqlite3.connect(self.dir / "upgrade.sqlite")) as db:
            return db.execute("SELECT note FROM events ORDER BY seq DESC LIMIT 6").fetchall()

    def stop(self):
        system("stop", self.unit)
        self.config.unlink()
        system("daemon-reload")


def run(root, old, new):
    key = Ed25519PrivateKey.generate()
    public = b64(key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw))
    source = root / "feed"
    a, b = [Unit(root, name, public, source) for name in ("center", "agent")]
    a.id = a.cli("--fleet-init")
    a.start()
    try:
        until(a.login)
        a.add(b, "agent")
        context = dict(leader=a.id, epoch=a.info()["epoch"], confirm="yes")

        def restart(expected):
            def ready():
                status, body = page(a)
                if status == 303:
                    a.login()
                    return False
                if status != 200 or "试运行中，请等待" in body:
                    return False
                # The previous page may still be readable between staging
                # and restart. The next list request can already return 503.
                code, raw = a.post("/api/fleet", '{"op":"list"}')
                if code != 200:
                    return False
                current = next(n for n in json.loads(raw)["nodes"] if n["id"] == a.id)
                return current["info"]["version"] == expected
            until(ready, 165)
            until(lambda: a.peer(b.id).get("online"), 70)

        for path in (old, new):
            target = version(path)
            if source.exists():
                source.rename(root / "prior")
            publish(source, key, target, "local VM", {"linux-x86_64": path.read_bytes()})
            assert page(a, op="check")[0] == 303
            stamp = re.search('name="stamp" value="([^"]+)"', page(a)[1])[1]
            assert page(a, op="center", ids=a.id, stamp=stamp, **context)[0] == 303
            restart(target)
            print("center", a.pair(), flush=True)
            assert page(a, op="agents", ids=b.id, stamp=stamp, **context)[0] == 303
            until(lambda: (a.peer(b.id).get("info") or {}).get("version") == target and
                  f"已重连并验证 {target}" in page(a)[1], 150)
            print("agent", b.pair(), flush=True)
            expected = (version(BIN) if path == old else target, target)
            assert a.pair() == b.pair() == expected
        assert page(a)[1].count("监督程序 " + target + " · 版本一致") == 2
        assert "兼容启动" not in page(a)[1]
        system("restart", a.unit)
        restart(target)
        assert a.pair() == (target, target)
        print("PASS reboot selection", flush=True)
        # A signed test executable can answer the preflight query but exits as
        # soon as it is given control of the service. systemd must re-enter
        # the bootstrap, reject the interrupted trial and recover both PIDs.
        source.rename(root / "current")
        fail = b'#!/bin/sh\nif [ "$1" = "--version" ]; then echo "perch-panel 0.27.0"; exit 0; fi\nexit 1\n'
        publish(source, key, "0.27.0", "VM failure", {"linux-x86_64": fail})
        assert page(a, op="check")[0] == 303
        stamp = re.search('name="stamp" value="([^"]+)"', page(a)[1])[1]
        assert page(a, op="center", ids=a.id, stamp=stamp, **context)[0] == 303
        until(lambda: any("监督程序试运行中断" in row[0] for row in a.events()), 100)
        until(a.login, 90)
        assert "已恢复原程序" in page(a)[1]
        assert a.pair() == (target, target)
        print("PASS recovery after failed supervisor exec", flush=True)
        assert page(a, op="rollback", ids=a.id, previous="250000", **context)[0] == 303
        restart(version(old))
        assert a.pair() == (version(old), version(old))
        assert b.pair() == (target, target)
        print("PASS paired rollback and independent Agent", flush=True)
    except Exception:
        for node in (a, b):
            if (node.dir / "upgrade.sqlite").exists():
                print(node.unit, node.events(), flush=True)
        raise
    finally:
        if getattr(b, "created", False):
            b.stop()
        a.stop()


def run_user(root, new):
    key = Ed25519PrivateKey.generate()
    source = root / "feed"
    public = b64(key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw))
    a = Unit(root, "center", public, source)
    a.id = a.cli("--fleet-init")
    target = version(new)
    publish(source, key, target, "user VM", {"linux-x86_64": new.read_bytes()})
    a.start()
    try:
        until(a.login)
        context = dict(leader=a.id, epoch=a.info()["epoch"], ids=a.id, confirm="yes")

        def install():
            assert page(a, op="check")[0] == 303
            stamp = re.search('name="stamp" value="([^"]+)"', page(a)[1])[1]
            assert page(a, op="center", stamp=stamp, **context)[0] == 303
            until(lambda: page(a)[0] == 303 and a.login(), 150)
            until(lambda: page(a)[0] == 200 and "试运行中，请等待" not in page(a)[1])

        # The group cannot traverse the private parent. Simulate unsafe
        # entry permissions and make sure no migration is attempted.
        a.base.chmod(0o720)
        install()
        assert any("监督程序迁移失败" in row[0] for row in a.events())
        assert not a.base.with_suffix(".initial").exists()
        assert a.pair() == (version(BIN), version(BIN))
        print("PASS unsafe entry refused", flush=True)
        a.base.chmod(0o700)
        install()
        assert a.pair() == (target, target)
        assert page(a, op="rollback", previous="0", **context)[0] == 303
        until(lambda: page(a)[0] == 303 and a.login(), 120)
        until(lambda: page(a)[0] == 200 and "试运行中，请等待" not in page(a)[1])
        assert a.pair() == (version(BIN), version(BIN))
        print("PASS user migration and original rollback", flush=True)
    except Exception:
        print(a.events(), flush=True)
        raise
    finally:
        a.stop()


if __name__ == "__main__":
    if os.environ.get("PERCH_DISPOSABLE_VM") != "1":
        sys.exit("Requires an explicitly isolated disposable VM")
    if os.geteuid() == 0:
        with tempfile.TemporaryDirectory(dir="/run") as tmp:
            run(Path(tmp), Path(sys.argv[2]), Path(sys.argv[3]))
    else:
        with tempfile.TemporaryDirectory(dir=os.environ["XDG_RUNTIME_DIR"]) as tmp:
            run_user(Path(tmp), Path(sys.argv[3]))
