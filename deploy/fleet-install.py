#!/usr/bin/env python3
"""Per-user Ubuntu installation. Run from a trusted, unpacked release."""

import argparse
import getpass
import http.client
import json
import socket
import time
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys


def main():
    p = argparse.ArgumentParser(description="安装 Perch 管理中心或 Agent，默认只读，不更改防火墙")
    p.add_argument("role", choices=["center", "agent"])
    p.add_argument("--level", choices=["read", "standard", "full"], default="read")
    p.add_argument("--address", help="向其他 Agent 提供的主机名或 IP 及端口")
    p.add_argument("--bind", help="本机 Agent 接入监听 IP 及端口")
    p.add_argument("--port", type=int, default=8787, help="管理网页的本机端口")
    p.add_argument("--binary", type=Path, default=Path(__file__).resolve().with_name("perch-panel"))
    p.add_argument("--candidate", action="store_true", help="本机有资格接管中心，单独生成恢复凭据")
    p.add_argument("--check", action="store_true", help="检查账户、已有安装和端口后退出")
    a = p.parse_args()
    if sys.platform != "linux" or os.getuid() == 0:
        p.error("请以独立的 Linux 普通用户运行")
    if not 1 <= a.port <= 65535:
        p.error("无效端口")
    if a.role == "center" or a.candidate or a.bind or a.address:
        for name in [a.address, a.bind]:
            if (
                not name
                or not re.fullmatch(r"[A-Za-z0-9.\[\]:_-]+:[0-9]{1,5}", name)
                or not 1 <= int(name.rsplit(":", 1)[1]) <= 65535
            ):
                p.error("中心及候选节点须同时指定 --address 和 --bind，IPv6 使用方括号")
    if a.candidate and a.level != "full":
        p.error("候选中心需在目标机明确选择 --level full")
    os.umask(0o077)
    root = Path.home() / ".local/share/perch-fleet"
    service = Path.home() / ".config/systemd/user/perch-fleet.service"
    if a.candidate and not sys.stdout.isatty():
        p.error("候选中心需要私密交互终端")
    if os.path.lexists(service.parent / "perch-panel.service") or os.path.lexists(Path.home() / ".config/perch-panel"):
        p.error("检测到原单机安装或配置，请先核对迁移和备份，未修改原服务")
    if not a.binary.is_file() or os.path.lexists(root) or os.path.lexists(service):
        p.error("请核对程序路径。安装目录或服务已存在时不会覆盖")
    subprocess.run(
        ["systemctl", "--user", "show-environment"], check=True, stdout=subprocess.DEVNULL
    )
    if a.role == "center":
        address, port = a.bind.rsplit(":", 1)
        try:
            with socket.create_server(("127.0.0.1", a.port)), socket.create_server(
                (address.strip("[]"), int(port)), family=socket.AF_INET6 if ":" in address else socket.AF_INET
            ):
                pass
        except OSError as exc:
            p.error(f"本机网页或接入地址不可用，请核对本机 IP 和端口占用。{exc}")
    if a.check:
        print("安装前检查通过，未写入配置")
        return
    ticket = (
        getpass.getpass("粘贴中心签发的单次邀请 JSON（输入隐藏） ") if a.role == "agent" else ""
    )
    if a.role == "agent":
        try:
            invitation = json.loads(ticket)
            if not isinstance(invitation, dict) or not isinstance(invitation["code"], str) or len(invitation["code"]) != 64:
                raise ValueError
            leader = invitation["leader"]
            if not all(isinstance(leader[k], str) and leader[k].isprintable() for k in ("id", "address", "cert")):
                raise ValueError
            if not isinstance(invitation["epoch"], int):
                raise ValueError
        except (ValueError, TypeError, KeyError, IndexError):
            p.error("邀请格式错误，未创建服务。请复制完整的邀请 JSON")
        print("请独立核对管理中心地址和公钥", leader["address"], leader["id"])
    print(f"角色 {a.role}，本机授权上限 {a.level}，数据保存在 {root}")
    if a.role == "center" or a.candidate:
        print("群集授权上限不限制中心网页管理员已有的本机管理权限。请妥善保管登录密钥。")
    if a.bind:
        print(f"中心激活时将监听 {a.bind}，接入地址 {a.address}。请核实访问范围。")
    if a.level != "read":
        print("已授权的操作可改动文件、部署应用和控制服务。请先核对账户、Docker 和目录权限。")
    if input("确认安装并启动用户服务，输入 INSTALL ").strip() != "INSTALL":
        return
    root.mkdir(mode=0o700, parents=True)
    binary = root / "perch-panel"
    shutil.copyfile(a.binary, binary)
    binary.chmod(0o700)
    token = root / "login"
    token.write_text(secrets.token_hex(32), encoding="ascii")
    cfg = {"PERCH_FLEET_LEVEL": a.level}
    if a.address:
        cfg.update(PERCH_FLEET_ADDR=a.address, PERCH_FLEET_BIND=a.bind)
    (root / "settings").write_text("".join(f"{k}={v}\n" for k, v in cfg.items()), encoding="utf8")
    env = {k: v for k, v in os.environ.items() if not k.startswith("PERCH_")}
    env.update(cfg, PERCH_FLEET_DIR=str(root), PERCH_TOKEN_FILE=str(token))
    cmd = "--fleet-init" if a.role == "center" else "--fleet-join"
    node = subprocess.check_output([binary, cmd], env=env, input=ticket, text=True).strip()
    print("节点公钥", node)
    if a.candidate:
        print("仅显示一次，请独立离线保管恢复凭据")
        subprocess.run([binary, "--fleet-arm"], env=env, check=True)
    service.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with service.open("x", encoding="utf8") as unit:
        unit.write(f"""[Unit]
Description=Perch fleet node
After=network.target

[Service]
Environment=PERCH_FLEET_DIR=%h/.local/share/perch-fleet
Environment=PERCH_TOKEN_FILE=%h/.local/share/perch-fleet/login
EnvironmentFile=%h/.local/share/perch-fleet/settings
ExecStart=%h/.local/share/perch-fleet/perch-panel --fleet-supervise --port {a.port}
Restart=on-failure
RestartSec=5
UMask=0077
NoNewPrivileges=yes

[Install]
WantedBy=default.target
""")
    subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
    subprocess.run(["systemctl", "--user", "enable", "--now", service.name], check=True)
    for _ in range(30):
        time.sleep(0.5)
        if subprocess.run(["systemctl", "--user", "is-active", "--quiet", service.name]).returncode:
            continue
        if a.role == "agent":
            break
        conn = http.client.HTTPConnection("127.0.0.1", a.port, timeout=2)
        try:
            conn.request("GET", "/login")
            r = conn.getresponse()
            if r.status == 200 and b'name="token"' in r.read():
                break
        except (OSError, http.client.HTTPException):
            pass
        finally:
            conn.close()
    else:
        raise SystemExit("未确认服务启动，已保留数据。请检查 journalctl --user -u perch-fleet -n 30")
    linger = subprocess.run(["loginctl", "show-user", str(os.getuid()), "-p", "Linger", "--value"],
                            capture_output=True, text=True)
    if linger.stdout.strip() != "yes":
        print("未确认用户常驻。退出 SSH 后服务可能停止，需由管理员核对并按需开启 linger。")
    if a.role == "agent":
        print("Agent 服务已启动，连接尚待核实。请在中心核对以上公钥并批准，复查在线状态。")
    else:
        print(f"管理中心登录页检查通过。请在个人电脑新开终端，将 USER@HOST 换成 SSH 登录目标。")
        print(f"ssh -o ExitOnForwardFailure=yes -N -L 127.0.0.1:{a.port}:127.0.0.1:{a.port} USER@HOST")
        print("若转发报错或 SSH 退出，请勿输入密钥。")
        print(f"浏览器打开 http://127.0.0.1:{a.port} ，仅在服务器私密终端查看登录密钥")
        print("cat ~/.local/share/perch-fleet/login")


if __name__ == "__main__":
    main()
