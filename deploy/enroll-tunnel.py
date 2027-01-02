"""Run under the verified administrative SSH connection only on unreachable centers."""
import fcntl
import json
import os
import pathlib
import pwd
import re
import socket
import subprocess
import sys

HOME = pathlib.Path("/var/lib/perch-tunnel")
USER = "perch-tunnel"
SHELL = HOME / "hold"
KEYS = HOME / ".ssh" / "authorized_keys"

# A locked, unprivileged system account with a fixed login program. SSH keepalives
# detect a lost VPS. This independent deadline also covers a lost center / NAT.
HOLD = "__HOLD__"


def trusted_dir(path):
    path.mkdir(mode=0o755, exist_ok=True)
    if path.is_symlink() or not path.is_dir() or path.stat().st_uid or path.stat().st_mode & 0o022:
        sys.exit(31)


def setup(job, public):
    if not re.fullmatch("[0-9a-f]{64}", job) or not re.fullmatch("ssh-ed25519 [A-Za-z0-9+/=]+", public):
        sys.exit(31)
    if os.geteuid() or not pathlib.Path("/run/systemd/system").is_dir() or \
            "ID=ubuntu" not in pathlib.Path("/etc/os-release").read_text().splitlines() or \
            os.uname().machine not in ("x86_64", "aarch64"):
        sys.exit(22)
    if any(os.path.lexists(p) for p in ("/var/lib/perch-agent/current", "/etc/systemd/system/perch-agent.service",
                                       "/etc/systemd/system/perch-fleet.service")):
        sys.exit(23)
    os.umask(0o022)
    with open("/run/perch-tunnel.lock", "a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            account = pwd.getpwnam(USER)
        except KeyError:
            account = None
        if not HOME.exists() and not account:
            trusted_dir(HOME)
            with SHELL.open("x") as out:
                out.write(HOLD)
            SHELL.chmod(0o755)
        trusted_dir(HOME)
        if SHELL.is_symlink() or SHELL.stat().st_uid or SHELL.stat().st_mode & 0o022 or SHELL.read_text() != HOLD:
            sys.exit(31)
        if not account:
            subprocess.run(["/usr/sbin/useradd", "--system", "--no-create-home", "--user-group",
                            "--home-dir", str(HOME), "--shell", str(SHELL), USER], check=True)
            account = pwd.getpwnam(USER)
        if account.pw_dir != str(HOME) or account.pw_shell != str(SHELL) or account.pw_uid == 0:
            sys.exit(31)
        runtime = HOME / "run"
        if not os.path.lexists(runtime):
            runtime.mkdir(mode=0o700)
            os.chown(runtime, account.pw_uid, account.pw_gid)
        if runtime.is_symlink() or not runtime.is_dir() or runtime.stat().st_uid != account.pw_uid or runtime.stat().st_mode & 0o077:
            sys.exit(31)
        peer = os.environ.get("SSH_CONNECTION", "").split()
        match = "user=" + USER
        if len(peer) == 4:
            match += f",addr={peer[0]},host={peer[0]},laddr={peer[2]},lport={peer[3]}"
        rules = subprocess.check_output(["/usr/sbin/sshd", "-T", "-C", match], text=True).splitlines()
        if "disableforwarding yes" in rules or not any(
                r in rules for r in ("allowstreamlocalforwarding yes", "allowstreamlocalforwarding remote",
                                     "allowstreamlocalforwarding all")):
            sys.exit(32)
        trusted_dir(KEYS.parent)
        if os.path.lexists(KEYS):
            if KEYS.is_symlink() or not KEYS.is_file() or KEYS.stat().st_uid != account.pw_uid or KEYS.stat().st_nlink != 1:
                sys.exit(31)
            if KEYS.stat().st_size:
                sys.exit(33)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        # The reverse endpoint is a private Unix socket. Neither direction
        # needs TCP forwarding. Constrain key-level TCP destinations to port 1.
        entry = (f'restrict,port-forwarding,permitlisten="127.0.0.1:1",'
                 f'permitopen="127.0.0.1:1",command="hold" {public} {port} {job}\n')
        tmp = KEYS.with_name(job)
        with tmp.open("x") as out:
            out.write(entry)
        tmp.chmod(0o600)
        os.chown(tmp, account.pw_uid, account.pw_gid)
        tmp.replace(KEYS)
        print(port)


def undo(job):
    if re.fullmatch("[0-9a-f]{64}", job) and not KEYS.is_symlink() and KEYS.is_file():
        with open("/run/perch-tunnel.lock", "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            if KEYS.read_text().endswith(" " + job + "\n"):
                KEYS.unlink()


try:
    request = json.load(sys.stdin)
    if request.get("undo"):
        undo(request["job"])
    else:
        setup(request["job"], request["key"])
except (OSError, ValueError, subprocess.SubprocessError, KeyError):
    sys.exit(31)
