#!/usr/bin/python3
"""Local administrator installation and identity-preserving Agent switches (Ubuntu)."""
import argparse
import fcntl
import getpass
import grp
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time

SOURCE = Path(__file__).resolve().parent
BASE = Path("/var/lib/perch-agent")
LIVE = BASE / "current"
UNITS = Path("/etc/systemd/system")
SERVICE = "perch-agent.service"
SOCKET = "perch-agent-read.socket"
READER = "perch-agent-read.service"
ACCOUNT = "perch-runtime"
MARK = "# Perch managed Agent v1\n"
CHECK = Path("/run/perch-agent/check.json")


def require(ok, why):
    if not ok:
        raise SystemExit(why)


def system(*args):
    subprocess.run(["/usr/bin/systemctl", *args], check=True)


def runtime_user():
    marker = BASE / "runtime-uid"
    if not marker.exists():
        try:
            pwd.getpwnam(ACCOUNT)
        except KeyError:
            subprocess.run(["/usr/sbin/useradd", "--system", "--user-group", "--no-create-home",
                            "--home-dir", "/nonexistent", "--shell", "/usr/sbin/nologin", ACCOUNT], check=True)
            marker.write_text(str(pwd.getpwnam(ACCOUNT).pw_uid))
        else:
            raise SystemExit("已存在其他 perch-runtime 账户，拒绝复用")
    user = pwd.getpwnam(ACCOUNT)
    require(user.pw_uid > 0 and str(user.pw_uid) == marker.read_text()
            and grp.getgrgid(user.pw_gid).gr_name == ACCOUNT
            and os.getgrouplist(ACCOUNT, user.pw_gid) == [user.pw_gid],
            "专用账户身份或附加组异常，不能确保隔离")
    return user


def as_user(user, command, **kwargs):
    p = pwd.getpwnam(user)
    require(p.pw_uid != 0, "原账户必须为普通用户")
    return subprocess.run(command, user=p.pw_uid, group=p.pw_gid, extra_groups=[],
                          cwd="/", check=True, env={"PATH": "/usr/bin:/bin", "HOME": p.pw_dir,
                          "USER": user, "XDG_RUNTIME_DIR": f"/run/user/{p.pw_uid}"}, **kwargs)


def legacy_service(user, action):
    as_user(user, ["/usr/bin/systemctl", "--user", action, "--now", "perch-fleet.service"])


# Read the old files with the original UID. Never run a program or source
# settings from a directory that was writable by a lower-privileged service.
EXPORT = """
import os, stat, sys, shutil, json, sqlite3
from pathlib import Path
root = Path(sys.argv[1])
name = sys.argv[2]
if name == 'identify':
    with sqlite3.connect((root/'fleet.sqlite').as_uri()+'?mode=ro',uri=True,timeout=3) as db:
        db.execute('PRAGMA trusted_schema=OFF')
        doc = json.loads(db.execute('SELECT doc FROM local WHERE id=1').fetchone()[0])
    print(json.dumps([doc['id'], doc['leader'], doc.get('transfer'), doc.get('retiring'),
                      (doc.get('fallback') or {}).get('id'), bool(doc.get('recovery_hash'))]))
    sys.exit()
if name.endswith('.sqlite'):
    for ext in ('-journal','-wal'):
        extra = root/(name+ext)
        if extra.exists() and extra.stat().st_size:
            sys.exit('存在未完成的数据库事务，请恢复原服务并检查后再试')
fd = os.open(root / name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
assert stat.S_ISREG(os.fstat(fd).st_mode)
with os.fdopen(fd, 'rb') as f:
    shutil.copyfileobj(f, sys.stdout.buffer)
"""


def export(owner, old, name, stdout=subprocess.PIPE):
    command = ["/usr/bin/python3", "-I", "-c", EXPORT, str(old), name]
    if owner == "root":
        return subprocess.run(command, check=True, stdout=stdout).stdout
    return as_user(owner, command, stdout=stdout).stdout


def identify(args, previous):
    owner = args.user or ("root" if previous == "full" else ACCOUNT)
    if args.user:
        old = Path(pwd.getpwnam(owner).pw_dir) / ".local/share/perch-fleet"
        for check in ("is-active", "is-enabled"):
            as_user(owner, ["/usr/bin/systemctl", "--user", check, "--quiet", "perch-fleet.service"])
        settings = export(owner, old, "settings").decode()
    else:
        old = LIVE / "state"
        for check in ("is-active", "is-enabled"):
            system(check, "--quiet", SERVICE)
        settings = (LIVE / "endpoint").read_text()
        args.port = int((LIVE / "port").read_text())
        require(0 < args.port <= 65535, "原端口无效")
    cfg = dict(line.split("=", 1) for line in settings.splitlines() if "=" in line)
    args.bind = cfg.get("PERCH_FLEET_BIND")
    args.address = cfg.get("PERCH_FLEET_ADDR")
    require(bool(args.bind) == bool(args.address), "原接入地址不完整")
    identity = json.loads(export(owner, old, "identify"))
    node, leader, transfer, retiring, standby, armed = identity
    require(node != leader["id"] and not transfer and not retiring and standby != node,
            "请先结束交接、解除备用并等节点同步。不能在活动管理中心执行")
    print("原账户", owner, "Agent", ascii(node), "中心", ascii(leader["id"]), ascii(leader["address"]))
    if args.address:
        print("保留原接入地址", ascii(args.address), "监听", ascii(args.bind))
    if armed and args.level != "full":
        print("将取消本机候选资格，新状态不再接受原恢复凭据。旧备份仍须离线保管。")
    return owner, old, identity


def migrate(stage, source, level):
    owner, old, identity = source
    for name in ("fleet.sqlite", "metrics.sqlite"):
        with (stage / "state" / name).open("xb") as dest:
            export(owner, old, name, stdout=dest)
    copied = stage / "state"
    require(json.loads(export("root", copied, "identify")) == identity, "身份或交接状态已变化，请重新核对")
    if identity[-1] and level != "full":
        with sqlite3.connect(copied / "fleet.sqlite") as db:
            db.execute("PRAGMA trusted_schema=OFF")
            doc = json.loads(db.execute("SELECT doc FROM local WHERE id=1").fetchone()[0])
            doc["recovery_hash"] = None
            db.execute("UPDATE local SET doc=? WHERE id=1", (json.dumps(doc),))
    return identity[0]


def units(level, port, candidate):
    service_user = "root" if level == "full" else ACCOUNT
    dependency = f"Requires={SOCKET}\nAfter={SOCKET}\n" if level == "read" else ""
    groups = ""
    if level == "standard":
        try:
            grp.getgrnam("docker")
            groups = "SupplementaryGroups=docker\n"
        except KeyError:
            print("未发现 docker 组。安装标准 Docker 后重新运行 standard 配置并复查。")
    return {
        SERVICE: f"""[Unit]
Description=Perch managed Agent
After=network.target
{dependency}[Service]
User={service_user}
{groups}RuntimeDirectory=perch-agent
RuntimeDirectoryMode=0700
WorkingDirectory={LIVE}/state
Environment=HOME={LIVE}/state
Environment=PERCH_AGENT_SYSTEM=1
Environment=PERCH_FLEET_LEVEL={level}
Environment=PERCH_FLEET_DIR={LIVE}/state
Environment=PERCH_TOKEN_FILE={LIVE}/state/login
{candidate}ExecStart={LIVE}/perch-panel --fleet-supervise --port {port}
NoNewPrivileges=yes
UMask=0077
Restart=on-failure
RestartSec=5
[Install]
WantedBy=multi-user.target
""",
        SOCKET: f"""[Unit]
Description=Perch Docker read socket
[Socket]
ListenStream=/run/perch-agent-read.sock
SocketUser={ACCOUNT}
SocketMode=0600
RemoveOnStop=yes
""",
        READER: f"""[Unit]
Description=Perch restricted Docker reader
[Service]
ExecStart=/usr/bin/python3 -I {LIVE}/docker-read.py
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
RestrictAddressFamilies=AF_UNIX
CapabilityBoundingSet=
MemoryMax=256M
TasksMax=20
UMask=0077
"""}


def put(name, content):
    with tempfile.NamedTemporaryFile(dir=UNITS, mode="w", delete=False) as f:
        f.write(content)
        os.fchmod(f.fileno(), 0o644)
    os.replace(f.name, UNITS / name)


def verify(uid, require_connection=False):
    for _ in range(90 if require_connection else 50):
        time.sleep(0.5)
        try:
            fd = os.open(CHECK, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            with os.fdopen(fd, "rb") as f:
                if not stat.S_ISREG(os.fstat(fd).st_mode):
                    continue
                report = json.loads(f.read(4096))
            pid = int(report["pid"])
            parent = subprocess.check_output(["/usr/bin/systemctl", "show", SERVICE, "-p", "MainPID",
                                              "--value"], text=True).strip()
            status = Path(f"/proc/{pid}/status").read_text()
            if (parent == "0" or f"PPid:\t{parent}\n" not in status
                    or Path(f"/proc/{pid}").stat().st_uid != uid or report["uid"] != uid):
                continue
            if report["host_ready"] and report["sampled"] and (not require_connection or report["connected"]):
                print(f"已核实 Agent 进程 UID {uid}，主机采样正常。")
                print("Docker", report["docker"])
                print("中心已确认在线。" if report["connected"] else "连接尚待核实，请在中心核对公钥、批准并检查在线状态。")
                return
        except (OSError, KeyError, ValueError):
            pass
    raise RuntimeError("未确认服务身份、首次采样或要求的中心连接。请检查 journalctl -u perch-agent")


def run(args):
    level = args.level
    previous = None
    if LIVE.exists():
        require(not args.install and not args.user, "已存在系统 Agent，拒绝重复安装或覆盖")
        previous = (LIVE / "level").read_text()
        require(previous in ("full", "standard", "read"), "无法确认上一档权限")
    else:
        require(bool(args.install) != bool(args.user), "新装使用安装器，旧版迁移需 --user 原安装账户")
    old_units = {}
    for name in (SERVICE, SOCKET, READER):
        path = UNITS / name
        require(not path.is_symlink() and not (UNITS / (name + ".d")).exists(), "同名服务有外部配置")
        if path.exists():
            require(previous and path.read_text().startswith(MARK), f"发现其他同名服务 {name}，已停止")
            old_units[name] = path.read_text()
        else:
            require(not previous and not any((Path(d)/name).exists() for d in
                    ("/run/systemd/system", "/usr/lib/systemd/system", "/lib/systemd/system")),
                    "系统服务缺失或与已有安装冲突")
    ticket = None
    if args.install:
        ticket = sys.stdin.readline() if args.enroll else getpass.getpass("粘贴中心签发的一次性邀请 JSON（输入隐藏） ")
        invitation = json.loads(ticket)
        leader = invitation["leader"]
        require(re.fullmatch("[0-9a-fA-F]{64}", invitation["code"]), "邀请格式错误")
        print("请独立核对中心地址与公钥", ascii(leader["address"]), ascii(leader["id"]))
    else:
        source = identify(args, previous)
    print("将安装或切换开机自启的 perch-agent 服务。切换短暂断线，请先等待任务完成并备份。")
    print("仅带入配对、群集记录和指标。原版程序、更新和业务目录配置不迁入，保留旧数据。")
    print({"read": "只读权限。专用普通账户经受限接口读取 Docker 清单、统计和日志，日志可能包含敏感信息。",
           "standard": "标准权限。专用普通账户管理 Docker，仅服务附加 docker 组，等同授予整机控制能力。",
           "full": "完全权限。Agent 持续以 root（UID 0）运行。管理中心或 Agent 失陷可能导致整机失陷。"}[level])
    if previous == "full" and level != "full":
        print("降权会停止 root 服务，不撤销已执行的变更。")
    confirm = "ROOT" if level == "full" else level.upper()
    if not args.enroll:
        require(input(f"确认目标、已核验安装包和权限，输入 {confirm} ").strip() == confirm, "已取消")
    if not ticket:
        require(input("与可信中心独立核对两端公钥，确认继续输入 MATCH ").strip() == "MATCH", "已取消")
    user = runtime_user() if level != "full" else pwd.getpwnam("root")
    stage = Path(tempfile.mkdtemp(dir=BASE))
    state = stage / "state"
    state.mkdir(mode=0o700)
    binary = stage / "perch-panel"
    shutil.copyfile(args.binary, binary)
    binary.chmod(0o755)
    shutil.copyfile(SOURCE / "docker-read.py", stage / "docker-read.py")
    (stage / "level").write_text(level)
    (state / "login").write_text(secrets.token_hex(32))
    env = {"PATH": "/usr/bin:/bin", "PERCH_FLEET_DIR": str(state),
           "PERCH_FLEET_LEVEL": level, "PERCH_TOKEN_FILE": str(state / "login")}
    candidate = ""
    if args.bind:
        for key, value in (("PERCH_FLEET_BIND", args.bind), ("PERCH_FLEET_ADDR", args.address)):
            require(re.fullmatch(r"[a-zA-Z0-9.:\[\]_-]+:[0-9]{1,5}", value), "候选地址无效")
            candidate += f"Environment={key}={value}\n"
            env[key] = value
    (stage / "endpoint").write_text(candidate.replace("Environment=", ""))
    (stage / "port").write_text(str(args.port))
    new_units = units(level, args.port, candidate)
    if ticket:
        node = subprocess.check_output([binary, "--fleet-join"], env=env, input=ticket, text=True).strip()
        if args.candidate:
            print("以下恢复凭据仅显示一次，请独立离线保管", flush=True)
            subprocess.run([binary, "--fleet-arm"], env=env, check=True)
    backup = BASE / ("previous-" + secrets.token_hex(8))
    switched = False
    try:
        if previous:
            system("stop", SERVICE)
            if previous == "read":
                system("stop", SOCKET, READER)
        elif args.user:
            legacy_service(args.user, "disable")
        if not ticket:
            node = migrate(stage, source, level)
        for entry in state.iterdir():
            os.chown(entry, user.pw_uid, user.pw_gid)
        os.chown(state, user.pw_uid, user.pw_gid)
        stage.chmod(0o711)
        if previous:
            LIVE.rename(backup)
            backup.chmod(0o700)
        stage.rename(LIVE)
        switched = True
        for name, body in new_units.items():
            put(name, MARK + body)
        system("daemon-reload")
        system("enable", "--now", SERVICE)
        print("Agent 公钥", node, flush=True)
        verify(user.pw_uid, require_connection=args.enroll)
    except BaseException:
        if switched:
            for unit in (SERVICE, SOCKET, READER):
                if (UNITS / unit).exists():
                    subprocess.run(["/usr/bin/systemctl", "stop", unit])
                    info = subprocess.check_output(["/usr/bin/systemctl", "show", "-p", "ActiveState",
                                                    "--value", unit], text=True).strip()
                    require(info in ("inactive", "failed"), f"未确认 {unit} 已停止，禁止并行恢复旧服务")
            if (UNITS / SERVICE).exists():
                subprocess.run(["/usr/bin/systemctl", "disable", SERVICE])
            LIVE.rename(stage)
            stage.chmod(0o700)
            for name in new_units:
                if name in old_units:
                    put(name, old_units[name])
                elif (UNITS / name).exists():
                    (UNITS / name).unlink()
        if backup.exists():
            backup.chmod(0o711)
            backup.rename(LIVE)
        system("daemon-reload")
        if previous:
            system("enable", "--now", SERVICE)
            print(f"切换未完成，正在恢复 {previous}。请立即复查原进程权限。")
            verify(0 if previous == "full" else pwd.getpwnam(ACCOUNT).pw_uid)
        if args.user:
            legacy_service(args.user, "enable")
            as_user(args.user, ["/usr/bin/systemctl", "--user", "is-active", "perch-fleet.service"])
            print("原用户服务已启动，请复查在线状态。")
        print(f"本次暂存目录 {stage} 含敏感数据，请由管理员保管。")
        raise


def main():
    parser = argparse.ArgumentParser(description="安装、迁移或切换本机 Agent 权限，保留配对")
    parser.add_argument("level", choices=["read", "standard", "full"])
    parser.add_argument("--install", action="store_true")
    parser.add_argument("--enroll", action="store_true", help="仅新装，从标准输入接收已授权的配对信息")
    parser.add_argument("--user", help="旧版用户服务的原安装账户")
    parser.add_argument("--binary", type=Path, default=SOURCE / "perch-panel")
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--bind")
    parser.add_argument("--address")
    parser.add_argument("--candidate", action="store_true")
    args = parser.parse_args()
    require(os.geteuid() == 0 and 0 < args.port <= 65535, "需要管理员权限及有效端口")
    require(not args.enroll or (args.install and not args.user and not args.candidate), "自动接入仅适用于新主机")
    if args.candidate or args.bind or args.address:
        require(args.install and args.level == "full" and args.bind and args.address, "候选需首次完全权限安装并提供双地址")
    os.umask(0o077)
    BASE.mkdir(mode=0o700, exist_ok=True)
    require(not BASE.is_symlink() and BASE.stat().st_uid == 0 and not BASE.stat().st_mode & 0o066,
            "系统目录应由 root 独占管理")
    BASE.chmod(0o711)
    with (BASE / "switch.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run(args)


if __name__ == "__main__":
    try:
        main()
    except (EOFError, KeyboardInterrupt):
        raise SystemExit("操作中断，请复查原服务和系统 Agent 的实际状态。") from None
    except (ValueError, KeyError, TypeError):
        raise SystemExit("读取邀请、账户或原配置失败。请核对目标和完整输入，不要公开邀请或凭据。") from None
    except subprocess.CalledProcessError as exc:
        raise SystemExit(f"本机检查或服务命令失败（退出码 {exc.returncode}）。请核对上方输出和原服务状态。") from None
    except (RuntimeError, OSError, sqlite3.Error) as exc:
        raise SystemExit(f"Agent 操作未完成。{exc}") from None
