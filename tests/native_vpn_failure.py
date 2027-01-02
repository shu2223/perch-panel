"""Exercise the adapter's deployment error and cleanup contract on a disposable QEMU guest."""
import json
import os
from pathlib import Path
import subprocess
import sys

if (
    not __debug__
    or os.environ.get("PERCH_DISPOSABLE_VM") != "1"
    or os.getuid() != 0
    or subprocess.check_output(["systemd-detect-virt"]).strip() != b"qemu"
):
    raise SystemExit("Requires a disposable QEMU guest and Python assertions")
root = Path("/var/lib/perch-aerop31")
unit = Path("/etc/systemd/system/perch-aerop31.service")
if root.exists() or unit.exists():
    raise SystemExit("Existing gateway")
# Point at this interpreter instead of the gateway. It rejects --aerop31-native
# before listening, exercising a real service failure without any credentials.
result = subprocess.run(
    [sys.executable, "-IB", sys.argv[1], "deploy", str(os.getpid())],
    input=json.dumps(dict(host="192.0.2.1", port=42000, server=[[0]] * 4, client={})),
    capture_output=True,
    text=True,
    check=True,
    timeout=150,
)
error = json.loads(result.stdout)["error"]
assert not root.exists() and not unit.exists()
assert "已清理本次节点" in error and "journalctl" in error, error
assert "退出" in error or "监听" in error, error
assert "Traceback" not in error and "secret.key" not in error
print("PASS gateway failure reason and cleanup")
