"""Fixed systemd adapter, embedded in Perch. JSON on stdin, never CLI credentials."""

import contextlib
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time

ROOT = Path("/var/lib/perch-aerop31")
NAME = "perch-aerop31.service"
UNIT = Path("/etc/systemd/system") / NAME
MARKER = Path("/run/aerop3_link_ap31")
TUN = Path("/dev/net/tun")
FILES = ("p3.toml", "ca.der", "cert.der", "secret.key")
CONFLICT = "检测到同名服务、文件或外部修改，已停止操作。请核对 perch-aerop31.service 和 /var/lib/perch-aerop31。"
BUSY = "发现 ap31、隧道路由或未清理的转发状态。请检查其他 VPN、/run/aerop3_link_ap31 与 nftables，避免覆盖。"
# This fixed command contains no user input. Route lookup is local and sends
# no packets. The systemd deadline also protects retained older gateway binaries.
ROUTE_WAIT = """TimeoutStartSec=30
ExecStartPre=/bin/sh -c 'until ip -4 route get 1.1.1.1 >/dev/null 2>&1; do sleep 1; done'
"""
SERVICE = f"""[Unit]
Description=Perch AeroP 3.1 VPN gateway
After=network.target
StartLimitIntervalSec=60
StartLimitBurst=4

[Service]
Type=exec
{ROUTE_WAIT}WorkingDirectory=/var/lib/perch-aerop31
ExecStart=/var/lib/perch-aerop31/gateway --aerop31-native
Restart=on-failure
RestartSec=5
KillMode=mixed
TimeoutStopSec=30
UMask=0077
NoNewPrivileges=true
CapabilityBoundingSet=CAP_NET_ADMIN
PrivateTmp=true
ProtectHome=true
ProtectSystem=full
ProtectKernelModules=true
ProtectControlGroups=true
RestrictSUIDSGID=true
Environment=PATH=/usr/sbin:/usr/bin:/sbin:/bin

[Install]
WantedBy=multi-user.target
"""


# Keep the exact 0.28.0/1 template manageable without trusting arbitrary edits.
LEGACY_SERVICE = SERVICE.replace(ROUTE_WAIT, "").replace(
    "After=network.target",
    "Wants=network-online.target\nAfter=network-online.target",
)


class Refused(Exception):
    pass


def require(ok, message=CONFLICT):
    if not ok:
        raise Refused(message)


def command(*args, timeout=12, check=True):
    result = subprocess.run(
        args,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=timeout,
    )
    if check:
        require(
            result.returncode == 0,
            "系统操作失败，请检查 "
            + args[0]
            + " 和 journalctl -u "
            + NAME
            + "，刷新状态后再试。",
        )
    return result


def system(*args, **options):
    return command("systemctl", *args, **options)


def inspect_unit():
    result = system(
        "show",
        NAME,
        "--property=LoadState,FragmentPath,DropInPaths,ActiveState,MainPID,UnitFileState,Result,NeedDaemonReload",
    )
    return dict(row.split("=", 1) for row in result.stdout.splitlines() if "=" in row)


def unused():
    require(not os.path.lexists(ROOT) and not os.path.lexists(UNIT))
    info = inspect_unit()
    require(
        info["LoadState"] == "not-found"
        and info["ActiveState"] == "inactive"
        and not info.get("DropInPaths")
    )


def requirements():
    require(
        Path("/run/systemd/system").is_dir() and shutil.which("systemctl"),
        "原生部署需要使用 systemd 的 Linux 主机。",
    )
    require(
        TUN.exists()
        and stat.S_ISCHR(TUN.stat().st_mode)
        and os.access(TUN, os.R_OK | os.W_OK),
        "缺少可读写的 /dev/net/tun，请在 VPS 服务商处开启 TUN。",
    )
    require(Path("/proc/sys/net/ipv4/ip_forward").is_file(), "缺少 IPv4 转发支持。")
    ipv6 = Path("/proc/sys/net/ipv6/conf/default/disable_ipv6")
    require(
        ipv6.is_file() and ipv6.read_text().strip() == "0",
        "系统已禁用新网卡 IPv6，无法给隧道分配内部地址。无需公网 IPv6，但必须允许内部 IPv6。",
    )
    require(not MARKER.exists() and not Path("/sys/class/net/ap31").exists(), BUSY)
    verify_net()
    missing = [
        pkg
        for tool, pkg in (("ip", "iproute2"), ("nft", "nftables"))
        if not shutil.which(tool)
    ]
    if missing:
        require(
            shutil.which("apt-get") and Path("/etc/debian_version").is_file(),
            "请先通过系统包管理器安装 " + "、".join(missing) + "，再刷新检测。",
        )
    if shutil.which("ip"):
        require(
            command("ip", "-4", "route", "get", "1.1.1.1", check=False).returncode == 0,
            "未检测到 IPv4 出口，请核对默认路由。",
        )
        for af, network in (("-4", "10.83.0.0/31"), ("-6", "fd83::/127")):
            dest = ipaddress.ip_network(network)
            for row in json.loads(
                command("ip", "-j", af, "route", "show", "table", "all").stdout
            ):
                target = row.get("dst", "default")
                if target != "default" and "/" in target and target.endswith("/0"):
                    continue
                if target != "default":
                    require(
                        not ipaddress.ip_network(target, strict=False).overlaps(dest),
                        BUSY,
                    )
    return missing


def available(port):
    for kind in (socket.SOCK_STREAM, socket.SOCK_DGRAM):
        try:
            with socket.socket(socket.AF_INET, kind) as sock:
                if kind == socket.SOCK_STREAM:
                    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                sock.bind(("0.0.0.0", port))
                if kind == socket.SOCK_STREAM:
                    sock.listen(1)
        except OSError:
            raise Refused("TCP 或 UDP 端口不可用，请更换端口后重试。") from None


def prepare(port):
    unused()
    available(port)
    missing = requirements()
    if missing:
        os.environ.update(DEBIAN_FRONTEND="noninteractive", NEEDRESTART_MODE="l")
        apt = ["apt-get", "-o", "DPkg::Lock::Timeout=30", "-o", "Acquire::Retries=1"]
        require(
            command(
                *apt, "update", "--error-on=any", timeout=300, check=False
            ).returncode
            == 0,
            "APT 索引更新失败。检查网络、软件源、签名和包管理锁；未创建网关。",
        )
        require(
            command(
                *apt,
                "install",
                "-y",
                "--no-remove",
                "--no-install-recommends",
                *missing,
                timeout=600,
                check=False
            ).returncode
            == 0,
            "系统依赖安装失败。请检查 APT 日志和软件源；已安装的包会保留。",
        )
    require(not requirements(), "依赖仍不可用，请核对 ip 和 nft。")


def verify_net():
    if shutil.which("nft"):
        tables = command("nft", "list", "tables", check=False)
        require(
            tables.returncode == 0, "无法访问 nftables，请检查内核和 NET_ADMIN 权限。"
        )
        require("table inet aerop3_link_ap31" not in tables.stdout, BUSY)
    try:
        with TUN.open("r+b", buffering=0):
            pass
    except OSError:
        raise Refused("无法打开 TUN，请向服务商确认虚拟机设备授权。") from None


def private_file(path):
    s = path.lstat()
    require(
        stat.S_ISREG(s.st_mode)
        and s.st_uid == 0
        and not s.st_mode & 0o077
        and s.st_nlink == 1
    )


def owned():
    s = ROOT.lstat()
    require(stat.S_ISDIR(s.st_mode) and s.st_uid == 0 and not s.st_mode & 0o077)
    private_file(UNIT)
    require(UNIT.read_text() in (SERVICE, LEGACY_SERVICE))
    require(set(os.listdir(ROOT)) == {*FILES, "gateway", "client.json", "node.json"})
    for path in ROOT.iterdir():
        private_file(path)
    meta = json.loads((ROOT / "node.json").read_text())
    require(re.fullmatch("[0-9a-f]{64}", meta["id"]))
    require(
        str(ipaddress.IPv4Address(meta["host"])) == meta["host"]
        and 1024 <= meta["port"] <= 65535
    )
    info = inspect_unit()
    require(
        info["FragmentPath"] == str(UNIT)
        and not info.get("DropInPaths")
        and info["LoadState"] == "loaded"
    )
    return meta, info


def status():
    meta, info = owned()
    pid = int(info["MainPID"])
    active = info["ActiveState"] not in ("inactive", "failed")
    connected = listening = False
    # Before Type=exec completes, MainPID can still point to systemd's
    # launcher. Never treat it as the gateway or inspect its sockets.
    if pid and info["ActiveState"] == "active":
        proc = Path("/proc") / str(pid)
        try:
            require((proc / "exe").samefile(ROOT / "gateway"))
            sockets = set()
            for fd in (proc / "fd").iterdir():
                with contextlib.suppress(FileNotFoundError):
                    sockets.add(os.readlink(fd))
            for line in Path("/proc/net/tcp").read_text().splitlines()[1:]:
                row = line.split()
                if (
                    int(row[1].split(":")[1], 16) == meta["port"]
                    and "socket:[" + row[9] + "]" in sockets
                ):
                    listening |= row[3] == "0A"
                    if row[3] == "01" and (MARKER / "owner").is_file():
                        connected = (
                            (MARKER / "owner").read_text().strip() == str(pid)
                            and Path("/sys/class/net/ap31").exists()
                            and command(
                                "nft",
                                "list",
                                "table",
                                "inet",
                                "aerop3_link_ap31",
                                check=False,
                            ).returncode
                            == 0
                        )
        except FileNotFoundError:
            pass
    return dict(
        meta,
        active=active,
        enabled=system("is-enabled", NAME, check=False).stdout.strip() == "enabled",
        failed=info["ActiveState"] == "failed",
        exited=info.get("Result") in ("exit-code", "signal", "core-dump"),
        ready=connected or listening,
        connected=connected,
    )


def digests(folder):
    return {
        name: hashlib.sha256((folder / name).read_bytes()).hexdigest()
        for name in (*FILES, "gateway", "client.json")
    }


def verify_files():
    meta, _ = owned()
    require(
        meta.get("hashes") == digests(ROOT),
        "检测到原生程序或配对文件内容变化，已拒绝启动和导出。请停用并核对文件。",
    )


def refresh_unit():
    try:
        system("daemon-reload", timeout=60)
    except (Refused, subprocess.TimeoutExpired) as exc:
        raise Refused("systemd 未能重载服务文件，请检查 systemctl daemon-reload 和系统日志。") from exc


def update_stopped_unit(info):
    # Only an explicit start/restart may update an unmodified legacy unit.
    if UNIT.read_text() != LEGACY_SERVICE:
        if info.get("NeedDaemonReload") == "yes":
            refresh_unit()
        return
    with tempfile.TemporaryDirectory(dir=UNIT.parent, prefix=".perch-vpn-") as tmp:
        candidate = Path(tmp) / NAME
        candidate.write_text(SERVICE)
        _, info = owned()
        require(info["ActiveState"] in ("inactive", "failed"))
        require(UNIT.read_text() == LEGACY_SERVICE)
        candidate.replace(UNIT)
    refresh_unit()


def reason(exc):
    # Refused only contains our own messages. Never expose raw command output.
    if isinstance(exc, Refused):
        return str(exc)
    if isinstance(exc, subprocess.TimeoutExpired):
        return "查询 systemd 或网络状态超时，请检查 systemctl list-jobs。"
    return "无法核实服务状态，请检查 systemd 日志和节点文件权限。"


def activate():
    try:
        system("start", NAME, timeout=40)
    except subprocess.TimeoutExpired as exc:
        raise Refused(
            "systemd 启动等待超过 40 秒，请用 systemctl list-jobs 检查排队的服务和网络依赖。"
        ) from exc
    except Refused as exc:
        if command("ip", "-4", "route", "get", "1.1.1.1", check=False).returncode:
            raise Refused("网关启动时未找到 IPv4 出口，请检查默认路由和网卡地址。") from exc
        raise Refused("systemd 无法启动网关，请检查 journalctl -u " + NAME + "。") from exc

    # RestartSec=5. Allow transient failures to recover without submitting
    # duplicate jobs. A failed unit has already exhausted its restart budget.
    deadline = time.monotonic() + 15
    while True:
        state = status()
        if state["ready"]:
            break
        expired = time.monotonic() >= deadline
        if state["failed"] or not state["active"] or (expired and state["exited"]):
            raise Refused("网关进程已退出，请检查 journalctl -u " + NAME + "。")
        if expired:
            raise Refused(
                "网关在 15 秒内未就绪，请检查 IPv4 出口、端口监听和 journalctl -u "
                + NAME + "。"
            )
        time.sleep(0.5)

    try:
        system("--no-reload", "enable", NAME)
    except (Refused, subprocess.TimeoutExpired) as exc:
        raise Refused("无法设置开机自启，请检查 systemd 服务目录权限。") from exc
    state = status()
    require(state["enabled"], "未能确认开机自启，请检查 systemctl is-enabled " + NAME + "。")
    require(state["ready"], "设置自启后网关不再监听，请检查 journalctl -u " + NAME + "。")


def start(new=False):
    meta, info = owned()
    verify_files()
    require(not requirements(), "请核对系统网络工具 ip、nft 后重试。")
    available(meta["port"])
    if new:
        # deploy() owns cleanup, including failures before activation.
        activate()
        return
    update_stopped_unit(info)
    _, info = owned()
    require(info.get("NeedDaemonReload") != "yes", "服务文件未生效，请检查 systemctl daemon-reload。")
    try:
        activate()
    except Exception as exc:
        try:
            stop()
        except Exception:
            raise Refused(
                reason(exc) + "停用未确认。请立刻检查服务和开机自启状态。"
            ) from exc
        raise Refused(reason(exc) + "已停用并取消自启。") from exc


def stop():
    owned()
    system("--no-reload", "disable", "--now", NAME, timeout=45)
    state = status()
    require(
        not state["active"] and not state["enabled"],
        "服务停用或取消自启尚未确认，请刷新并检查 systemd。",
    )
    require(not MARKER.exists(), BUSY)


def remove():
    state = status()
    require(not state["active"], "请先停用网关。")
    if state["enabled"]:
        stop()
    require(not MARKER.exists(), BUSY)
    owned()
    UNIT.unlink()
    for name in (*FILES, "gateway", "client.json", "node.json"):
        (ROOT / name).unlink()
    ROOT.rmdir()
    try:
        system("daemon-reload", timeout=60)
    except (Refused, subprocess.TimeoutExpired):
        raise Refused(
            "节点文件与密钥已移除，systemd 尚未确认刷新。请运行 systemctl daemon-reload 后复查。"
        ) from None


def deploy(data, pid):
    unused()
    meta = dict(host=data["host"], port=data["port"], id=secrets.token_hex(32))
    require(not requirements(), "请重新检查依赖。")
    available(meta["port"])
    with tempfile.TemporaryDirectory(dir=ROOT.parent, prefix=".perch-vpn-") as tmp:
        stage = Path(tmp)
        require(len(data["server"]) == len(FILES))
        for name, content in zip(FILES, data["server"]):
            (stage / name).write_bytes(bytes(content))
        (stage / "client.json").write_text(json.dumps(data["client"]))
        shutil.copyfile("/proc/" + str(pid) + "/exe", stage / "gateway")
        (stage / "gateway").chmod(0o500)
        meta["hashes"] = digests(stage)
        (stage / "node.json").write_text(json.dumps(meta))
        unused()
        stage.rename(ROOT)
    try:
        with UNIT.open("x") as unit:
            unit.write(SERVICE)
    except Exception:
        # Never remove a file outside the exact node we just created.
        if (ROOT / "node.json").read_text() == json.dumps(meta):
            for name in (*FILES, "gateway", "client.json", "node.json"):
                (ROOT / name).unlink()
            ROOT.rmdir()
        raise
    try:
        refresh_unit()
        start(new=True)
    except Exception as exc:
        try:
            stop()
            remove()
        except Exception:
            raise Refused(
                reason(exc) + "清理未确认。请复查服务、节点目录与任务记录，不要重复创建。"
            ) from exc
        raise Refused(
            reason(exc) + "已清理本次节点，系统依赖保留。"
        ) from exc
    return meta


def main(op, data):
    require(os.geteuid() == 0)
    os.umask(0o077)
    if op == "check":
        missing = requirements()
        unused()
        message = "Linux · systemd · TUN 可用。无需 Docker，直接使用主机网络。"
        if Path("/proc/sys/net/ipv4/ip_forward").read_text().strip() == "0":
            message += "当前 IPv4 转发关闭，客户端连接时将临时开启。"
        message += (
            ("点击部署将通过 APT 安装 " + "、".join(missing) + "。")
            if missing
            else "已安装 iproute2 与 nftables。"
        )
        if "nftables" in missing:
            message += "安装后将核对内核转发规则权限。"
        routes = Path("/proc/net/ipv6_route")
        if not routes.exists() or not any(
            line.startswith("0" * 32 + " 00 ") and line.split()[-1] != "lo"
            for line in routes.read_text().splitlines()
        ):
            message += "未检测到 IPv6 默认路由，建议按 IPv4 出口验收。"
        return dict(message=message)
    if op == "status":
        return status()
    if op == "prepare":
        prepare(data["port"])
        return {}
    if op == "deploy":
        return deploy(data, int(sys.argv[2]))
    state = status()
    require(state["id"] == data["id"], "节点已变化，请刷新后重试。")
    if op == "export":
        require(state["ready"], "服务未就绪。")
        verify_files()
        return json.loads((ROOT / "client.json").read_text())
    if op == "remove":
        remove()
    elif op == "stop":
        stop()
    elif op in ("start", "restart"):
        if op == "restart":
            verify_files()
            stop()
        start()
    else:
        raise Refused(CONFLICT)
    return {}


try:
    print(json.dumps(main(sys.argv[1], json.load(sys.stdin))))
except Refused as error:
    print(json.dumps(dict(error=str(error))))
except subprocess.TimeoutExpired:
    print(json.dumps(dict(error="系统操作超时，请复查任务和服务状态，避免重复执行。")))
except Exception:
    print(
        json.dumps(
            dict(error="无法核对原生服务，请检查 systemd、文件归属、磁盘与系统日志。")
        )
    )
