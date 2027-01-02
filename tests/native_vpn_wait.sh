#!/bin/bash
# In a disposable QEMU guest only. Leave routes working while network-online is pending.
set -euo pipefail
test "${PERCH_DISPOSABLE_VM:-}" = 1
test "$(id -u)" = 0
test "$(systemd-detect-virt)" = qemu
test ! -e /var/lib/perch-aerop31
test ! -e /etc/systemd/system/perch-aerop31.service
test ! -e /var/run/docker.sock
ip -4 route get 1.1.1.1 >/dev/null
command -v nft >/dev/null
test -x "$1"
bin=$(realpath "$1")
cd "$(dirname "$0")"
waiter=/run/systemd/system/perch-lab-delay.service
drop=/run/systemd/system/network-online.target.d
test ! -e "$waiter"
test ! -e "$drop/perch-lab.conf"
mkdir -p "$drop"
cleanup() {
    systemctl stop perch-lab-delay.service || true
    rm -f "$drop/perch-lab.conf" "$waiter"
    systemctl daemon-reload
    systemctl start --no-block network-online.target
}
trap cleanup EXIT
cat > "$waiter" <<'EOF'
[Unit]
Description=Simulate slow network readiness
[Service]
Type=oneshot
ExecStart=/bin/sleep 600
TimeoutStartSec=620
EOF
cat > "$drop/perch-lab.conf" <<'EOF'
[Unit]
Wants=perch-lab-delay.service
After=perch-lab-delay.service
EOF
systemctl daemon-reload
systemctl stop network-online.target
systemctl start --no-block network-online.target
pending() {
    systemctl list-jobs --no-pager --no-legend | grep -E 'network-online.target +start +waiting'
    ip -4 route get 1.1.1.1 >/dev/null
}
pending
PERCH_VM_PENDING_NETWORK=1 python3 -Bu native_vpn.py "$bin"
pending
echo NETWORK-ONLINE-PENDING-PASS
