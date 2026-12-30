"""One-time bootstrap for an unmodified 0.21.0 fleet-install.py user service."""

import argparse
import base64
import hashlib
import http.client
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time


def check(ok, reason):
    if not ok:
        raise SystemExit(reason)


def service(*args):
    return subprocess.run(
        ["systemctl", "--user", *args, "perch-fleet.service"], capture_output=True, check=True, text=True
    ).stdout.strip()


def inspect_install(root, unit):
    check(
        all(
            p.is_file() and not p.is_symlink() and p.stat().st_uid == os.getuid()
            for p in [unit, root / "perch-panel", root / "fleet.sqlite", root / "login", root / "settings"]
        ),
        "仅支持原向导安装，文件缺失或归属不符",
    )
    check(
        not root.is_symlink() and root.stat().st_uid == os.getuid() and not root.stat().st_mode & 0o077,
        "请核对安装目录权限",
    )
    start = re.search(
        r"^ExecStart=%h/\.local/share/perch-fleet/perch-panel --fleet-supervise --port (\d+)$",
        unit.read_text("utf8"),
        re.M,
    )
    check(
        start
        and service("show", "-p", "FragmentPath", "--value") == str(unit)
        and not service("show", "-p", "DropInPaths", "--value"),
        "不支持自定义服务，请单独安排迁移",
    )
    settings = (root / "settings").read_text("utf8")
    check(
        "PERCH_UPDATE_PUBLIC_KEY" not in settings and "PERCH_FLEET_RELEASES" not in settings,
        "已有发布者配置，请先核对信任来源",
    )
    check(
        subprocess.check_output([root / "perch-panel", "--version"], text=True).strip()
        == "perch-panel 0.21.0",
        "仅支持 0.21.0 原始安装",
    )
    if (root / "upgrade.sqlite").exists():
        with sqlite3.connect((root / "upgrade.sqlite").as_uri() + "?mode=ro", uri=True) as db:
            check(
                db.execute("SELECT current,trial FROM versions").fetchone() == (0, 0),
                "已有签名切换记录，禁止覆盖",
            )
    with sqlite3.connect((root / "fleet.sqlite").as_uri() + "?mode=ro", uri=True) as db:
        local, leader, transfer, retiring = db.execute(
            "SELECT json_extract(doc,'$.id'),json_extract(doc,'$.leader.id'),"
            "json_extract(doc,'$.transfer'),json_extract(doc,'$.retiring') FROM local"
        ).fetchone()
        check(not transfer and not retiring, "中心交接期间不可迁移")
    return int(start[1]) if local == leader else None


def main():
    p = argparse.ArgumentParser(description="迁移 0.21.0 管理中心或 Agent，默认只检查")
    p.add_argument("--sha256", required=True, help="独立核对的新版可执行文件 SHA-256")
    p.add_argument("--publisher", required=True, help="独立核对的发布公钥 Base64")
    p.add_argument("--apply", action="store_true")
    a = p.parse_args()
    check(sys.platform == "linux" and os.getuid() != 0, "请使用原 Linux 普通服务账户")
    os.umask(0o077)
    root = Path.home() / ".local/share/perch-fleet"
    unit = Path.home() / ".config/systemd/user/perch-fleet.service"
    dst = root / "perch-panel"
    src = Path(__file__).resolve().with_name("perch-panel")
    check(
        not src.is_symlink()
        and src.is_file()
        and root not in src.parents
        and hashlib.sha256(src.read_bytes()).hexdigest() == a.sha256,
        "请核对新版程序路径和摘要",
    )
    check(len(base64.b64decode(a.publisher, validate=True)) == 32, "公钥长度错误")
    clean = {k: v for k, v in os.environ.items() if not k.startswith("PERCH_")}
    check(
        subprocess.check_output([src, "--fleet-publisher"], env=clean, text=True).strip() == a.publisher,
        "内置发布者与预期不符",
    )
    port = inspect_install(root, unit)
    check(service("is-active") == "active", "请先核对旧服务是否健康")
    print("管理中心" if port else "Agent", "检查通过。迁移会中断管理，请先等待任务结束并保留救援入口。")
    if not a.apply or input("确认已核对兼容性、备份及空闲状态，输入 MIGRATE ").strip() != "MIGRATE":
        return
    backup = Path(tempfile.mkdtemp(prefix="perch-before-updates-", dir=Path.home()))
    print("私密备份位置", backup)
    service("stop")
    replaced = False
    try:
        check(inspect_install(root, unit) == port, "安装状态已变化")
        shutil.copytree(root, backup / "state", symlinks=True)
        shutil.copy2(unit, backup / "perch-fleet.service")
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            candidate = Path(tmp) / "new"
            shutil.copyfile(src, candidate)
            candidate.chmod(0o700)
            check(hashlib.sha256(candidate.read_bytes()).hexdigest() == a.sha256, "复制校验失败")
            os.replace(candidate, dst)
            replaced = True
        service("start")
        time.sleep(3)
        check(service("is-active") == "active", "启动失败")
        if port:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            conn.request("GET", "/login")
            response = conn.getresponse()
            check(response.status == 200 and b'name="token"' in response.read(), "登录页未就绪")
            conn.close()
    except BaseException:
        if replaced:
            service("stop")
            with tempfile.TemporaryDirectory(dir=root) as tmp:
                old = Path(tmp) / "old"
                shutil.copy2(backup / "state/perch-panel", old)
                os.replace(old, dst)
        service("start")
        raise
    print("已切换程序。请登录更新中心核对版本和 Agent 重连，保留离线备份。")


if __name__ == "__main__":
    main()
