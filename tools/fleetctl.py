#!/usr/bin/env python3
"""Local client for an authenticated Perch center. Does not store login sessions."""

import argparse
import getpass
import http.client
import json
import re
from pathlib import Path
import sys


def main():
    p = argparse.ArgumentParser(description="通过本机或 SSH 转发端口操作 Perch 管理中心")
    p.add_argument("--port", type=int, default=8787)
    credentials = p.add_mutually_exclusive_group()
    credentials.add_argument("--username", help="面板管理员用户名，运行时隐藏输入密码")
    credentials.add_argument("--token-file", type=Path, help="本机登录密钥文件。省略时隐藏输入")
    commands = p.add_subparsers(dest="action", required=True)
    for name in ("list", "receipts", "storage", "audit", "json"):
        commands.add_parser(name)
    invite = commands.add_parser("invite")
    invite.add_argument("name")
    invite.add_argument("--level", choices=("read", "standard", "full"), default="read")
    approve = commands.add_parser("approve")
    approve.add_argument("id", help="与目标机输出核对后的完整节点公钥")
    a = p.parse_args()
    if a.action == "json":
        request = json.load(sys.stdin)
    else:
        request = {"op": a.action}
        if a.action == "invite":
            request.update(name=a.name, level=a.level)
        if a.action == "approve":
            request["id"] = a.id
    from urllib.parse import urlencode

    import warnings
    warnings.simplefilter("error", getpass.GetPassWarning)
    if a.username:
        login = dict(username=a.username, password=getpass.getpass("管理中心密码 "))
    else:
        token = (a.token_file.read_text(encoding="utf8").strip()
                 if a.token_file else getpass.getpass("管理中心登录密钥 "))
        if not re.fullmatch(r"[!-~]{32,128}", token):
            raise SystemExit("密钥格式无效。已设置账号时请用 --username，不要提交登录文件。")
        login = dict(token=token)
    origin = f"http://127.0.0.1:{a.port}"

    def post(path, body, cookie="", kind="application/x-www-form-urlencoded"):
        c = http.client.HTTPConnection("127.0.0.1", a.port, timeout=300)
        try:
            c.request(
                "POST", path, body, {"Content-Type": kind, "Origin": origin, "Cookie": cookie}
            )
            r = c.getresponse()
            return r.status, r.getheader("Set-Cookie", "").split(";")[0], r.read()
        finally:
            c.close()

    code, cookie, _ = post("/login", urlencode(login))
    if code != 303 or not cookie.startswith("perch="):
        raise SystemExit(f"登录未完成，HTTP {code}。请检查管理中心端口、登录凭据和访问来源。")
    try:
        code, _, raw = post("/api/fleet", json.dumps(request), cookie, "application/json")
        if code != 200:
            raise SystemExit(f"请求未完成，HTTP {code}，{raw[:500].decode(errors='replace')}")
        print(
            json.dumps(
                json.loads(raw),
                ensure_ascii=False,
                indent=None if request.get("op") == "invite" else 2,
            )
        )
    finally:
        try:
            post("/logout", "", cookie)
        except (OSError, http.client.HTTPException):
            pass


if __name__ == "__main__":
    try:
        main()
    except (OSError, http.client.HTTPException) as exc:
        raise SystemExit(f"通信未完成，先复查原操作结果，不要直接重试。{exc}") from exc
