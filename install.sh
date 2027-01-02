#!/usr/bin/env bash
# Run only once the whole function has arrived, including when piped from curl.
perch_install() {
    set -euo pipefail
    case "${1:-center}" in
        -h|--help) echo 'install.sh [center|agent] [--check] [--offline DIR]'; return ;;
        center|agent|--check|--offline) ;;
        *) echo '请选择 center 或 agent。安装帮助：install.sh --help' >&2; return 2 ;;
    esac
    command -v python3 >/dev/null || { echo '需要 Python 3，请先安装 python3。' >&2; return 1; }
    python3 -I - "$@" <<'PY'
import argparse
import hashlib
import ipaddress
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

VERSION = "0.26.0"
BASE = "https://github.com/shu2223/perch-panel/releases/download/v" + VERSION + "/"
parser = argparse.ArgumentParser(description="Perch Ubuntu 安装向导")
parser.add_argument("role", nargs="?", choices=["center", "agent"], default="center")
parser.add_argument("--check", action="store_true", help="仅校验安装包和运行环境")
parser.add_argument("--offline", type=Path, help="已下载压缩包和 SHA256SUMS 的目录")
args = parser.parse_args()


def require(ok, reason):
    if not ok:
        raise SystemExit(reason)


def fetch(name, target, limit):
    source = (args.offline / name).open("rb") if args.offline else urllib.request.urlopen(BASE + name, timeout=60)
    with source, target.open("xb") as out:
        if not args.offline:
            require(source.geturl().startswith("https://"), "下载连接必须使用 HTTPS")
        while True:
            data = source.read(1024 * 128)
            if not data:
                break
            limit -= len(data)
            require(limit >= 0, "下载文件异常，已停止")
            out.write(data)


def unpack(folder, arch):
    stem = f"perch-panel-{VERSION}-linux-{arch}"
    filename = stem + ".tar.gz"
    sums, archive = folder / "SHA256SUMS", folder / filename
    fetch("SHA256SUMS", sums, 65536)
    fetch(filename, archive, 128 * 1024 * 1024)
    matches = [line.split()[0] for line in sums.read_text().splitlines()
               if len(line.split()) == 2 and line.split()[1] == filename]
    with archive.open("rb") as f:
        digest = hashlib.sha256()
        for chunk in iter(lambda: f.read(131072), b""):
            digest.update(chunk)
    require(matches == [digest.hexdigest()], "SHA-256 校验失败，未执行包内程序。请重新下载同一版本的包和清单。")
    with tarfile.open(archive, "r:gz") as package:
        files = ["perch-panel", "fleet-install.py"]
        if args.role == "agent":
            files.extend(["agent-access.py", "docker-read.py"])
        for name in files:
            member = package.getmember(stem + "/" + name)
            require(member.isfile() and 0 < member.size <= 128 * 1024 * 1024, "包内容无效")
            with package.extractfile(member) as source, (folder / name).open("xb") as out:
                shutil.copyfileobj(source, out)
    binary = folder / "perch-panel"
    binary.chmod(0o700)
    version = subprocess.check_output([binary, "--version"], text=True).strip()
    require(version == "perch-panel " + VERSION, "程序版本不匹配")
    print(f"Perch {VERSION} · {arch} · SHA-256 校验通过")


def run():
    os.umask(0o077)
    require(sys.platform == "linux" and 'ID=ubuntu' in Path("/etc/os-release").read_text().splitlines(),
            "本安装向导仅适用于 Ubuntu 服务器。请通过 SSH 登录服务器后运行。")
    require(os.getuid() != 0, "请用普通用户直接 SSH 登录，不要用 root 或 sudo 执行。")
    arch = platform.machine()
    require(arch in ("aarch64", "x86_64"), "暂不支持该处理器架构")
    require(shutil.which("systemctl") and shutil.which("loginctl"), "需要 systemd 用户会话。")
    home = Path.home()
    for rel in (".local/share/perch-fleet", ".config/systemd/user/perch-fleet.service",
                ".config/perch-panel", ".config/systemd/user/perch-panel.service"):
        require(not os.path.lexists(home / rel), f"检测到 {rel}，未覆盖。已有安装请查看升级与恢复说明。")
    require(subprocess.call(["systemctl", "--user", "show-environment"], stdout=subprocess.DEVNULL) == 0,
            "没有可用的用户服务会话，请用安装账户直接通过 SSH 登录。")
    print(f"准备校验 Perch {VERSION}，架构 {arch}，角色 {args.role}。", flush=True)
    with tempfile.TemporaryDirectory(prefix="perch-") as temp:
        folder = Path(temp)
        unpack(folder, arch)
        cmd = [sys.executable, "-I", str(folder / "fleet-install.py"), args.role]
        if args.check:
            if args.role == "center":
                cmd += ["--bind", "127.0.0.1:9443", "--address", "127.0.0.1:9443"]
            subprocess.run(cmd + ["--check"], check=True)
            return
        with open("/dev/tty", "r", encoding="utf8") as tty:
            def ask(prompt):
                print(prompt, end="", flush=True)
                answer = tty.readline()
                require(answer, "输入已中断，未安装")
                return answer.strip()
            if args.role == "center":
                print("网页只在本机 127.0.0.1:8787 提供服务，默认通过 SSH 访问。")
                print("仅管理本机请按回车。多机直连请填本机的私网或 VPN IPv4，其他主机需能访问此地址的 9443 端口。")
                ip = ipaddress.IPv4Address(ask("Agent 接入地址 [127.0.0.1]：") or "127.0.0.1")
                networks = ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10")
                require(str(ip) == "127.0.0.1" or any(ip in ipaddress.ip_network(net) for net in networks),
                        "仅接受 127.0.0.1、私网或共享地址。请核对本机地址，未开放公网端口。")
                cmd += ["--bind", f"{ip}:9443", "--address", f"{ip}:9443"]
                if ip.is_loopback:
                    print("以后接入其他服务器需先建立到中心 9443 的私密隧道。")
                else:
                    print("请限制接入来源。安装器不修改防火墙。")
            else:
                print("请先在管理中心的「服务器」生成邀请。下一步粘贴邀请时不会回显。")
            if args.role == "agent":
                print("只读权限 read 可查看 Docker 容器、统计和日志。标准权限 standard 可管理 Docker，可能获得整机控制权。")
                print("完全权限 full 持续以 root 运行。系统服务需 sudo 确认，中心上限可进一步限制操作。")
            else:
                print("群集授权上限 read 只读、standard 标准、full 完全。中心本机权限在管理权限页单独调整。")
            level = ask("Agent 本机权限 [read]：" if args.role == "agent" else "群集授权上限 [read]：") or "read"
            require(level in ("read", "standard", "full"), "授权选项无效，未安装。")
            subprocess.run(cmd + ["--level", level], stdin=tty, check=True)


try:
    run()
except (OSError, KeyError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as exc:
    sys.exit(f"安装未完成：{exc}。请检查网络、磁盘、用户服务和已保留的文件。")
PY
}
perch_install "$@"
