#!/bin/sh
# What Debian's nft can say and Breenix does not do. Every line must fail, with
# the error that Linux gives without the module for it, and leave nothing: a
# rule that does nothing would be believed in. refused.txt is what this prints
# on Breenix (README.md).
export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin

n() {
	if out=$(nft "$@" 2>&1); then
		echo "TAKEN: $*"
	else
		echo "$*"
		printf '%s\n' "$out" | sed -n '/Error: /{s/^/    /p;q}'
	fi
}

nft flush ruleset
n 'add table bridge b'
n 'add table arp a'
n 'add table netdev d'
nft add table inet filter
n 'add chain inet filter mangle { type route hook output priority mangle; }'
n 'add chain inet filter ing { type filter hook ingress device lo priority 0; }'
for f in arp-filter bridge-filter ct_helpers ipv4-mangle ipv6-mangle load_balancing nat netdev-ingress secmark; do
	n -f "/usr/share/doc/nftables/examples/$f.nft"
done
nft flush ruleset
nft 'add table inet t; add chain inet t c { type filter hook input priority 0; }'
nft 'add table inet n; add chain inet n pre { type nat hook prerouting priority dstnat; }'
nft 'add chain inet n post { type nat hook postrouting priority srcnat; }'
n 'add map inet n to { type inet_service : ipv4_addr; }'
n 'add rule inet n pre dnat ip to tcp dport map { 80 : 1.1.1.1, 81 : 1.1.1.2 }'
n 'add rule inet n pre redirect to tcp dport map { 80 : 8080, 81 : 8081 }'
n 'add rule inet n pre dnat ip prefix to ip daddr map { 10.0.0.0/24 : 10.1.0.0/24 }'
n 'add rule inet n post snat ip prefix to 1.2.3.0/24'
nft delete table inet n
n 'add counter inet t x'
n 'add limit inet t l { rate 5/second }'
n 'add set inet t dyn { type ipv4_addr; flags dynamic, timeout; timeout 1m; }'
n 'add rule inet t c tcp dport 22 meter m { ip saddr limit rate 5/minute } accept'
n 'add set inet t cnt { type ipv4_addr; counter; elements = { 1.1.1.1 } }'
n 'add map inet t datas { type ipv4_addr : inet_service; elements = { 1.1.1.1 : 80 } }'
n 'add map inet t marks { type inet_service : mark; }'
n 'add set inet t cat { type ipv4_addr . inet_service; flags interval; elements = { 1.1.1.0/24 . 1-10 } }'
while IFS= read -r rule; do
	n add rule inet t c "$rule"
done <<'EOF'
queue
queue num 3 bypass
notrack
fib daddr type local accept
fib saddr . iif oif missing drop
osf name "Linux" accept
ct count over 5 drop
last
meta mark set 5
ct mark set 5
meta mark 5
ct mark 5
ct zone 5 accept
ct helper "ftp" accept
ct expiration 1m accept
ct original packets 5
ct l3proto ipv4 accept
ct original ip saddr 1.2.3.4 accept
ct original proto-dst 22 accept
ip ttl set 5
tcp option maxseg size 100 accept
tcp option maxseg size set 100
tcp option sack-perm exists accept
exthdr frag exists drop
exthdr hbh exists drop
ip option rr exists drop
rt mtu 1500 accept
meta time > 5 accept
meta hour 1-5 accept
meta day 1 accept
meta cgroup 5 accept
meta random & 1 == 0 accept
numgen inc mod 2 vmap { 0 : accept, 1 : drop }
jhash ip saddr mod 2 0 accept
ether saddr 02:00:00:00:00:01 accept
vlan id 5 accept
meta skgid 5 accept
meta priority 5 accept
@ih,0,8 0x45 accept
@ll,0,8 0x45 accept
ether type arp accept
ip saddr . tcp dport { 1.1.1.0/24 . 1-5 } accept
meta mark set tcp dport map { 1 : 2 }
log level audit
log group 1 snaplen 5 queue-threshold 5
meta skuid 1000 accept
tproxy to :80
oif lo ct mark 5 drop
EOF
echo 'and what is left:'
nft list ruleset
nft flush ruleset
