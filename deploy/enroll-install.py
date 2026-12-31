"""Sent by the pinned center over the fleet TLS stream."""
import platform
import pwd
import subprocess
import tempfile
import tarfile
import urllib.request
from pathlib import Path


def fail(code):
    reason = {
        22: "需要带 systemd 的 Ubuntu（x86_64 或 ARM64）。",
        23: "检测到已有 Perch 服务或数据，未覆盖。请检查原服务和迁移说明。",
        24: "安装包下载或版本校验失败，请检查 GitHub 连接和对应架构的发行包。",
        25: "服务安装或自检失败，请检查 journalctl -u perch-agent 及 /var/lib/perch-agent。",
    }
    print(reason[code], file=sys.stderr)
    sys.exit(code)


def download(folder, version, arch):
    name = f"perch-panel-{version}-linux-{arch}"
    url = f"https://github.com/shu2223/perch-panel/releases/download/v{version}/"

    def fetch(filename, limit):
        with urllib.request.urlopen(url + filename, timeout=45) as response:
            if not response.geturl().startswith("https://"):
                stop("下载连接不安全。")
            data = response.read(limit + 1)
            if len(data) > limit:
                stop("安装包超出限制。")
            return data

    archive = name + ".tar.gz"
    sums = fetch("SHA256SUMS", 65536).decode().splitlines()
    data = fetch(archive, 128 << 20)
    if [s.split()[0] for s in sums if len(s.split()) == 2 and s.split()[1] == archive] != [hashlib.sha256(data).hexdigest()]:
        stop("安装包校验失败。")
    path = folder / archive
    path.write_bytes(data)
    with tarfile.open(path, "r:gz") as tar:
        exe = tar.getmember(name + "/perch-panel")
        if not exe.isfile() or not 0 < exe.size <= 128 << 20:
            stop("无效的程序文件。")
        (folder / "perch-panel").write_bytes(tar.extractfile(exe).read())


def install():
    os.umask(0o077)
    os.environ["PATH"] = "/usr/sbin:/usr/bin:/sbin:/bin"
    arch = platform.machine()
    if arch not in ("aarch64", "x86_64") or "ID=ubuntu" not in Path("/etc/os-release").read_text().splitlines() or not Path("/run/systemd/system").is_dir():
        fail(22)
    if any(os.path.lexists(p) for p in ("/etc/systemd/system/perch-agent.service", "/etc/systemd/system/perch-fleet.service", "/var/lib/perch-agent/current")):
        fail(23)
    for account in pwd.getpwall():
        if account.pw_uid == 0 or 1000 <= account.pw_uid < 65534:
            home = Path(account.pw_dir)
            if any(os.path.lexists(home / path) for path in (
                    ".config/systemd/user/perch-fleet.service", ".local/share/perch-fleet/fleet.sqlite",
                    ".config/systemd/user/perch-panel.service")):
                fail(23)
    with tempfile.TemporaryDirectory(prefix="perch-", dir="/var/tmp") as dirname:
        folder = Path(dirname)
        binary = folder / "perch-panel"
        if package["native"]:
            remaining = int.from_bytes(src.read(8), "big")
            if not 0 < remaining <= 256 << 20:
                stop("程序大小异常。")
            with binary.open("xb") as out:
                while remaining:
                    chunk = src.read(min(131072, remaining))
                    if not chunk:
                        stop("传输中断。")
                    remaining -= out.write(chunk)
        else:
            try:
                download(folder, package["version"], arch)
            except (OSError, ValueError, KeyError, tarfile.TarError):
                fail(24)
        binary.chmod(0o700)
        if subprocess.check_output([binary, "--version"], text=True).strip() != "perch-panel " + package["version"]:
            fail(24)
        helper = folder / "agent-access.py"
        helper.write_text(package["helper"])
        (folder / "docker-read.py").write_text(package["reader"])
        result = subprocess.run(["/usr/bin/python3", "-I", helper, package["level"], "--install", "--enroll"],
                                input=json.dumps(package["ticket"])+"\n", text=True)
        if result.returncode:
            fail(25)
        print("服务已启动，请在面板查看连接和采样结果。")


install()
