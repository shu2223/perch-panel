"""Read-only regression for two disposable Compose projects on a local Ubuntu host."""
import argparse
import http.client
import json
import re
import subprocess
import tempfile
import urllib.parse
from pathlib import Path

STACK = """name: qa19-stack
services:
  first:
    image: nginx:stable-alpine
    volumes:
      - assets:/mnt/assets:ro
  second:
    image: nginx:stable-alpine
    depends_on:
      - first
    ports:
      - "127.0.0.1:8319:80"
    volumes:
      - state:/mnt/data
volumes:
  assets:
  state:
    name: qa19-stack-existing
networks:
  default:
    internal: true
"""
SERVE = """name: qa19-serve
services:
  public:
    image: nginx:stable-alpine
    ports:
      - "127.0.0.1:8318:80"
    volumes:
      - local:/mnt/serve:ro
volumes:
  local:
"""
NAMES = ["qa19-stack-first-1", "qa19-stack-first-2", "qa19-stack-second-1", "qa19-serve-public-1"]


def docker(*args, source=None):
    # Only inspect the local test daemon. Ignore project files in the caller's directory.
    with tempfile.TemporaryDirectory() as cwd:
        return subprocess.check_output(
            ["docker", "--host", "unix:///var/run/docker.sock", *args],
            cwd=cwd, input=source, text=True, timeout=90,
        )


def snapshot():
    fields = ("Id", "State.Running", "State.Pid", "State.StartedAt", "RestartCount",
              "Mounts", "HostConfig.PortBindings", "NetworkSettings.Ports")
    fmt = "\t".join("{{json ." + field + "}}" for field in fields)
    rows = docker("inspect", "--type", "container", "--format", fmt, *NAMES).splitlines()
    state = [[json.loads(value) for value in row.split("\t")] for row in rows]
    assert len(state) == 4 and all(row[1] and row[2] > 0 for row in state)
    for index, port in ((2, "8319"), (3, "8318")):
        requested = [{"HostIp": "127.0.0.1", "HostPort": port}]
        assert state[index][6]["80/tcp"] == requested
        actual = state[index][7].get("80/tcp")
        if index == 2:
            assert not actual, "This Docker setup published 8319. The missing-port fixture is unavailable."
        else:
            assert actual == requested
    return state


def check(port, token_file):
    before = snapshot()
    yaml = docker("compose", "-f", "-", "config", source=STACK)
    config = docker("compose", "-f", "-", "config", "--format", "json", source=STACK)
    origin = f"http://127.0.0.1:{port}"
    cookie = ""

    def post(path, data, status, mime="application/x-www-form-urlencoded"):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=45)
        try:
            conn.request("POST", path, data, {"Origin": origin, "Cookie": cookie, "Content-Type": mime})
            response = conn.getresponse()
            body = response.read().decode()
            assert response.status == status, (path, response.status)
            return body, response.headers
        finally:
            conn.close()

    def preview(name, source, totals, filename=""):
        boundary = "perch-local-fixture"
        file = f'; filename="{filename}"' if filename else ""
        data = (f'--{boundary}\r\nContent-Disposition: form-data; name="config"{file}\r\n\r\n'
                f'{source}\r\n--{boundary}--\r\n').encode()
        body, _ = post(f"/docker/compose/qa19-{name}/compare", data, 200,
                       f"multipart/form-data; boundary={boundary}")
        assert "只读预览" in body and "fixture-private" not in body and token not in body
        counts = re.findall(r"<b>(\d+)</b><small>", body.split('class="compare-totals"', 1)[1])[:5]
        assert counts == list(totals), (name, counts, totals)
        return body

    token = token_file.read_text().strip()
    if not (32 <= len(token) <= 128 and all("!" <= c <= "~" for c in token)):
        raise SystemExit("此测试仅适用于密钥模式，拒绝发送账号文件")
    _, headers = post("/login", urllib.parse.urlencode({"token": token}), 303)
    cookie = headers["Set-Cookie"].split(";", 1)[0]
    try:
        # Changed, uncertain, host only, proposed only, matched.
        for source, file in [(STACK, ""), (yaml, "fixture-private.yaml"), (config, "fixture-private.json")]:
            body = preview("stack", source, "10002", file)
            assert all(name in body for name in NAMES[:3])
            assert "Docker 当前没有报告发布映射" in body and "127.0.0.1:8319" in body
            assert "qa19-stack_assets" in body and "qa19-stack-existing" in body
        changed = json.loads(config)
        changed["services"]["second"].update(
            image="nginx:new-tag", depends_on={},
            ports=["0.0.0.0:8320:80"], environment={"TEST": "fixture-private"},
        )
        changed["volumes"]["state"] = {"name": "qa19-unknown", "external": True}
        changed["services"]["future"] = {"image": "nginx:stable-alpine"}
        body = preview("stack", json.dumps(changed), "10012")
        assert body.count('class="compose-grid different"') == 4 and "非回环" in body and "外部卷" in body
        del changed["services"]["second"]
        preview("stack", json.dumps(changed), "00112")
        body = preview("serve", SERVE, "00001")
        assert NAMES[3] in body and "127.0.0.1:8318" in body
    finally:
        post("/logout", "", 303)
    assert before == snapshot(), "Fixture state changed during the test"
    print("PASS Compose comparison, both replicas, one missing port, four changed fields, unchanged containers")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", choices=("stack", "serve"), help="Only print the sample document")
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--token-file", type=Path, default=Path.home() / ".config/perch-panel/token")
    args = parser.parse_args()
    if args.fixture:
        print(STACK if args.fixture == "stack" else SERVE, end="")
    else:
        check(args.port, args.token_file)
