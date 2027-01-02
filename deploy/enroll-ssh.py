"""Linux center helper. No SSH credentials in argv, environment, output or persistent files."""
import json
import os
import re
import subprocess
import sys


def memory(data, mode=0o600):
    fd = os.memfd_create("perch")
    os.fchmod(fd, mode)
    os.write(fd, data.encode())
    os.lseek(fd, 0, 0)
    return f"/proc/{os.getpid()}/fd/{fd}"


# RSA's public-key encoding remains ssh-rsa even for SHA-2 signatures (RFC 8332).
ALGORITHMS = {
    "ssh-ed25519": "ssh-ed25519",
    "ecdsa-sha2-nistp256": "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384": "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521": "ecdsa-sha2-nistp521",
    "ssh-rsa": "rsa-sha2-512,rsa-sha2-256",
}


def scan(host, port):
    try:
        run = subprocess.run(["/usr/bin/ssh-keyscan", "-T", "6", "-p", port, "-t", "ed25519,ecdsa,rsa", host],
                             timeout=12, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        sys.exit(15)
    keys = {}
    for line in run.stdout.splitlines():
        parts = line.split()
        if len(parts) != 3 or not line.isascii() or not re.fullmatch(rb"[A-Za-z0-9+/]+={0,2}", parts[2]):
            continue
        algorithm = parts[1].decode()
        if algorithm not in ALGORITHMS:
            continue
        # Let OpenSSH parse and validate the wire key, including curve and RSA size.
        public = b" ".join(parts[1:]) + b"\n"
        check = subprocess.run(["/usr/bin/ssh-keygen", "-E", "sha256", "-lf", "-"], input=public,
                               timeout=5, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        fields = check.stdout.split()
        if check.returncode or len(fields) < 2 or not fields[0].isdigit() or not re.fullmatch(
                rb"SHA256:[A-Za-z0-9+/]{43}", fields[1]):
            continue
        bits = int(fields[0])
        if algorithm == "ssh-rsa" and bits < 2048:
            continue
        keys[fields[1].decode()] = (algorithm, bits, public.decode())
    if not keys:
        sys.exit(16 if run.stdout.strip() else 10)
    return keys


def main(d):
    host, port = d["host"], d["port"]
    keys = scan(host, port)
    if d["op"] == "scan":
        print(json.dumps([dict(algorithm=a, bits=b, fingerprint=fp)
                          for fp, (a, b, _) in sorted(keys.items(), key=lambda k: list(ALGORITHMS).index(k[1][0]))]))
        return
    if d["op"] != "install" or d["fingerprint"] not in keys:
        sys.exit(11)
    algorithm, _, public = keys[d["fingerprint"]]
    # An isolated alias prevents trust in ambient user keys or system known_hosts.
    known = memory("perch-target " + public)
    env = {"PATH":"/usr/bin:/bin", "LC_ALL":"C"}
    ssh = ["/usr/bin/ssh", "-F", "/dev/null", "-T", "-p", port, "-l", d["user"],
           "-oHostKeyAlias=perch-target", "-oUserKnownHostsFile="+known, "-oGlobalKnownHostsFile=/dev/null",
           "-oStrictHostKeyChecking=yes", "-oHostKeyAlgorithms=" + ALGORITHMS[algorithm], "-oUpdateHostKeys=no",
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
    # Keep only a bounded prefix of diagnostics in memory. Never forward raw output.
    reader, writer = os.pipe2(os.O_NONBLOCK)
    with os.fdopen(reader, "rb") as errors:
        with os.fdopen(writer, "wb") as sink:
            run = subprocess.run(ssh + [host, remote], env=env, input=(d["payload"]+"\n").encode(),
                                 stdout=subprocess.DEVNULL, stderr=sink, timeout=240)
        diagnostic = errors.read(16384) or b""
    if run.returncode == 255:
        if b"Host key verification failed" in diagnostic or b"HOST IDENTIFICATION HAS CHANGED" in diagnostic:
            sys.exit(11)
        if b"no matching" in diagnostic:
            sys.exit(17)
        if b"Permission denied" in diagnostic or b"Load key " in diagnostic:
            sys.exit(18)
    if run.returncode == 1 and d["user"] != "root" and b"sudo:" in diagnostic:
        sys.exit(19)
    sys.exit(run.returncode if run.returncode in (0, 22, 23, 24, 25, 26, 27, 28, 255, 127) else 12)


if __name__ == "__main__":
    try:
        main(json.load(sys.stdin))
    except subprocess.TimeoutExpired:
        sys.exit(13)
    except (ValueError, OSError, KeyError):
        sys.exit(14)
