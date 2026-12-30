#!/bin/sh
# What Debian's nft prints, line for line, for a script of rules. Run it as
# root where the machine's rules may be thrown away, on Debian and on Breenix,
# and compare the two outputs: tools/firewall-suite/README.md.
#
# Each step prints its command, what the command printed, and its exit status.
export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin
dir=$(mktemp -d) || exit 1
trap 'rm -rf "$dir"' EXIT

# Without what differs between two runs: the machine counts its tables and the
# changes of its rules, and time goes on.
same() {
	sed -E 's/^((add |delete )?table .* # handle) [0-9]+$/\1 N/
		s/("table": \{"family": "[a-z0-9]+", "name": "[^"]*", "handle":) [0-9]+/\1 N/g
		s/(expires "?:? ?)[0-9a-z]+/\1N/g
		s/new generation [0-9]+ by process [0-9]+/new generation N by process N/'
}

n() {
	echo "\$ nft $*"
	nft "$@" >"$dir/said" 2>&1
	status=$?
	same <"$dir/said"
	echo "= $status"
}

# The rules on standard input, as one step of `nft -f`.
f() {
	echo "\$ nft -f: $1"
	cat >"$dir/rules"
	nft -f - <"$dir/rules" 2>&1 | sed 's/^/| /'
	nft -c -f - <"$dir/rules" >/dev/null 2>&1
	echo "check= $?"
}

# Take the whole list, and give it back: it must come out the same.
again() {
	nft -s list ruleset >"$dir/first"
	{ echo 'flush ruleset'; cat "$dir/first"; } >"$dir/both"
	nft -f "$dir/both"
	echo "again= $?"
	nft -s list ruleset | diff "$dir/first" - && echo same
}

echo '## tables'
n flush ruleset
n list ruleset
n list tables
n add table inet filter
n add table inet filter
n create table inet filter
n add table ip six
n add table nope
n list table nope
n delete table ip nope
n destroy table ip nope
n -a list ruleset
n -j list ruleset
n list tables
n list tables ip
n delete table nope
n delete table ip six
n list table inet other
n 'add table inet sleepy { flags dormant; comment "asleep"; }'
n list ruleset
n delete table inet sleepy
n list tables

echo '## chains'
n flush ruleset
n add table inet filter
n 'add chain inet filter input { type filter hook input priority 0; policy drop; }'
n 'add chain inet filter input { policy accept; }'
n 'add chain inet filter early { type filter hook input priority -5; }'
n 'add chain inet filter late { type filter hook input priority filter + 10; comment "after"; }'
n 'add chain inet filter raw { type filter hook output priority raw; }'
for f in workstation inet-filter ipv4-filter ipv6-filter; do
	n -f "/usr/share/doc/nftables/examples/$f.nft"
done
n -a list ruleset
again
n flush ruleset
n add table inet filter
n 'add chain inet filter input { type filter hook input priority 0; policy drop; }'
n 'add chain inet filter strange { type strange hook input priority 0; }'
n add chain inet filter plain
n add chain inet filter plain
n create chain inet filter plain
n add chain inet nope plain
n 'add chain inet filter plain { policy drop; }'
n 'add chain inet filter input { type filter hook output priority 0; }'
n 'add chain inet filter input { type filter hook input priority 5; }'
n rename chain inet filter plain other
n rename chain inet filter other input
n -a list ruleset
n list chains
n list chain inet filter other
n list chain inet filter gone
n delete chain inet filter gone
n destroy chain inet filter gone
n delete chain inet filter other
n -a list chains
n list hooks

echo '## rules and handles'
n flush ruleset
n add table inet filter
n 'add chain inet filter input { type filter hook input priority 0; }'
n add rule inet filter input tcp dport 22 accept
n add rule inet filter input tcp dport 80 accept
n insert rule inet filter input tcp dport 1 drop
n add rule inet filter input handle 2 tcp dport 23 accept
n insert rule inet filter input handle 3 tcp dport 24 accept
n add rule inet filter input index 1 udp dport 25 accept
n insert rule inet filter input index 1 udp dport 26 accept
n -a list ruleset
n replace rule inet filter input handle 3 tcp dport 81 counter accept
n -a list ruleset
n delete rule inet filter input handle 2
n delete rule inet filter input handle 99
n destroy rule inet filter input handle 99
n replace rule inet filter input handle 99 accept
n add rule inet filter input handle 99 accept
n insert rule inet filter input index 40 accept
n add rule inet filter gone accept
n add rule inet gone input accept
n add rule inet filter input jump gone
n -e -a add rule inet filter input udp dport 53 accept comment '"names"'
n -a list ruleset
n flush chain inet filter input
n -a list ruleset
n flush chain inet filter gone
n flush table inet filter
n flush table inet gone

echo '## one step'
f 'a step with a fault in its middle' <<'EOF'
add table inet whole
add chain inet whole a
add rule inet whole a accept
add rule inet whole gone accept
add chain inet whole b
EOF
n list ruleset
f 'two faults' <<'EOF'
add rule inet filter gone accept
add rule inet filter input accept
delete chain inet filter gone2
EOF
n list ruleset
f 'a fault of grammar' <<'EOF'
add table inet whole
add rule inet whole a acept
EOF
f 'made and unmade in one step' <<'EOF'
add table inet whole
add chain inet whole a
add rule inet whole a counter accept
delete table inet whole
add table inet whole
add chain inet whole b
add set inet whole s { type ipv4_addr; }
add element inet whole s { 1.1.1.1 }
delete set inet whole s
EOF
n -a list ruleset
n delete table inet whole

echo '## jumps'
f 'jumps' <<'EOF'
table inet filter {
	chain a { jump b; }
	chain b { goto c; }
	chain c { accept; }
}
EOF
n add rule inet filter input jump a
n add rule inet filter c jump a
n add rule inet filter c jump c
n add rule inet filter a jump input
n delete chain inet filter c
n delete chain inet filter input
n add rule inet filter input return
n add rule inet filter input continue
n list ruleset
again

echo '## sets'
f 'sets' <<'EOF'
flush ruleset
table inet filter {
	set ports { type inet_service; elements = { 80, 22, 443 } }
	set nets { type ipv4_addr; flags interval; elements = { 10.0.0.0/8, 192.168.0.0/16, 172.16.0.1-172.16.0.9 } }
	set six { type ipv6_addr; flags interval; elements = { 2001:db8::/32, fe80::1 } }
	set merged { type ipv4_addr; flags interval; auto-merge; elements = { 10.6.0.0/24, 10.6.1.0/24, 10.6.0.7 } }
	set slow { type ipv4_addr; timeout 1h; }
	set some { type ipv4_addr; flags timeout; elements = { 1.1.1.1 timeout 1h, 2.2.2.2 } }
	set fixed { type inet_service; flags constant; elements = { 1, 2 } }
	set small { type inet_service; size 2; }
	set words { type ipv4_addr; comment "what it is for"; elements = { 9.9.9.9 comment "nine" } }
	set of { typeof tcp dport; elements = { 7 } }
	set lots { type inet_service; flags interval; elements = { 1-100, 200, 300-65535 } }
	set both { type ipv4_addr . inet_service; elements = { 1.1.1.1 . 53, 2.2.2.2 . 80 } }
	set marks { type mark; elements = { 5 } }
	set eth { type ether_addr; elements = { 02:00:00:00:00:01 } }
	set proto { type inet_proto; elements = { tcp, udp } }
	set name { type ifname; elements = { "lo", "eth0" } }
	map verdicts { type inet_service : verdict; elements = { 22 : accept, 23 : drop, 24 : jump sub } }
	chain sub { }
	chain input {
		type filter hook input priority 0;
		tcp dport @ports accept
		ip saddr @nets accept
		ip saddr != @nets counter
		ip6 saddr @six accept
		tcp dport vmap @verdicts
		ip saddr . tcp dport @both accept
		ip saddr . tcp dport { 3.3.3.3 . 1, 4.4.4.4 . 2 } accept
		iifname @name accept
		tcp dport { 22, 80, 443 } accept
		tcp dport { 22, 80-90, 443 } accept
		tcp dport != { 22, 80, 443 } drop
		ip saddr { 10.0.0.0/8, 127.0.0.0/8 } accept
		ct state vmap { established : accept, related : accept, invalid : drop }
		meta protocol vmap { ip : jump sub, ip6 : jump sub }
		tcp dport vmap { 1-10 : drop, 80 : accept }
		ip saddr vmap { 10.0.0.0/8 : drop, 11.0.0.0/8 : jump sub }
	}
}
EOF
n -a list ruleset
n -s -j list ruleset
again
n add element inet filter ports '{ 80, 8080 }'
n create element inet filter ports '{ 80 }'
n delete element inet filter ports '{ 22 }'
n delete element inet filter ports '{ 22 }'
n destroy element inet filter ports '{ 22 }'
n list set inet filter ports
n get element inet filter ports '{ 80 }'
n get element inet filter ports '{ 81 }'
n get element inet filter nets '{ 10.1.2.3 }'
n get element inet filter nets '{ 11.1.2.3 }'
n add element inet filter nets '{ 10.5.0.0/16 }'
n add element inet filter nets '{ 192.168.0.0/16 }'
n add element inet filter nets '{ 11.0.0.0/8, 12.0.0.0-12.0.0.255 }'
n delete element inet filter nets '{ 11.0.0.0/8 }'
n delete element inet filter nets '{ 12.0.0.1 }'
n create element inet filter nets '{ 172.16.0.0/12 }'
n list set inet filter nets
n add element inet filter merged '{ 10.6.2.0/24 }'
n delete element inet filter merged '{ 10.6.1.0/24 }'
n list set inet filter merged
n add element inet filter fixed '{ 3 }'
n add element inet filter small '{ 1, 2 }'
n add element inet filter small '{ 3 }'
n list set inet filter small
n add element inet filter gone '{ 3 }'
n add element inet filter verdicts '{ 25 : goto sub }'
n add element inet filter verdicts '{ 25 : accept }'
n add element inet filter verdicts '{ 26 : jump gone }'
n add element inet filter verdicts '{ 27 : jump input }'
n list map inet filter verdicts
n delete chain inet filter sub
n flush set inet filter ports
n list set inet filter ports
n delete set inet filter ports
n delete set inet filter slow
n delete set inet filter gone
n destroy set inet filter gone
n add set inet filter ports '{ type ipv4_addr; }'
n add set inet filter some '{ type ipv4_addr; flags timeout; }'
n create set inet filter some '{ type ipv4_addr; flags timeout; }'
n add set inet filter bad '{ type nonsense; }'
n list sets
n list maps
n 'add set inet filter every { type ipv4_addr; flags interval; elements = { 1.0.0.0/8, * }; }'
n 'add map inet filter vall { type inet_service : verdict; elements = { 1 : drop, * : accept }; }'
n list map inet filter vall

echo '## what a rule can say'
f 'rules' <<'EOF'
flush ruleset
table inet filter {
	chain input {
		type filter hook input priority 0; policy drop;
		iif lo accept
		iif != lo ip daddr 127.0.0.0/8 drop
		iifname "eth*" accept
		oifname != "lo" accept
		ct state established,related accept
		ct state new accept
		ct state != established accept
		ct state invalid counter drop
		ct state untracked accept
		ct direction original accept
		ct status assured accept
		ip protocol icmp accept
		ip protocol { tcp, udp } accept
		ip6 nexthdr icmpv6 accept
		meta l4proto { icmp, ipv6-icmp } accept
		meta nfproto ipv4 accept
		meta protocol ip6 accept
		meta length 100-200 accept
		meta pkttype { broadcast, multicast } drop
		icmp type echo-request accept
		icmp type { echo-reply, destination-unreachable, time-exceeded, parameter-problem } accept
		icmp code host-unreachable accept
		icmpv6 type { nd-neighbor-solicit, nd-router-advert, nd-neighbor-advert } accept
		icmpv6 type echo-request ip6 hoplimit 255 accept
		tcp dport 22 accept
		tcp dport ssh accept
		tcp dport 1024-65535 accept
		tcp dport != 1-1023 accept
		tcp dport > 1023 accept
		tcp dport <= 1023 accept
		tcp sport 53 accept
		tcp flags syn accept
		tcp flags & (fin | syn | rst | ack) == syn accept
		tcp flags & (fin | syn) == (fin | syn) drop
		tcp flags syn / fin,syn,rst,ack accept
		tcp flags != syn accept
		udp dport { 53, 67-68 } accept
		udp length 8-20 accept
		th dport { 53, 80 } accept
		ip saddr 192.168.1.1 accept
		ip saddr 192.168.1.0/24 accept
		ip saddr != 192.168.1.0/24 accept
		ip saddr 192.168.1.5-192.168.1.77 accept
		ip saddr { 192.168.1.0/24, 10.0.0.1 } accept
		ip daddr 224.0.0.0/4 drop
		ip6 saddr ::1 accept
		ip6 saddr fe80::/10 accept
		ip6 daddr ff02::1 accept
		ip ttl 255 accept
		ip dscp cs1 accept
		ip frag-off & 0x1fff != 0 drop
		counter
		counter packets 7 bytes 900 accept
		limit rate 10/second accept
		limit rate 10/minute burst 20 packets accept
		limit rate over 10/hour drop
		limit rate 10 mbytes/second accept
		limit rate over 100 kbytes/second burst 9 kbytes drop
		log
		log prefix "nft: "
		log prefix "nft: " level debug
		log level warn flags all
		log prefix "s " flags tcp sequence,options accept
		log flags ip options
		log flags skuid
		log flags ether
		reject
		reject with icmp port-unreachable
		reject with icmp host-prohibited
		reject with icmpv6 admin-prohibited
		reject with icmpv6 addr-unreachable
		reject with icmpx port-unreachable
		reject with icmpx no-route
		ip protocol udp reject with icmp net-unreachable
		meta l4proto tcp reject with tcp reset
		tcp dport 113 reject with tcp reset
		tcp dport 114 comment "words"
		tcp dport 1 tcp sport 2 ip saddr 1.2.3.4 counter log drop
	}
}
table ip four {
	chain in {
		type filter hook input priority 10;
		ip saddr 1.2.3.4 reject
		icmp type echo-request accept
		tcp dport 22 reject with tcp reset
		reject with icmp prot-unreachable
	}
}
table ip6 six {
	chain in {
		type filter hook input priority 10;
		ip6 saddr 1::2 reject
		icmpv6 type echo-request accept
		reject with icmpv6 no-route
	}
}
EOF
n -a list ruleset
n -s -j list ruleset
again

echo '## one rule at a time, on nothing'
n flush ruleset
n 'add table inet t'
n 'add chain inet t c { type filter hook input priority 0; }'
n 'add chain inet t o { type filter hook output priority 0; }'
while IFS= read -r rule; do
	n add rule inet t c "$rule"
done <<'EOF'
snat to 1.2.3.4
redirect to :80
flow add @f
socket transparent 1 accept
quota over 25 mbytes drop
ipsec in reqid 1 accept
synproxy
tproxy to :80
dup to 1.2.3.4
counter name "x"
limit name "x"
quota name "x"
update @gone { ip saddr }
meta oif lo accept
oif lo accept
meta iiftype loopback accept
meta cpu 0 accept
meta ibrname "br0" accept
@th,0,16 22 accept
@nh,0,8 0x45 accept
ip version 4 accept
ip hdrlength 5 accept
ip checksum 0 accept
tcp doff 5 accept
tcp window 5 accept
tcp urgptr 0 accept
sctp dport 5 accept
dccp dport 5 accept
esp spi 5 accept
ah spi 5 accept
gre version 0 accept
vxlan vni 5 accept
arp operation request accept
icmp mtu 1500 accept
icmp id 5 accept
icmpv6 mtu 1500 accept
icmpv6 type mld-listener-query accept
ip6 flowlabel 5 accept
ip saddr . tcp dport vmap { 1.1.1.1 . 1 : accept }
ip saddr & 0.0.0.255 == 1 accept
ip saddr & ip daddr == 0.0.0.1 accept
tcp dport & 1 == 1 accept
tcp dport << 1 == 2 accept
limit rate 0/second accept
limit rate 5/day accept
limit rate 5/week accept
log prefix "a long prefix that goes on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on"
log level emerg
xt match foo
EOF
n list ruleset

echo '## more kinds of things'
n 'add quota inet t q { over 5 mbytes }'
n 'add ct helper inet t h { type "ftp" protocol tcp; }'
n 'add flowtable inet t f { hook ingress priority 0; devices = { lo }; }'
n 'add synproxy inet t s { mss 1460; wscale 7; }'
n list counters
n reset counters
n reset rules
n list flowtables
n list quotas
n list ruleset
n list table inet t
n delete table inet t
n list ruleset
n list meters
n monitor nonsense
n describe tcp dport
n flush ruleset

echo '## what runs out'
f 'sets and maps with timeouts' <<'EOF'
table inet t {
	set s { type inet_service; flags interval, timeout; elements = { 10-20, 30-40 timeout 1s, 45 timeout 1s }; }
	set few { type inet_service; flags timeout; size 2; elements = { 1 timeout 1s, 2 }; }
	map m { type inet_service : verdict; flags interval, timeout; elements = { 7-9 timeout 1s : drop, 18 : accept, * timeout 1s : drop }; }
	chain in { type filter hook input priority 0; tcp dport @s accept; tcp dport vmap @m; }
}
EOF
n list ruleset
sleep 1.2
n list ruleset
n get element inet t s '{ 15 }'
n get element inet t s '{ 35 }'
n get element inet t s '{ 30-40 }'
n get element inet t m '{ 8 }'
n get element inet t m '{ * }'
n delete element inet t m '{ * }'
n delete element inet t s '{ 45 }'
n destroy element inet t m '{ * }'
n create element inet t s '{ 45 }'
n add element inet t s '{ 50-60 }'
n add element inet t s '{ 35-42 }'
n add element inet t s '{ 15-25 }'
n add element inet t m '{ 7 : accept }'
n add element inet t few '{ 3 }'
n add element inet t few '{ 4 }'
n list ruleset
n flush ruleset

echo '## what is added again'
n 'add table inet t; add set inet t s { type inet_service; flags timeout; timeout 1h; }'
nft monitor >"$dir/heard" 2>&1 &
listener=$!
sleep 1
n add element inet t s '{ 1 comment "a", 2 timeout 2h }'
n add element inet t s '{ 1 timeout 3h comment "b" }'
n add element inet t s '{ 1 timeout 3h }'
n add element inet t s '{ 1 timeout 3h expires 5m }'
n add element inet t s '{ 2 }'
n add element inet t s '{ 2 expires 2h }'
n add element inet t s '{ 3 timeout 0s }'
n create element inet t s '{ 1 timeout 4h }'
n list set inet t s
n add set inet t s '{ type inet_service; flags timeout; size 9; }'
n add element inet t s '{ 4 }'
n add element inet t s '{ 5 expires 1m }'
n add element inet t s '{ 1 }'
n add set inet t s '{ type inet_service; flags timeout; timeout 5m; gc-interval 3s; }'
n add element inet t s '{ 4 }'
n add set inet t s '{ type inet_service; flags timeout; size 2; }'
n add element inet t s '{ 6 }'
n list set inet t s
n 'add map inet t m { type inet_service : verdict; flags interval, timeout; elements = { 1-5 timeout 1h : drop, * timeout 1h : drop }; }'
n add element inet t m '{ 1-5 timeout 2h : drop, * : drop }'
n add element inet t m '{ * : accept }'
n list map inet t m
sleep 1
kill "$listener"
wait "$listener" 2>/dev/null
same <"$dir/heard"
n flush ruleset

echo '## chains that translate, and what goes where'
n 'add table ip n; add table inet i; add table ip6 s'
for hook in prerouting input forward output postrouting; do
	n "add chain ip n $hook { type filter hook $hook priority 0; }"
	n "add chain ip n n$hook { type nat hook $hook priority 0; }"
done
n 'add chain ip n early { type nat hook prerouting priority -200; }'
n 'add chain ip n soon { type nat hook prerouting priority -199; policy drop; }'
n 'add chain ip n nprerouting { type filter hook prerouting priority 0; }'
n 'add chain ip n nprerouting { type filter hook prerouting priority 5; }'
n add chain ip n plain
for chain in prerouting input forward output postrouting nprerouting ninput noutput npostrouting plain; do
	for rule in masquerade 'snat to 1.2.3.4' 'dnat to 1.2.3.4' redirect 'tcp dport 5 redirect to :5' reject 'iifname lo accept' 'oif lo accept'; do
		n add rule ip n $chain $rule
	done
done
for rule in masquerade 'snat to 1.2.3.4' 'dnat to 1.2.3.4' reject; do
	n flush chain ip n plain
	n add rule ip n plain $rule
	for chain in prerouting postrouting nprerouting ninput npostrouting; do
		n add rule ip n $chain jump plain
	done
	for chain in prerouting postrouting nprerouting ninput npostrouting; do
		n flush chain ip n $chain
	done
done
n add rule ip n npostrouting jump plain
n add rule ip n plain dnat to 1.2.3.4
n 'add chain inet i pre { type nat hook prerouting priority dstnat; }; add chain inet i post { type nat hook postrouting priority srcnat; }'
while IFS= read -r rule; do
	n add rule inet i $rule
done <<'EOF'
pre dnat to 1.2.3.4
pre dnat ip to 1.2.3.4
pre dnat ip6 to 2001:db8::1
pre dnat ip to 1.2.3.4:80
pre tcp dport 1 dnat ip to 1.2.3.4:80
pre tcp dport 1 dnat ip to 1.2.3.4:80-90
pre tcp dport 1 dnat ip to 1.2.3.4:80-70
pre tcp dport 1 dnat ip to 1.2.3.4-1.2.3.9:80-90 random,persistent
pre tcp dport 1 dnat ip6 to [2001:db8::1]-[2001:db8::9]:80
pre tcp dport 1 dnat to :80
pre ip saddr 1.1.1.1 tcp dport 1 dnat to 1.2.3.4
pre icmp type echo-request redirect to :5
pre meta l4proto icmp redirect
pre udp dport { 1, 2 } redirect to :5-9 fully-random
pre tcp dport vmap { 80 : accept, 81 : drop }
post masquerade random,fully-random,persistent
post tcp sport 1 masquerade to :5 random
post tcp sport 1 masquerade to :5-6
post snat ip to 1.2.3.4 fully-random
post snat ip6 to 2001:db8::1-2001:db8::9
post ct status dnat masquerade
post ct status snat,dnat accept
post oifname "eth*" iifname lo counter masquerade comment "all of it"
EOF
again
n -a list chain ip n nprerouting
n -j list chain inet i post
n flush ruleset
for example in inet-nat ipv4-nat ipv4-raw ipv6-nat ipv6-raw; do
	n -f "/usr/share/doc/nftables/examples/$example.nft"
done
again
n flush ruleset
f 'a home router' <<'EOF'
define inside = { 192.168.1.0/24, 192.168.2.0/24 }
table inet home {
	chain input {
		type filter hook input priority filter; policy drop;
		ct state established,related accept
		ct state invalid drop
		iifname "lan0" accept
	}
	chain forward {
		type filter hook forward priority filter; policy drop;
		ct state vmap { established : accept, related : accept, invalid : drop }
		iifname "lan0" oifname "wan0" accept
		ct status dnat accept
	}
	chain prerouting {
		type nat hook prerouting priority dstnat; policy accept;
		iifname "wan0" tcp dport { 80, 443 } dnat ip to 192.168.1.10
		iifname "wan0" udp dport 51820 dnat ip to 192.168.1.11:51820
	}
	chain postrouting {
		type nat hook postrouting priority srcnat; policy accept;
		ip saddr $inside oifname "wan0" masquerade
	}
}
EOF
again
n flush ruleset

echo '## who may'
n add table inet t
may() {
	echo "\$ $*"
	"$@" 2>&1
	echo "= $?"
}
for who in 'setpriv --reuid 1000 --clear-groups' 'setpriv --bounding-set -net_admin --inh-caps -net_admin'; do
	may $who nft list ruleset
	may $who nft add table inet mine
	may $who nft flush ruleset
	may $who timeout 1 nft monitor
done
n list ruleset
n flush ruleset

echo '## what a listener is told'
n 'add table ip t; add chain ip t c; add rule ip t c udp dport 1; add rule ip t c udp dport 2; add rule ip t c udp dport 3'
nft -a monitor >"$dir/heard" 2>&1 &
listener=$!
sleep 1
n add rule ip t c handle 3 udp dport 20
n insert rule ip t c handle 3 udp dport 19
n insert rule ip t c udp dport 10
n add rule ip t c udp dport 40
n replace rule ip t c handle 3 udp dport 21
n replace rule ip t c handle 8 udp dport 41
n 'add rule ip t c udp dport 50; add rule ip t c udp dport 51; insert rule ip t c udp dport 5; insert rule ip t c udp dport 4'
n 'add rule ip t c handle 3 udp dport 60; add rule ip t c handle 3 udp dport 61'
n 'delete rule ip t c handle 3; add rule ip t c udp dport { 70, 71 }'
n 'add chain ip t d; add rule ip t d accept; add rule ip t d jump c; add rule ip t d drop'
n 'add set ip t s { type ipv4_addr; flags interval; elements = { 10.0.0.0/8 }; }'
n 'add element ip t s { 11.0.0.0/8 }'
n 'delete element ip t s { 10.0.0.0/8 }'
n 'add map ip t m { type inet_service : verdict; elements = { 22 : accept, 23 : jump c }; }'
n flush set ip t s
n rename chain ip t d e
n flush chain ip t e
n 'add chain ip t i { type filter hook input priority 0; }'
n 'chain ip t i { policy drop; }'
n -e -a 'add rule ip t c udp dport 80; add rule ip t c udp dport 81'
n add rule ip t nowhere accept
n delete map ip t m
n flush ruleset
sleep 1
kill "$listener"
wait "$listener" 2>/dev/null
same <"$dir/heard"
