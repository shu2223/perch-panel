#!/usr/bin/env python3
"""Per-user Ubuntu installation. Run from a trusted, unpacked release."""

import argparse
import getpass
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
    if not a.binary.is_file() or root.exists() or service.exists() or service.is_symlink():
        p.error("请核对程序路径。安装目录或服务已存在时不会覆盖")
    subprocess.run(
        ["systemctl", "--user", "show-environment"], check=True, stdout=subprocess.DEVNULL
    )
    ticket = (
        getpass.getpass("粘贴中心签发的单次邀请 JSON（输入隐藏） ") if a.role == "agent" else ""
    )
    print(f"角色 {a.role}，本机授权上限 {a.level}，数据保存在 {root}")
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
        if not sys.stdout.isatty():
            raise SystemExit("请在私密终端中单独启用恢复凭据")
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
    print("已提交启动请求。请用 systemctl --user status perch-fleet 复查服务，并核对用户常驻状态。")
    if a.role == "agent":
        print("在中心核对上方公钥并确认，等节点显示在线。")
    else:
        print("中心登录凭据文件", token)


if __name__ == "__main__":
    main()
