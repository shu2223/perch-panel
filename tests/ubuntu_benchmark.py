"""Read-only local measurements for a running Perch user service, using the standard library.

No service or container is changed. Set up each workload separately and allow a
fresh process to warm up for an equal duration before comparing measurements.
"""
import argparse
import gzip
import http.client
import json
import os
from pathlib import Path
import platform
import re
import statistics
import subprocess
import time
import urllib.parse


def service_pid():
    value = subprocess.check_output(
        ["/usr/bin/systemctl", "--user", "show", "-p", "MainPID", "--value", "perch-panel.service"],
        text=True, timeout=15,
    )
    pid = int(value.strip())
    if pid < 2 or Path(f"/proc/{pid}").stat().st_uid != os.geteuid():
        raise RuntimeError("Expected the current user's running Perch service")
    return pid


def usage(pid):
    stats = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    ticks = sum(int(stats[i - 3]) for i in (14, 15))
    return (time.monotonic(), ticks / os.sysconf("SC_CLK_TCK"),
            int(stats[24 - 3]) * os.sysconf("SC_PAGE_SIZE"), int(stats[22 - 3]))


def report(port, token_file, expected, idle, samples):
    pid = service_pid()
    start = usage(pid)
    origin = f"http://127.0.0.1:{port}"
    cookie = ""

    def visit(url, values=None):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
        request_headers = {"Origin": origin, "Cookie": cookie, "Accept-Encoding": "gzip"}
        try:
            since = time.perf_counter()
            if values is None:
                conn.request("GET", url, headers=request_headers)
            else:
                request_headers["Content-Type"] = "application/x-www-form-urlencoded"
                conn.request("POST", url, urllib.parse.urlencode(values), request_headers)
            response = conn.getresponse()
            payload = response.read()
            elapsed = time.perf_counter() - since
            if response.status != (200 if values is None else 303):
                raise RuntimeError(f"Unexpected response on {url}, HTTP {response.status}")
            encoding = response.getheader("Content-Encoding")
            html = gzip.decompress(payload) if encoding == "gzip" else payload
            return html.decode(), len(payload), round(elapsed * 1000, 1), response.headers
        finally:
            conn.close()

    key = token_file.read_text().strip()
    if not (32 <= len(key) <= 128 and all("!" <= c <= "~" for c in key)):
        raise SystemExit("此测试仅适用于密钥模式，拒绝发送账号文件")
    headers = visit("/login", {"token": key})[3]
    cookie = headers["Set-Cookie"].split(";", 1)[0]

    def home():
        html, size, ms, headers = visit("/")
        counts = re.search(r"容器 (\d+)/(\d+) 运行中", html)
        if expected == "off":
            if counts or "容器状态未知" in html:
                raise RuntimeError("Docker unexpectedly connected")
        elif not counts or counts[1] != expected:
            raise RuntimeError("Unexpected running count or sampling unavailable")
        if "最近采样" not in html or "演示模式" in html or "采样中断" in html:
            raise RuntimeError("Real host sampling required")
        if headers.get("Content-Encoding") != "gzip":
            raise RuntimeError("Expected a gzip response")
        return ms, size

    try:
        if (expected == "off") != ("Docker 未连接" in visit("/docker")[0]):
            raise RuntimeError("Unexpected Docker access")
        first, first_size = home()
        before = usage(pid)
        time.sleep(idle)
        after = usage(pid)
        readings = [home() for _ in range(samples)]
        end = usage(pid)
        if service_pid() != pid or start[3] != end[3]:
            raise RuntimeError("Process restarted during measurement")
    finally:
        visit("/logout", {})
    return {
        "arch": platform.machine(), "docker_running": expected, "window_s": round(after[0] - before[0], 1),
        "idle_cpu_pct_one_core": round(100 * (after[1] - before[1]) / (after[0] - before[0]), 2),
        "rss_before_kib": before[2] // 1024, "rss_after_kib": after[2] // 1024,
        "rss_after_reads_kib": end[2] // 1024, "first_html_ms": first, "first_gzip_bytes": first_size,
        "reads": samples, "median_html_ms": statistics.median(r[0] for r in readings),
        "median_gzip_bytes": statistics.median(r[1] for r in readings),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--token-file", type=Path, default=Path.home() / ".config/perch-panel/token")
    parser.add_argument("--expected", required=True, help="Expected running container count, or off")
    parser.add_argument("--idle", type=int, default=60, help="Seconds without page requests")
    parser.add_argument("--samples", type=int, default=9)
    args = parser.parse_args()
    if not 1 <= args.port <= 65535 or args.idle < 15 or not 3 <= args.samples <= 50:
        parser.error("Check port, idle period (at least 15 s) and samples (3 to 50)")
    if args.expected != "off" and not args.expected.isdecimal():
        parser.error("--expected must be off or a container count")
    print(json.dumps(report(**vars(args)), ensure_ascii=False))
