"""Disposable Ubuntu VM only. Drive the public fleet API against a real root Agent."""

import base64
import html
import http.client
from urllib.parse import urlencode
import io
import os
import re
import subprocess
import socket
import select
import tempfile
import time
import zipfile
from pathlib import Path

from fleet import Node, until

PATH = "/system/network/vpn/p31"
UNIT = "perch-aerop31.service"
ROOT = Path("/var/lib/perch-aerop31")


def exercise(center, agent):
    def request(path=PATH, form=None, expected=200):
        call = dict(path=path)
        if form is not None:
            call["form"] = form
        out = center.api("batch", ids=[agent.id], call=call, confirm=form is not None)
        res = out["outcomes"][0]["result"]
        assert res.get("status") == expected, (
            path,
            res.get("status"),
            res.get("stage"),
        )
        if expected == 303:
            return res["location"]
        return base64.b64decode(res["body64"])

    page = request().decode()
    assert "原生部署" in page and "无需安装 Docker" in page
    assert re.search('value="native" checked', page), "native not enabled"
    print("SETUP-PASS", flush=True)
    args = "op=deploy&backend=native&host=9.8.7.6&port=42000&mode=full&dns=1.1.1.1"
    slug = agent.id.replace("+", "-").replace("/", "_").rstrip("=")
    prefix = "/nodes/" + slug

    def web(path, form=None):
        conn = http.client.HTTPConnection("127.0.0.1", center.web, timeout=60)
        try:
            conn.request(
                "GET" if form is None else "POST",
                path,
                form,
                {
                    "Content-Type": "application/x-www-form-urlencoded",
                    "Cookie": center.cookie,
                    "Origin": center.origin,
                },
            )
            res = conn.getresponse()
            return res.status, res.getheader("Location"), res.read().decode()
        finally:
            conn.close()

    code, _, screen = web(prefix + PATH)
    assert code == 200 and 'value="native"' in screen and 'name="backend"' in screen
    code, _, preview = web(prefix + PATH, args)
    assert (
        code == 200
        and "原生部署 AeroP 3.1" in preview
        and "确认发送到此主机" in preview
    )
    assert not ROOT.exists()
    payload = html.unescape(re.search('name="payload" value="([^"]+)"', preview)[1])
    code, location, _ = web(
        "/fleet/send/" + slug, urlencode({"confirm": "yes", "payload": payload})
    )
    assert code == 303 and location.startswith(prefix + "/docker/jobs/")
    job = location[len(prefix) :]
    print("REMOTE-CONFIRM-PASS", flush=True)

    def ready():
        page = request(job).decode()
        if "failure" in page and 'role="alert"' in page:
            raise AssertionError(re.findall(r'role="alert">([^<]+)', page)[:1])
        return "显示 P3.1 二维码" in page

    until(ready, 480)
    info = request().decode()
    assert "网关已就绪" in info and "未验证" in info and "aerop://" not in info
    node = re.search('name="id" value="([a-f0-9]{64})"', info)[1]
    assert ROOT.stat().st_mode & 0o077 == 0
    assert (
        subprocess.check_output(["systemctl", "is-enabled", UNIT]).strip() == b"enabled"
    )

    def change(op, expected=303):
        return request(form=f"op={op}&id={node}", expected=expected)

    data = change("download", 200)
    with zipfile.ZipFile(io.BytesIO(data)) as bundle:
        assert set(bundle.namelist()) == {"p3.toml", "ca.der", "cert.der", "secret.key"}
        assert b"9.8.7.6:42000" in bundle.read("p3.toml")
        if os.getenv("PERCH_VM_TEST_CLIENT"):
            with tempfile.TemporaryDirectory() as work:
                bundle.extractall(work)
                script = Path(__file__).with_name("native_vpn_client.sh")
                with subprocess.Popen(
                    ["bash", script, work],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    bufsize=0,
                ) as proc:
                    while True:
                        assert select.select([proc.stdout], [], [], 80)[0]
                        line = proc.stdout.readline().strip()
                        assert line, "client exited before data test"
                        print(line.decode(), flush=True)
                        if line == b"client-ready":
                            break
                    try:
                        assert "已检测到客户端隧道" in request().decode()
                        print("CONNECTED-PASS", flush=True)
                    finally:
                        proc.stdin.write(b"done\n")
                    assert proc.wait(timeout=50) == 0
                    print(proc.stdout.read().decode(), flush=True)
            until(lambda: "等待客户端连接" in request().decode(), 40)
    client_file = ROOT / "client.json"
    saved = client_file.read_bytes()
    try:
        client_file.write_bytes(saved + b" ")
        change("download", 409)
    finally:
        client_file.write_bytes(saved)
    assert b"aerop://3.1/" in change("reveal", 200)
    print("GATEWAY-EXPORT-PASS", flush=True)
    request(PATH + "/delete", f"id={node}&confirm=yes", 409)
    change("restart")
    assert data == change("download", 200)
    change("stop")
    change("download", 409)
    assert subprocess.run(["systemctl", "is-enabled", "--quiet", UNIT]).returncode != 0
    if os.getenv("PERCH_VM_PENDING_NETWORK"):
        # Only a known template may migrate, and only on an explicit start.
        unit = Path("/etc/systemd/system", UNIT)
        current = unit.read_text()
        legacy = current.replace(
            "After=network.target",
            "Wants=network-online.target\nAfter=network-online.target",
        )
        legacy = "".join(
            line for line in legacy.splitlines(keepends=True)
            if not line.startswith(("ExecStartPre=", "TimeoutStartSec="))
        )
        assert current != legacy
        unit.write_text(legacy + "# external change\n")
        change("start", 409)
        assert unit.read_text().endswith("# external change\n")
        unit.write_text(legacy)
        subprocess.run(["systemctl", "daemon-reload"], check=True)

    # A failed start must not arm autostart on the next boot.

    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as other:
        other.bind(("0.0.0.0", 42000))
        change("start", 409)
    assert subprocess.run(["systemctl", "is-enabled", "--quiet", UNIT]).returncode != 0
    change("start")
    if os.getenv("PERCH_VM_PENDING_NETWORK"):
        assert unit.read_text() == current
        print("LEGACY-UNIT-PASS", flush=True)
        # Simulate boot with a late egress route. Only block the test destination.
        subprocess.run(["systemctl", "stop", UNIT], check=True)
        rule = ["priority", "71", "to", "1.1.1.1/32", "unreachable"]
        subprocess.run(["ip", "-4", "rule", "add", *rule], check=True)
        try:
            assert subprocess.run(["ip", "-4", "route", "get", "1.1.1.1"],
                                  capture_output=True).returncode != 0
            subprocess.run(["systemctl", "start", "--no-block", UNIT], check=True)
            time.sleep(20)
            assert subprocess.check_output(
                ["systemctl", "show", "-p", "SubState", "--value", UNIT]
            ).strip() == b"start-pre"
        finally:
            subprocess.run(["ip", "-4", "rule", "del", *rule], check=True)
        until(lambda: "网关已就绪" in request().decode(), 40)
        print("LATE-ROUTE-PASS", flush=True)
    assert data == change("download", 200)
    change("stop")
    request(PATH + "/delete", f"id={node}&confirm=yes", 303)
    assert not ROOT.exists() and not Path("/etc/systemd/system", UNIT).exists()
    assert "一键部署节点" in request().decode()
    change("start", 409)
    print("LIFECYCLE-PASS", flush=True)


if __name__ == "__main__":
    if (
        not __debug__
        or os.environ.get("PERCH_DISPOSABLE_VM") != "1"
        or os.getuid() != 0
        or ROOT.exists()
        or Path("/var/run/docker.sock").exists()
        or (os.getenv("PERCH_VM_PENDING_NETWORK")
            and subprocess.check_output(["systemd-detect-virt"]).strip() != b"qemu")
    ):
        raise SystemExit("Requires a clean disposable VM and Python assertions")
    with tempfile.TemporaryDirectory() as temp:
        center, agent = [Node(Path(temp), n) for n in ("center", "agent")]
        agent.env["PERCH_AGENT_SYSTEM"] = "1"
        center.env["PERCH_FLEET_RELEASES"] = temp
        try:
            center.id = center.cli("--fleet-init")
            center.start()
            until(center.login, 60)
            center.add(agent, "ubuntu")
            exercise(center, agent)
        finally:
            agent.stop()
            center.stop()
