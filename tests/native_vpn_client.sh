#!/bin/bash
set -eu
# Run only in the disposable test image configured by native_vpn_net.sh.
test "${PERCH_DISPOSABLE_VM:-}" = 1
cd "$1"
test "$(ip -n simwan -o -4 addr show dev lo | grep -c '1.1.1.1/32')" = 1
test "$(ip -4 route get 1.1.1.1 | grep -c simwan0)" = 1
ip netns exec simwan python3 -u -c 'import socket
s=socket.socket()
s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
s.bind(("1.1.1.1",8080));s.listen(1)
s.settimeout(60)
c,addr=s.accept()
assert addr[0]=="9.8.7.6",addr
c.sendall(b"exit-confirmed")
c.close()' &
wan=$!
ip netns exec simclient bash -ec '
mount --make-rprivate /
tmp=$(mktemp -d "$PWD/etc.XXXXXX")
cp -a /etc/. "$tmp"
unlink "$tmp/resolv.conf"
touch "$tmp/resolv.conf"
mount --bind "$tmp" /etc
mount --bind /etc/netns/simclient/resolv.conf /etc/resolv.conf
exec "$PERCH_VM_TEST_CLIENT" run p3.toml --duration 55
'  > ./client.log 2>&1 &
client=$!
trap 'kill -TERM $client $wan 2>/dev/null || true' EXIT
for i in {1..80}; do
 if ip -n simclient route get 1.1.1.1 | grep -q ap30; then break; fi
 sleep .4
done
ip -n simclient route get 1.1.1.1 | grep ap30
ip netns exec simclient python3 -c 'import socket
s=socket.create_connection(("1.1.1.1",8080),10)
assert s.recv(30)==b"exit-confirmed"
print("TUN-NAT-DATA-PASS")'
wait "$wan"
echo client-ready
read -t 35 -r continue_after_status
kill -TERM "$client"
wait "$client" || true
sleep 3
test ! -e /sys/class/net/ap31
test ! -e /run/aerop3_link_ap31
echo NETWORK-RESTORED
