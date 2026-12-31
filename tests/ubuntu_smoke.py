"""Check a local, authenticated Perch instance. No changes to services or containers."""
import argparse
import http.client
import platform
import re
import time
import urllib.parse
from pathlib import Path


def check_container_process(visit, pid):
    """Use a stable PID among the first 100 direct members of a Docker cgroup."""
    assert pid > 1
    root = Path("/proc") / str(pid)
    group = (root / "cgroup").read_text()
    match = re.search(r"^0::/(?:system\.slice/docker-([0-9a-f]{64})\.scope|docker/([0-9a-f]{64}))$", group, re.M)
    assert match, "Expected a process in a standard Docker cgroup v2 path"
    container = match.group(1) or match.group(2)
    stat = (root / "stat").read_text().rsplit(")", 1)[1].split()
    stamp = int(stat[19])
    members = f"/docker/c/{container}?tab=processes"
    process = f"/system/processes/{pid}?container={container}&stamp={stamp}"
    content = visit(members)[0]
    assert process.replace("&", "&amp;") in content, "PID missing, check the sample age and cgroup permissions"
    for attempt in range(3):
        detail = visit(process)[0]
        if "暂时无法核对容器" not in detail:
            break
        # A slow Docker lookup must hide unverified links. Retry only this explicit state,
        # with the original PID, start time and container ID pinned in the same request.
        assert members not in detail and f"/docker/c/{container}?tab=logs" not in detail
        if attempt < 2:
            print("Docker identity check not ready, rechecking the original process")
            time.sleep(3)
    assert "所属容器" in detail and members in detail and f"/docker/c/{container}?tab=logs" in detail
    visit(process.replace(f"stamp={stamp}", f"stamp={stamp + 1}"), status=409)
    assert (root / "cgroup").read_text() == group


def check(port, token_file, docker, version, container_pid=None):
    origin = f"http://127.0.0.1:{port}"
    cookie = ""

    def visit(path, form=None, status=200, source=origin):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=25)
        try:
            headers = {"Origin": source, "Cookie": cookie}
            if form is None:
                conn.request("GET", path, headers=headers)
            else:
                headers["Content-Type"] = "application/x-www-form-urlencoded"
                conn.request("POST", path, urllib.parse.urlencode(form), headers)
            response = conn.getresponse()
            body = response.read().decode()
            assert response.status == status, (path, response.status)
            return body, response.headers
        finally:
            conn.close()

    assert visit("/", status=303)[1]["Location"] == "/login"
    assert "登录服务器" in visit("/login")[0]
    token = token_file.read_text().strip()
    if not (32 <= len(token) <= 128 and all("!" <= c <= "~" for c in token)):
        raise SystemExit("此测试仅适用于密钥模式，拒绝发送账号文件")
    headers = visit("/login", {"token": token}, 303)[1]
    cookie = headers["Set-Cookie"].split(";", 1)[0]
    assert "HttpOnly" in headers["Set-Cookie"] and "SameSite=Strict" in headers["Set-Cookie"]
    try:
        visit("/theme", {}, 403, "https://example.invalid")
        info = visit("/system")[0]
        assert platform.machine() in info and platform.release() in info
        assert platform.node() in info and token not in info and "模拟主机" not in info
        if version:
            assert version in info
        directory = visit("/search")[0]
        assert token not in directory
        if "常用搜索" in directory and "常用入口" not in directory:
            assert "服务器设置" in directory and "接管检查" in directory
            assert '/system/maintenance' in visit("/search?q=" + urllib.parse.quote("检查更新"))[0]
        else:
            assert "常用入口" in directory
        if "运行与排查" in directory:
            assert all(title in directory for title in ("主机与面板", "存储与维护", "网站与应用"))
            assert directory.count('class="item"') == (21 if 'href="/k8s"' in directory else 20)
            assert '/system/maintenance' in visit("/search?q=" + urllib.parse.quote("检查更新"))[0]
        status = ""
        if 'href="/system/checks"' in directory:
            status = visit("/system/checks")[0]
            assert "接管检查" in status and token not in status
            assert status.count('class="check-label ') == (14 if 'href="/k8s"' in directory else 13)
            assert all(s in status for s in ("主机状态", "访问与授权", "数据恢复", "面板与应用"))
            assert "本机回环入口" in status and "pf1-" not in status
        files = visit("/files")[0]
        assert "文件管理" in files and token not in files
        for endpoint, expected in [("/system/network", "分时流量"), ("/system/panel", "面板管理"), ("/sites", "网站管理"),
                                   ("/system/access", "当前会话"), ("/system/logs?source=panel", "查询并下载"),
                                   ("/system/processes", "进程列表"), ("/system/maintenance", "本机软件包索引"),
                                   ("/backups", "备份恢复"), ("/docker/backups", "应用卷备份"), ("/notifications", "消息通知")]:
            content = visit(endpoint)[0]
            assert expected in content and token not in content
            if endpoint == "/system/processes" and 'href="/system/processes/trends"' in content:
                trends = visit("/system/processes/trends")[0]
                assert "最近记录" in trends and token not in trends
                visit("/system/processes/trends/invalid/csv", status=404)
            if endpoint == "/system/panel" and 'id="autostart"' in content:
                startup = content.split('id="autostart"', 1)[1].split("</section>", 1)[0]
                assert "面板常驻与开机自启" in startup and "SSH 转发" in startup
                assert 'method="post"' not in startup and "FragmentPath" not in startup
                if "用户常驻 · linger" in startup:
                    assert 'href="/system/panel#autostart"' in status
        first = visit("/?pause=1")[0]
        time.sleep(5)
        last = visit("/?pause=1")[0]
        # The host sampler and Docker poller have independent clocks.
        assert "采样中断，当前显示" not in last and "数据过期" not in last and "演示模式" not in last
        assert "最近采样" in last and first != last
        assert "系统盘" in last and "内存" in last and "CPU" in last
        if docker:
            # User services can start before the system Docker daemon at boot.
            deadline = time.monotonic() + 60
            while True:
                containers = visit("/docker")[0]
                if docker == "off" and "Docker 未连接" in containers:
                    break
                if docker == "on" and "Docker Engine" in containers:
                    overview = visit("/?pause=1&span=1")[0]
                    if "运行中" in overview and "容器状态未知" not in overview and "Docker 采样中断" not in overview:
                        break
                if docker == "off" or time.monotonic() >= deadline:
                    raise AssertionError(f"Docker did not reach expected state {docker}")
                time.sleep(3)
            if 'href="/docker/resources"' in visit("/system/storage")[0]:
                audit = visit("/docker/resources")[0]
                assert "Docker 资源引用" in audit and token not in audit
                if docker == "off":
                    assert "清单不可用" in audit and 'class="ref-row"' not in audit
                else:
                    assert "镜像、数据卷与网络" in audit and "清单不可用" not in audit
                    visit("/docker/resources?usage=bad", status=400)
                    visit("/docker/resources", {}, 405)
        if container_pid is not None:
            check_container_process(visit, container_pid)
    finally:
        visit("/logout", {}, 303)
    assert visit("/system", status=303)[1]["Location"] == "/login"
    print("PASS", platform.machine(), platform.release(), "Docker:", docker or "not checked")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--token-file", type=Path, default=Path.home() / ".config/perch-panel/token")
    parser.add_argument("--docker", choices=("on", "off"))
    parser.add_argument("--version")
    parser.add_argument("--container-pid", type=int, help="Verify a stable Docker process by its host PID")
    args = parser.parse_args()
    check(**vars(args))
