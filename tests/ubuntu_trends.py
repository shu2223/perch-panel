"""Compare one disposable process track with Linux counters on a local Ubuntu test host."""
import argparse
import csv
import http.client
import os
import re
import statistics
import time
import urllib.parse
from pathlib import Path


def counters():
    # Fields 14, 15 and 22. A process name in parentheses can itself contain ')'.
    stat = Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()
    # Guest and guest_nice are already included in user and nice.
    cpus = Path("/proc/stat").read_text().splitlines()
    total = sum(map(int, cpus[0].split()[1:9]))
    cores = sum(bool(re.match(r"cpu\d+\s", row)) for row in cpus)
    return int(stat[11]) + int(stat[12]), total, stat[19], cores


def measure(visit, path):
    # Allow the independent sampler to record a baseline and the initial blank CPU field.
    time.sleep(8)
    before = counters()
    begin = time.time()
    block = bytearray(18 * 1024 * 1024)
    end = time.monotonic() + 33
    while time.monotonic() < end:
        until = time.monotonic() + 0.10
        while time.monotonic() < until:
            pass
        time.sleep(0.20)
    finish = time.time()
    after = counters()
    assert before[2:] == after[2:] and after[1] > before[1] and before[3] > 0
    raw = (after[0] - before[0]) * 100 / (after[1] - before[1])
    overview = visit("/?pause=1&span=1")[0]
    usage = re.search(r"整机平均使用率 · ([0-9.]+)%", overview)
    assert usage and 0 < float(usage[1]) <= 100 and f" · {before[3]} 核" in overview
    rows = csv.DictReader(visit(path + "/csv")[0].splitlines())
    assert rows.fieldnames == ["unix_seconds", "cpu_percent", "memory_bytes"]
    values = [(int(r["unix_seconds"]), r["cpu_percent"], int(r["memory_bytes"])) for r in rows]
    assert values and not values[0][1]
    assert all(a[0] < b[0] for a, b in zip(values, values[1:]))
    # Ignore the transition sample, which includes part of the warm-up interval.
    steady = [(float(cpu), mem) for t, cpu, mem in values if begin + 5 <= t <= finish and cpu]
    assert len(steady) >= 5, "Too few steady-state samples"
    average = statistics.mean(cpu for cpu, _ in steady)
    peak = max(cpu for cpu, _ in steady)
    growth = statistics.median(mem for _, mem in steady) - values[0][2]
    print(f"{os.uname().machine}, {before[3]} cores, {len(steady)} samples, Linux {raw:.2f}%, "
          f"CSV mean {average:.2f}%, peak {peak:.2f}%, RSS delta {growth / 2**20:.2f} MiB")
    # Independent clocks and /proc sampling boundaries introduce some jitter.
    assert raw > 0 and average > 0 and abs(raw - average) <= 6
    assert peak <= min(100, 130 / before[3]), "Single-thread load exceeded expected share"
    assert abs(growth - len(block)) <= 3 * 1024 * 1024


def check(port, token_file):
    origin = f"http://127.0.0.1:{port}"
    cookie = ""

    def visit(path, form=None, allowed=(200,)):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=25)
        try:
            headers = {"Origin": origin, "Cookie": cookie}
            if form is None:
                conn.request("GET", path, headers=headers)
            else:
                headers["Content-Type"] = "application/x-www-form-urlencoded"
                conn.request("POST", path, urllib.parse.urlencode(form), headers)
            response = conn.getresponse()
            body = response.read().decode()
            if response.status not in allowed:
                raise RuntimeError(f"Unexpected status {response.status} for {path}")
            return body, response.headers
        finally:
            conn.close()

    pid = os.getpid()
    proc = f"/system/processes/{pid}"
    name = Path("/proc/self/comm").read_text().rstrip("\n")
    stamp = counters()[2]
    credential = token_file.read_text().strip()
    if not (32 <= len(credential) <= 128 and all("!" <= c <= "~" for c in credential)):
        raise SystemExit("此测试仅适用于密钥模式，拒绝发送账号文件")
    headers = visit("/login", {"token": credential}, (303,))[1]
    cookie = headers["Set-Cookie"].split(";", 1)[0]
    try:
        for _ in range(20):
            if "记录 1 小时趋势" in visit(proc, allowed=(200, 404, 409))[0]:
                break
            time.sleep(1)
        else:
            raise RuntimeError("This test process is missing from the current host sample")
        board = visit("/system/processes/trends")[0]
        if "最近记录" not in board or board.count('href="/system/processes/trends/') >= 8:
            raise RuntimeError("Need a free track on the test panel")
        path = visit(proc + "/track", {"stamp": stamp, "name": name}, (303,))[1]["Location"]
        if not re.fullmatch(r"/system/processes/trends/[a-f0-9]{32}", path):
            raise RuntimeError("No track returned")
        try:
            measure(visit, path)
        finally:
            visit(path + "/stop", {"action": "finish"}, (303,))
    finally:
        visit("/logout", {}, (303,))
    print("PASS: stopped observing the test process and signed out")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--token-file", type=Path, default=Path.home() / ".config/perch-panel/token")
    if not __debug__:
        parser.error("Run without -O to enable checks")
    check(**vars(parser.parse_args()))
