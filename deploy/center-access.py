#!/usr/bin/python3
"""Explicit, local administrator handoff for a trusted Perch center installation."""
import argparse
import fcntl
import http.client
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

BASE = Path("/var/lib/perch-center")
LIVE = BASE / "current"
SYSTEM = "perch-center.service"
LOWER = "perch-lower@.service"
UNITS = Path("/etc/systemd/system")
USER_SERVICE = "perch-fleet.service"
STATE = ("fleet.sqlite", "metrics.sqlite", "service-incidents.json")
MARK = "# Perch managed center v1\n"


def require(condition, reason):
    if not condition:
        raise SystemExit(reason)


def system(*args):
    subprocess.run(["/usr/bin/systemctl", *args], check=True)


def account(user):
    p = pwd.getpwnam(user)
    require(p.pw_uid > 0 and re.fullmatch(r"[a-zA-Z_][a-zA-Z0-9_.-]*", user), "需要原安装账户")
    return dict(user=p.pw_uid, group=p.pw_gid, extra_groups=[], cwd=p.pw_dir,
                env={"HOME": p.pw_dir, "PATH": "/usr/bin:/bin", "USER": user,
                     "XDG_RUNTIME_DIR": f"/run/user/{p.pw_uid}"})


def userctl(user, *args):
    subprocess.run(["/usr/bin/systemctl", "--user", *args], check=True, **account(user))


# All I/O in the original user's home is done as that user. Never run its
# program, environment file, or hooks as root.
TRANSFER = """
from pathlib import Path
import os, shutil, sys, tempfile
root = Path.home()/'.local/share/perch-fleet'
path = root/sys.argv[2]
if sys.argv[1]=='export':
    if not path.exists():
        sys.exit(3)
    if not path.is_file() or path.is_symlink():
        sys.exit(4)
    with path.open('rb') as f:
        shutil.copyfileobj(f,sys.stdout.buffer)
else:
    with tempfile.NamedTemporaryFile(dir=root,delete=False) as f:
        shutil.copyfileobj(sys.stdin.buffer,f)
        f.flush()
        os.fsync(f.fileno())
    os.replace(f.name,path)
"""


def transfer(user, mode, name, **kw):
    result = subprocess.run(["/usr/bin/python3", "-I", "-c", TRANSFER, mode, name],
                            **kw, **account(user))
    if mode == "export" and result.returncode == 3:
        return None
    result.check_returncode()
    return result.stdout if result.stdout is not None else True


def healthy(port, user=None):
    cfg = transfer(user, "export", "settings", stdout=subprocess.PIPE) if user else (LIVE / "settings").read_bytes()
    origin = next((line.partition("=")[2] for line in (cfg or b"").decode().splitlines()
                   if line.startswith("PERCH_ORIGIN=")), "")
    require(not origin or re.fullmatch(r"https://[A-Za-z0-9.:_\[\]-]+", origin), "请核对 HTTPS 来源")
    headers = {"Host": origin[8:]} if origin else {}
    for _ in range(45):
        time.sleep(0.5)
        command = ["/usr/bin/systemctl"]
        if user:
            command.append("--user")
        command.extend(["show", "-p", "MainPID", "--value", USER_SERVICE if user else SYSTEM])
        process = subprocess.run(command, capture_output=True, text=True,
                                 **(account(user) if user else {}))
        pid = process.stdout.strip()
        if not pid.isdigit() or pid == "0":
            continue
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
        try:
            expected = pwd.getpwnam(user).pw_uid if user else 0
            if Path("/proc", pid).stat().st_uid != expected:
                continue
            conn.request("GET", "/login", headers=headers)
            response = conn.getresponse()
            body = response.read()
            if response.status == 200 and (b'name="token"' in body or b'name="username"' in body):
                require(response.getheader("X-Perch-Access-Protocol") == "1",
                        "运行版本不支持三档权限。请先升级管理中心。")
                return
        except (OSError, http.client.HTTPException):
            pass
        finally:
            conn.close()
    raise RuntimeError("未能验证运行身份及登录页，请检查服务日志")


def write_unit(name, body):
    path = UNITS / name
    require(not path.is_symlink() and (not path.exists() or path.read_text().startswith(MARK)),
            f"发现其他同名服务 {path}，已停止")
    with tempfile.NamedTemporaryFile(dir=UNITS, mode="w", delete=False) as f:
        f.write(MARK + body)
        os.fchmod(f.fileno(), 0o644)
    os.replace(f.name, path)


def install_units(port):
    write_unit(SYSTEM, f"""[Unit]
Description=Perch management center (administrator)
After=network.target
[Service]
User=root
Environment=PERCH_CENTER_SYSTEM=1
Environment=PERCH_FLEET_DIR={LIVE}
Environment=PERCH_TOKEN_FILE={LIVE}/login
EnvironmentFile={LIVE}/settings
ExecStart={LIVE}/perch-panel --fleet-supervise --port {port}
UMask=0077
Restart=on-failure
RestartSec=5
NoNewPrivileges=yes
[Install]
WantedBy=multi-user.target
""")
    write_unit(LOWER, f"""[Unit]
Description=Return Perch center to its installation account
[Service]
Type=oneshot
UMask=0077
ExecStart=/usr/bin/python3 -I {LIVE}/center-access.py %i
TimeoutStartSec=180
""")
    system("daemon-reload")


def prepare(user, port):
    source = Path(__file__).resolve().parent
    account(user)
    require(not LIVE.exists(), "已存在系统模式或上次切换尚未结束，请先检查系统服务")
    healthy(port, user)
    cfg = transfer(user, "export", "settings", stdout=subprocess.PIPE)
    require(cfg, "原配置不可用")
    allowed = {"PERCH_FLEET_LEVEL", "PERCH_FLEET_BIND", "PERCH_FLEET_ADDR",
               "PERCH_ORIGIN", "PERCH_SERVICES", "PERCH_HTTP_CHECKS"}
    values = {}
    for line in cfg.decode().splitlines():
        key, _, value = line.partition("=")
        if key in allowed:
            require(re.fullmatch(r"[A-Za-z0-9_.:/,\[\]@=-]+", value), f"请手工核对 {key}")
            values[key] = value
    require("PERCH_FLEET_BIND" in values and "PERCH_FLEET_ADDR" in values, "缺少中心地址")
    print(f"原账户 {user}，网页端口 {port}，接入监听 {values['PERCH_FLEET_BIND']}")
    print("将暂停用户服务，以 root 持续运行本安装包的面板，root 使用独立登录密钥，原账号不会迁移。")
    print("请确认来源可信、已备份且没有任务在执行。面板失陷可能导致整机失陷。")
    print("仅迁移群集、指标、故障记录及以下设置。其他普通账户配置在降权后恢复。")
    print(", ".join(sorted(values)))
    require(input("输入 ROOT 确认授权 ").strip() == "ROOT", "已取消")
    stage = Path(tempfile.mkdtemp(dir=BASE))
    shutil.copyfile(source / "perch-panel", stage / "perch-panel")
    (stage / "perch-panel").chmod(0o700)
    shutil.copyfile(Path(__file__).resolve(), stage / "center-access.py")
    (stage / "settings").write_text("".join(f"{k}={v}\n" for k, v in values.items()))
    (stage / "login").write_text(secrets.token_hex(32))
    (stage / "owner").write_text(json.dumps([user, port]))
    install_units(port)
    userctl(user, "disable", "--now", USER_SERVICE)
    try:
        for name in STATE:
            with (stage / name).open("xb") as f:
                present = transfer(user, "export", name, stdout=f)
            if not present:
                require(name == "service-incidents.json", "缺少运行数据库")
                (stage / name).unlink()
        with sqlite3.connect(f"file:{stage}/fleet.sqlite?mode=ro", uri=True) as db:
            db.execute("PRAGMA trusted_schema=OFF")
            state = json.loads(db.execute("SELECT doc FROM local WHERE id=1").fetchone()[0])
            require(state["id"] == state["leader"]["id"] and not state.get("transfer"),
                    "只能切换活动管理中心")
        stage.rename(LIVE)
        system("enable", "--now", SYSTEM)
        healthy(port)
    except BaseException:
        if LIVE.exists():
            system("disable", "--now", SYSTEM)
            LIVE.rename(stage)
        userctl(user, "enable", "--now", USER_SERVICE)
        print("未确认提权，已请求恢复原服务，请核对登录和状态。")
        raise
    print(f"已验证 root 主进程及登录页。私密终端查看新密钥 sudo cat {LIVE}/login")
    print("紧急降权 sudo systemctl start perch-lower@read.service")


def lower(level):
    user, port = json.loads((LIVE / "owner").read_text())
    # Fail before stopping the active center if the user's bus is unavailable.
    load = subprocess.check_output(["/usr/bin/systemctl", "--user", "show", USER_SERVICE,
                                   "--property=LoadState", "--value"], **account(user))
    require(load.strip() == b"loaded", "原用户服务不可用，请先登录原账户检查服务")
    imported = LIVE / "returned"
    if not imported.exists():
        pid = subprocess.check_output(["/usr/bin/systemctl", "--user", "show", USER_SERVICE,
                                      "-p", "MainPID", "--value"], **account(user))
        require(pid.strip() == b"0", "普通用户服务仍在运行，拒绝覆盖数据")
    system("disable", "--now", SYSTEM)
    print("root 服务已停止。若用户服务未能启动，请修正错误后重新执行本命令。")
    if not imported.exists():
        transfer(user, "import", "center-access", input=level.encode())
        for name in STATE:
            if not (LIVE / name).exists():
                continue
            if name == "service-incidents.json":
                # Never export privileged journal text to the ordinary account.
                events = json.loads((LIVE / name).read_bytes())
                for event in events:
                    if event.get("privileged", True):
                        event["evidence"] = "root 日志摘要仅保留在管理员私有归档中。"
                transfer(user, "import", name, input=json.dumps(events).encode())
            else:
                with (LIVE / name).open("rb") as f:
                    transfer(user, "import", name, stdin=f)
        imported.write_text(level)
    require(imported.read_text() == level, "请使用上次降权时选择的档位重试")
    userctl(user, "enable", "--now", USER_SERVICE)
    healthy(port, user)
    LIVE.rename(BASE / ("previous-" + secrets.token_hex(8)))
    print("已验证普通用户进程和登录页，请使用普通用户服务原来的账号密码或密钥复查。")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("level", choices=("full", "read", "standard"))
    parser.add_argument("--user")
    parser.add_argument("--port", default=8787, type=int)
    args = parser.parse_args()
    require(os.geteuid() == 0 and 0 < args.port < 65536, "需要管理员和有效端口")
    os.umask(0o077)
    BASE.mkdir(mode=0o700, exist_ok=True)
    require(not BASE.is_symlink() and BASE.stat().st_uid == 0 and not BASE.stat().st_mode & 0o077,
            "系统目录需要 root 独占")
    with (BASE / "switch.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.level == "full":
            require(args.user, "需要 --user 原安装账户")
            prepare(args.user, args.port)
        else:
            lower(args.level)


if __name__ == "__main__":
    main()
