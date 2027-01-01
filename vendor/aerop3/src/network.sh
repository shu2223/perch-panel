# Embedded Linux network lifecycle. Inputs are typed and validated by Config.
set -eu
umask 077
dev=$P3_DEV
table=aerop3_${P3_PHASE}_$dev
state=/run/$table
routes=$P3_ROUTES
if [ "$P3_MODE" = full ]; then routes="0.0.0.0/0 ::/0"; fi
family() { case "$1" in *:*) echo -6;; *) echo -4;; esac; }
cleanup() {
    set +e
    failed=0
    if [ -f "$state/resolved" ]; then resolvectl revert "$dev" || failed=1; fi
    if [ -f "$state/dns" ]; then
        if cmp -s /etc/resolv.conf "$state/generated"; then
            cat "$state/dns" >/etc/resolv.conf || failed=1
        else
            echo "resolver changed externally, saved original in $state" >&2
            failed=1
        fi
    fi
    for key in ip4 ip6 ra; do
        if [ -f "$state/$key" ]; then
            read -r file old <"$state/$key"
            echo "$old" >"$file" || failed=1
        fi
    done
    if [ -f "$state/v6" ]; then ip -6 rule del priority 10831 lookup 51883 || failed=1; fi
    if [ -f "$state/v4" ]; then ip -4 rule del priority 10831 lookup 51883 || failed=1; fi
    if [ -f "$state/peer" ]; then ip -4 rule del priority 10830 to "$P3_PEER/32" lookup main || failed=1; fi
    if [ -f "$state/nft" ]; then nft delete table inet "$table" || failed=1; fi
    if [ "$failed" = 0 ]; then rm -f "$state"/*; rmdir "$state"; fi
    return "$failed"
}
if [ "$P3_ACTION" = down ]; then
    test "$(cat "$state/owner")" = "$P3_PID"
    cleanup
    exit $?
fi
mkdir "$state"
trap 'cleanup' EXIT
echo "$P3_PID" >"$state/owner"
set_flag() {
    old=$(cat "$2")
    if [ "$old" != "$3" ]; then
        echo "$2 $old" >"$state/$1"
        echo "$3" >"$2"
    fi
}
if [ "$P3_PHASE" = guard ]; then
    # Refuse to hijack another policy routing table.
    for af in -4 -6; do
        if ip "$af" rule show | grep -Eq '^(10830|10831):|lookup 51883($| )' ||
           [ -n "$(ip "$af" route show table 51883 2>/dev/null || true)" ]; then
            echo "routing table 51883 or priority 10830-10831 in use" >&2; exit 1
        fi
    done
    {
        echo "create table inet $table"
        echo "add chain inet $table guard { type filter hook output priority -10; policy accept; }"
        rule() { echo "add rule inet $table guard $*"; }
        rule "oifname { \"lo\", \"$dev\" } accept"
        rule "ip daddr $P3_PEER meta l4proto { tcp, udp } th dport $P3_PORT accept"
        rule "meta l4proto { tcp, udp } th dport { 53, 853 } drop"
        if [ "$P3_MODE" = full ]; then
            rule "icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert, nd-router-solicit } accept"
            rule "udp sport 68 udp dport 67 accept"
            rule "udp sport 546 udp dport 547 accept"
            rule "counter drop"
        else
            for net in $routes; do
                case "$net" in *:*) af=ip6;; *) af=ip;; esac
                rule "$af daddr $net counter drop"
            done
        fi
    } >"$state/rules"
    nft -f "$state/rules"
    touch "$state/nft"
    ip -4 rule add priority 10830 to "$P3_PEER/32" lookup main
    touch "$state/peer"
    ip -4 rule add priority 10831 lookup 51883
    touch "$state/v4"
    ip -6 rule add priority 10831 lookup 51883
    touch "$state/v6"
elif [ "$P3_MODE" = gateway ]; then
    uplink() { ip "$1" route get "$2" 2>/dev/null | awk 'NR==1 {for(i=1;i<NF;i++) if($i=="dev") print $(i+1)}'; }
    wan4=$(uplink -4 1.1.1.1)
    wan6=$(uplink -6 2606:4700:4700::1111)
    case "$wan4$wan6" in *[!a-zA-Z0-9_.-]*) exit 1;; esac
    test -n "$wan4" && test "$wan4" != "$dev" || { echo 'missing IPv4 uplink' >&2; exit 1; }
    {
        echo "create table inet $table"
        echo "add chain inet $table input { type filter hook input priority -10; policy accept; }"
        echo "add rule inet $table input iifname \"$dev\" drop"
        echo "add chain inet $table forward { type filter hook forward priority -10; policy accept; }"
        echo "add chain inet $table nat { type nat hook postrouting priority srcnat; policy accept; }"
        fwd() { echo "add rule inet $table forward $*"; }
        family_rules() {
            fwd "iifname \"$dev\" oifname \"$2\" $1 saddr $3 ct state { new, established, related } counter accept"
            fwd "iifname \"$2\" oifname \"$dev\" $1 daddr $3 ct state { established, related } counter accept"
            echo "add rule inet $table nat oifname \"$2\" $1 saddr $3 counter masquerade"
        }
        family_rules ip "$wan4" "$P3_CLIENT4"
        if [ -n "$wan6" ]; then family_rules ip6 "$wan6" "$P3_CLIENT6"; fi
        fwd "iifname \"$dev\" drop"
        fwd "oifname \"$dev\" drop"
        if [ "$(cat /proc/sys/net/ipv4/ip_forward)" = 0 ]; then fwd "meta nfproto ipv4 drop"; fi
        if [ -n "$wan6" ] && [ "$(cat /proc/sys/net/ipv6/conf/all/forwarding)" = 0 ]; then fwd "meta nfproto ipv6 drop"; fi
    } >"$state/rules"
    nft -f "$state/rules"
    touch "$state/nft"
    set_flag ip4 /proc/sys/net/ipv4/ip_forward 1
    if [ -n "$wan6" ]; then
        ra=/proc/sys/net/ipv6/conf/$wan6/accept_ra
        if [ "$(cat "$ra")" = 1 ]; then set_flag ra "$ra" 2; fi
        set_flag ip6 /proc/sys/net/ipv6/conf/all/forwarding 1
    fi
else
    for net in $routes; do ip "$(family "$net")" route add "$net" dev "$dev" table 51883; done
    isolated=0
    if [ "$(readlink /proc/self/ns/net)" != "$(readlink /proc/1/ns/net)" ]; then
        isolated=1
        grep -q ' /etc/resolv.conf ' /proc/self/mountinfo || { echo 'private netns requires its own resolv.conf mount' >&2; exit 1; }
    fi
    if [ "$isolated" = 0 ] && command -v resolvectl >/dev/null && resolvectl status >/dev/null 2>&1; then
        touch "$state/resolved"
        resolvectl dns "$dev" $P3_DNS
        resolvectl domain "$dev" '~.'
        resolvectl flush-caches
    else
        test -f /etc/resolv.conf && test ! -L /etc/resolv.conf || { echo 'need systemd-resolved or a regular resolv.conf' >&2; exit 1; }
        for dns in $P3_DNS; do echo "nameserver $dns"; done >"$state/generated"
        cp /etc/resolv.conf "$state/dns"
        cat "$state/generated" >/etc/resolv.conf
    fi
fi
trap - EXIT
