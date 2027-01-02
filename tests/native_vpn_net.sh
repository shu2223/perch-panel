#!/bin/bash
set -eu
# Use only on a clean disposable guest. Discard the entire image after testing.
test "${PERCH_DISPOSABLE_VM:-}" = 1
test "$(systemd-detect-virt)" = qemu
test ! -e /etc/netns/simclient
test ! -e /var/lib/perch-aerop31
for n in simwan simclient; do
 ip netns add "$n"
 ip link add "${n}0" type veth peer name eth1 netns "$n"
 ip link set "${n}0" up
 ip -n "$n" link set lo up
 ip -n "$n" link set eth1 up
done
ip addr add 9.8.7.6/30 dev simwan0
ip -n simwan addr add 9.8.7.5/30 dev eth1
ip -n simwan addr add 1.1.1.1/32 dev lo
ip route add 1.1.1.1/32 via 9.8.7.5
ip addr add 172.27.28.1/30 dev simclient0
ip -n simclient addr add 172.27.28.2/30 dev eth1
ip -n simclient route add default via 172.27.28.1
mkdir -p /etc/netns/simclient
echo nameserver 1.1.1.1 >/etc/netns/simclient/resolv.conf
