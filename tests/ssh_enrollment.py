"""Exercise the enrollment helper against OpenSSH public keys without network access."""
import base64
import io
import json
import os
import pathlib
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch, MagicMock


HELPER = pathlib.Path(__file__).resolve().parents[1] / "deploy/enroll-ssh.py"
REAL_RUN = subprocess.run


def host_key(kind, bits):
    with tempfile.TemporaryDirectory() as tmp:
        path = pathlib.Path(tmp) / "host"
        REAL_RUN(["ssh-keygen", "-q", "-N", "", "-f", str(path), "-t", kind, "-b", str(bits)], check=True)
        public = path.with_suffix(".pub").read_bytes().split()
        fingerprint = REAL_RUN(["ssh-keygen", "-lf", str(path) + ".pub", "-E", "sha256"],
                               capture_output=True, check=True).stdout.split()[1].decode()
        return b"192.0.2.1 " + b" ".join(public[:2]) + b"\n", fingerprint


def invoke(lines, **fields):
    def run(args, **kwargs):
        if args[0] == "/usr/bin/ssh-keyscan":
            types = args[args.index("-t") + 1].split(",")
            data = b"".join(line for kind, line in lines if kind in types)
            return subprocess.CompletedProcess(args, 0 if data else 1, stdout=data, stderr=b"")
        if args[0] == "/usr/bin/ssh-keygen":
            return REAL_RUN(["ssh-keygen", *args[1:]], **kwargs)
        raise AssertionError("unexpected SSH authentication")
    data = dict(host="192.0.2.1", port="22", op="scan")
    data.update(fields)
    with patch("subprocess.run", run), patch.object(sys, "stdin", io.StringIO(json.dumps(data))), \
            patch.object(sys, "stdout", io.StringIO()) as output:
        try:
            runpy.run_path(str(HELPER), run_name="__main__")
        except SystemExit as e:
            return e.code, output.getvalue()
        return 0, json.loads(output.getvalue())


class Pairing(unittest.TestCase):
    def test_direct_endpoint_or_bad_certificate_never_creates_a_tunnel(self):
        line, fingerprint = host_key("ed25519", 256)
        for status in (0, 23, 27, 28, 255):
            calls = []
            def run(args, **kwargs):
                if args[0] == "/usr/bin/ssh-keyscan":
                    return subprocess.CompletedProcess(args, 0, stdout=line)
                if args[0] == "/usr/bin/ssh-keygen":
                    return REAL_RUN(["ssh-keygen", *args[1:]], **kwargs)
                self.assertEqual(args[0], "/usr/bin/ssh")
                self.assertNotIn("login-secret", str(args))
                self.assertNotIn("login-secret", str(kwargs["env"]))
                calls.append(kwargs["input"])
                return subprocess.CompletedProcess(args, status)
            with tempfile.TemporaryDirectory() as tmp:
                folder = pathlib.Path(tmp)/"tunnels"
                request = dict(op="install", host="192.0.2.1", port="22", user="root",
                               auth="key", secret="login-secret", payload="single-use",
                               fingerprint=fingerprint, launcher="setup", tunnel=str(folder),
                               job="a"*64)
                helper = runpy.run_path(str(HELPER))
                with patch("subprocess.run", run), patch.dict(helper["main"].__globals__, {"memory": lambda *args: "/fd"}), \
                        patch("os.pipe2", lambda flags: os.pipe(), create=True), patch("os.O_NONBLOCK", 0, create=True), \
                        self.assertRaises(SystemExit) as result:
                    helper["main"](request)
                self.assertEqual(result.exception.code, status)
                self.assertEqual(calls, [b"single-use\n"])
                self.assertFalse(folder.exists())

    def test_connection_or_pin_failure_before_authorization(self):
        config = {"address": "127.0.0.1:9443", "pin": "wrong", "code": "unused"}
        payload = base64.b64encode(json.dumps(config).encode()).decode()
        for code in (26, 27):
            context = MagicMock()
            channel = context.wrap_socket.return_value.__enter__.return_value
            channel.getpeercert.return_value = b"untrusted"
            with patch("os.geteuid", return_value=0, create=True), patch("os.path.lexists", return_value=False), \
                    patch("ssl.SSLContext", return_value=context), patch("socket.create_connection") as connect, \
                    patch.object(sys, "stdin", io.StringIO(payload)), patch.object(sys, "stderr", io.StringIO()):
                if code == 26:
                    connect.side_effect = ConnectionRefusedError
                with self.assertRaises(SystemExit) as result:
                    runpy.run_path(str(HELPER.with_name("enroll.py")), run_name="__main__")
                self.assertEqual(result.exception.code, code)
                channel.sendall.assert_not_called()


class Scan(unittest.TestCase):
    def test_all_types_and_changed_selection(self):
        rsa, rfp = host_key("rsa", 2048)
        ed, efp = host_key("ed25519", 256)
        for bits in (256, 384, 521):
            ec, cfp = host_key("ecdsa", bits)
            lines = [("rsa", rsa), ("ecdsa", ec), ("ed25519", ed)]
            code, result = invoke(lines)
            self.assertEqual(code, 0)
            self.assertEqual([k["fingerprint"] for k in result], [efp, cfp, rfp])
            self.assertEqual(result[1]["algorithm"], "ecdsa-sha2-nistp" + str(bits))
            self.assertEqual(invoke(lines[::2], op="install", fingerprint=cfp), (11, ""))

    def test_invalid_or_weak(self):
        weak, _ = host_key("rsa", 1024)
        self.assertEqual(invoke([]), (10, ""))
        self.assertEqual(invoke([("rsa", weak), ("rsa", b"host ssh-rsa AAAA\n"),
                                 ("ecdsa", b"host ssh-dss AAAA\n")]), (16, ""))

    def test_rsa_only(self):
        key, fp = host_key("rsa", 3072)
        code, result = invoke([("rsa", key)])
        self.assertEqual(code, 0, "RSA-only host produced no SSH fingerprint")
        self.assertEqual(result, [{"algorithm": "ssh-rsa", "bits": 3072, "fingerprint": fp}])


if __name__ == "__main__":
    unittest.main()
