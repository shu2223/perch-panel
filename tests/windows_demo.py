"""Smoke-test a locally built, trusted x64 Windows demo package with the Python standard library."""
from __future__ import annotations

import argparse
import contextlib
import hashlib
import html
import http.client
import os
from pathlib import Path
from queue import Queue
import re
import subprocess
import sys
import tempfile
import threading
import time


def verify(folder: Path) -> Path:
    names = {"Perch-Demo.exe", "使用说明.md", "LICENSE", "THIRD-PARTY-NOTICES.txt"}
    assert {p.name for p in folder.iterdir()} == names | {"SHA256SUMS"}
    lines = (folder / "SHA256SUMS").read_text("utf-8").splitlines()
    assert len(lines) == len(names)
    for row in lines:
        checksum, name = row.split("  ", 1)
        names.remove(name)
        assert hashlib.sha256((folder / name).read_bytes()).hexdigest() == checksum
    exe = (folder / "Perch-Demo.exe").resolve(strict=True)
    version = subprocess.check_output([exe, "--version"], timeout=8).decode().strip()
    assert re.fullmatch(r"perch-panel \d+\.\d+\.\d+", version)
    assert version.split()[1] in (folder / "使用说明.md").read_text("utf-8").splitlines()[0]
    assert b"--no-browser" in subprocess.check_output([exe, "--help"], timeout=8)
    return exe


@contextlib.contextmanager
def preview(exe: Path, *args):
    with tempfile.TemporaryDirectory(prefix="Perch-demo-") as temp:
        child = dict(os.environ, PERCH_ORIGIN="https://demo.invalid",
                     PERCH_TOKEN_FILE=str(Path(temp) / "no-token"),
                     PERCH_NOTIFY_FILE=str(Path(temp) / "no-webhook"),
                     PERCH_FILES_ROOT=temp, PERCH_BACKUP_ROOT=temp)
        with subprocess.Popen([exe, "--no-browser", *args], cwd=temp, env=child, stdout=subprocess.PIPE,
                              creationflags=subprocess.CREATE_NO_WINDOW) as server:
            try:
                ready = Queue()
                thread = threading.Thread(target=lambda: ready.put(server.stdout.readline()), daemon=True)
                thread.start()
                line = ready.get(timeout=10).decode("utf-8").strip()
                match = re.fullmatch(r"Perch · http://127\.0\.0\.1:(\d{1,5})", line)
                assert match and server.poll() is None
                yield int(match[1])
            finally:
                if server.poll() is None:
                    server.terminate()
                    server.wait(timeout=5)
        assert not list(Path(temp).iterdir()), "Unexpected files in demo workspace"


def visit(port, endpoint, method="GET", data=None, **headers):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        client.request(method, endpoint, body=data, headers=headers)
        response = client.getresponse()
        return response.status, response.read().decode("utf-8")
    finally:
        client.close()


def check_compose(port):
    path = "/docker/compose/blog/compare"
    assert "预览文件差异" in visit(port, path)[1]
    before = visit(port, "/docker/compose/blog")[1]
    config = """
name: blog
services:
  web:
    image: wordpress:6-apache
    volumes: ["site:/var/www/html"]
    ports: ["127.0.0.1:8090:80"]
    depends_on: [db]
    environment: {TEST_ONLY: hidden-example}
  db:
    image: mariadb:11.4
    volumes: ["db:/var/lib/mysql"]
volumes:
  db:
  site:
"""
    payload = ('--part\r\nContent-Disposition: form-data; name="config"; filename="hidden-name.yaml"\r\n'
               'Content-Type: application/yaml\r\n\r\n' + config + '\r\n--part--\r\n').encode()
    headers = {"Content-Type": "multipart/form-data; boundary=part"}
    assert visit(port, path, "POST", payload, Origin="null", **headers)[0] == 403
    status, result = visit(port, path, "POST", payload, Origin=f"http://127.0.0.1:{port}", **headers)
    assert status == 200 and "只读预览" in result
    assert "127.0.0.1:8088" in result and "127.0.0.1:8090" in result
    assert "hidden-name" not in result and "hidden-example" not in result
    assert result.count('class="compose-grid different"') == 1
    assert "核对 8090/tcp 监听" in result
    assert visit(port, "/docker/compose/blog")[1] == before


def check_trends(first, second):
    root = "/system/processes/trends"
    detail = "/system/processes/1892"
    headers = {"Origin": f"http://127.0.0.1:{first}", "Content-Type": "application/x-www-form-urlencoded"}
    status, page = visit(first, detail)
    assert status == 200 and "记录 1 小时趋势" in page
    assert visit(first, detail + "/track", "POST", "stamp=1&name=apache2", **headers)[0] == 303
    link = re.search(r'href="(/system/processes/trends/[a-f0-9]{32})"', visit(first, root)[1])
    assert link and "还没有记录" in visit(second, root)[1]
    data = link[1] + "/csv"
    assert visit(second, data)[0] == 404
    for _ in range(40):
        status, content = visit(first, data)
        if status == 200 and len(content.splitlines()) >= 3:
            break
        time.sleep(0.25)
    else:
        raise AssertionError("No process samples")
    assert content.startswith("unix_seconds,cpu_percent,memory_bytes\r\n")
    assert ",," in content.splitlines()[1] and "apache2" not in content
    assert visit(first, link[1] + "/stop", "POST", "action=finish", **headers)[0] == 303
    assert "已手动停止记录" in visit(first, link[1])[1]
    assert "记录 1 小时趋势" in visit(first, detail)[1]
    return data


def check(folder):
    if sys.platform != "win32" or not __debug__:
        raise RuntimeError("Run on Windows without Python -O.")
    exe = verify(folder)
    for args in [["--generate-token"], ["--install"], ["--port", "0"], ["--port", "65536"]]:
        result = subprocess.run([exe, *args], capture_output=True, timeout=10)
        assert result.returncode != 0 and not result.stdout
    with preview(exe) as first, preview(exe) as second:
        assert first != second
        for port in (first, second):
            status, body = visit(port, "/?pause=1")
            assert status == 200 and "演示模式" in body and "demo-web.service" in body
            assert visit(port, "/", Host="demo.invalid")[0] == 403
            assert visit(port, "/theme", "POST", Origin="https://demo.invalid")[0] == 403
            assert visit(port, "/theme", "POST", Origin=f"http://127.0.0.1:{port}")[0] == 303
            for path, label in [("/sites/certificates", "blog.localhost"), ("/files", "website"),
                                ("/docker", "Docker"), ("/backups", "工作目录备份")]:
                status, body = visit(port, path)
                assert status == 200 and label in body, path
        if "多机演示" in visit(first, "/")[1]:
            assert "群集概览" in visit(first, "/fleet")[1]
            assert "Agent 离线" in visit(first, "/fleet/offline")[1]
            assert 'href="/nodes/jp/docker"' in visit(first, "/nodes/jp/")[1]
            assert visit(first, "/scenario/multi", "POST", Origin="null")[0] == 403
        if 'href="/system/checks"' in visit(first, "/search")[1]:
            status, checks = visit(first, "/system/checks")
            assert status == 200 and checks.count('class="check-label ') == 14
            assert "K8s 接入配置" in checks
            status, studio = visit(first, "/k8s?attention=true")
            assert status == 200 and "CrashLoopBackOff" in studio and "nginx:stable-alpine" not in studio
            prior = re.search(r'href="(/k8s/default/pods/[^"]+/logs/worker\?previous=true&amp;cluster=perch-demo)"', studio)
            assert prior and "previous worker exited" in visit(first, html.unescape(prior[1]))[1]
            assert "nginx:alpine" in visit(first, "/k8s?cluster=perch-lab")[1]
            assert "暂停调度" in visit(first, "/k8s/default/resources?cluster=perch-demo")[1]
            assert "验证并预览" in visit(first, "/k8s/default/yaml?cluster=perch-demo")[1]
            assert "检测到失败的系统服务" in checks
        if 'href="/system/panel#autostart"' in visit(first, "/system/maintenance")[1]:
            assert "面板常驻与开机自启" in visit(first, "/system/panel")[1]
        if 'href="/docker/resources"' in visit(first, "/docker")[1]:
            unlinked = visit(first, "/docker/resources?usage=unlinked")[1]
            assert "archive_old" in unlinked and "redis_data" not in unlinked
        if 'href="/docker/compose/blog/compare"' in visit(first, "/docker/compose/blog")[1]:
            check_compose(first)
        trend = None
        if 'href="/system/processes/trends"' in visit(first, "/system/processes")[1]:
            trend = check_trends(first, second)
        restart = "/system/services/system/demo-web.service/restart"
        stamp = re.search(r'name="stamp" value="(\d+)"', visit(first, restart)[1])
        assert stamp
        status, _ = visit(first, restart, "POST", "confirm=yes&stamp=" + stamp[1],
                          Origin=f"http://127.0.0.1:{first}",
                          **{"Content-Type": "application/x-www-form-urlencoded"})
        assert status == 303 and "HTTP 200" in visit(first, restart.removesuffix("/restart"))[1], status
        assert "demo-web.service" not in visit(first, "/?pause=1")[1]
        assert "demo-web.service" in visit(second, "/?pause=1")[1]
    with preview(exe, "--port", str(first)) as restarted:
        assert first == restarted and "demo-web.service" in visit(first, "/?pause=1")[1]
        if trend:
            assert visit(restarted, trend)[0] == 404
    print("PASS Windows demo package, isolated previews, access restrictions, restart reset")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    check(parser.parse_args().folder)
