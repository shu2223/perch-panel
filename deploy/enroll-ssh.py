"""Linux center helper. No SSH credentials in argv, environment, output or persistent files."""
import base64
import hashlib
import json
import os
import subprocess
import sys


def memory(data, mode=0o600):
    fd = os.memfd_create("perch")
    os.fchmod(fd, mode)
    os.write(fd, data.encode())
    os.lseek(fd, 0, 0)
    return f"/proc/{os.getpid()}/fd/{fd}"


def scan(host, port):
    run = subprocess.run(["/usr/bin/ssh-keyscan", "-T", "6", "-p", port, "-t", "ed25519", host],
                         timeout=12, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    for line in run.stdout.splitlines():
        parts = line.split()
        if len(parts) == 3 and parts[1] == b"ssh-ed25519":
            key = base64.b64decode(parts[2], validate=True)
            if len(key) == 51 and key[:19] == b"\0\0\0\x0bssh-ed25519\0\0\0 ":
                fingerprint = base64.b64encode(hashlib.sha256(key).digest()).decode().rstrip("=")
                return "SHA256:" + fingerprint, parts[2].decode()
    sys.exit(10)


def main(d):
    host, port = d["host"], d["port"]
    fingerprint, key = scan(host, port)
    if d["op"] == "scan":
        print(fingerprint)
        return
    if d["fingerprint"] != fingerprint:
        sys.exit(11)
    # An isolated alias prevents trust in ambient user keys or system known_hosts.
    known = memory("perch-target ssh-ed25519 " + key + "\n")
    env = {"PATH":"/usr/bin:/bin", "LC_ALL":"C"}
    ssh = ["/usr/bin/ssh", "-F", "/dev/null", "-T", "-p", port, "-l", d["user"],
           "-oHostKeyAlias=perch-target", "-oUserKnownHostsFile="+known, "-oGlobalKnownHostsFile=/dev/null",
           "-oStrictHostKeyChecking=yes", "-oHostKeyAlgorithms=ssh-ed25519", "-oUpdateHostKeys=no",
           "-oConnectTimeout=12", "-oNumberOfPasswordPrompts=1", "-oIdentitiesOnly=yes", "-oIdentityAgent=none"]
    if d["auth"] == "key":
        ssh += ["-oBatchMode=yes", "-oPreferredAuthentications=publickey", "-i", memory(d["secret"].strip()+"\n")]
    else:
        password = memory(d["secret"]+"\n")
        env.update(SSH_ASKPASS_REQUIRE="force", DISPLAY="perch",
                   SSH_ASKPASS=memory("#!/bin/sh\nexec /bin/cat "+password+"\n", 0o700))
        ssh += ["-oPreferredAuthentications=password", "-oPubkeyAuthentication=no"]
    remote = d["launcher"]
    if d["user"] != "root":
        remote = "sudo -n -- " + remote
    run = subprocess.run(ssh + [host, remote], env=env, input=(d["payload"]+"\n").encode(),
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=240)
    sys.exit(run.returncode if run.returncode in (0, 21, 22, 23, 24, 25, 255, 127) else 12)


if __name__ == "__main__":
    try:
        main(json.load(sys.stdin))
    except subprocess.TimeoutExpired:
        sys.exit(13)
    except (ValueError, OSError, KeyError):
        sys.exit(14)
