# Networking: network cards, IPv6, name servers, the firewall, and notices

What a user of Breenix can expect of network cards with several ports, and of IPv6 on
them, and how to try it without a router. The kernel's part is in `kernel/src/net/`, one
file for each RFC or two, named below.

## Ports

Each port of each network card is an interface, up to four, with or without a cable:
`eth0` is the first that is found, `eth1` the next one. A port follows its cable: `ip link`
says `NO-CARRIER` for one without a link, `/proc/net/dev` counts each for itself, and a port
that is plugged in later comes up then. Each has a DHCP client of its own where the boot
gives no address, so a port without a cable makes no other wait. A machine without saved
settings comes up by whichever port has a cable: the network counts as up, and the services that
need it start, once any port with a link has its address.

The numbers follow the order of the PCI functions, with or without a link. Breenix once
called the first port with a link `eth0`. On a machine whose only cable is in a later port,
that port now has a later number, and what names `eth0` there does not find it: the stanzas of
`/etc/network/interfaces`, the rules of the firewall, and scripts. Nothing carries
such settings over: change the name in them, or move the cable.

One function says for each packet by which port it leaves, from which address, and to which
router: `NetConfig::way` in `interface.rs`, and `way` in `inet6.rs` for IPv6. It goes by the
destination, the source if the packet has one, and the port if somebody names one
(`SO_BINDTODEVICE`, the zone of a link-local address, or `dev` in a route). A route by a port
without a link does not count while another port has one, however long its prefix or low its
metric is. Of routes with the same prefix, the one by the port that has the source
address goes first, and then the one with the lowest metric.

What the sender wishes of the way, a port or only a host on the link (`MSG_DONTROUTE`), is one
value, `interface::Wish`. The socket makes it, and it goes with the datagram or the connection down
to the driver: the size of a segment, the first SYN, and a packet that the firewall has
translated are all looked up with that one. Nothing is sent from an address that the machine no
longer has, whether its lease ran out or it was deleted. A send from it gets `EADDRNOTAVAIL`, and an
established TCP connection ends with `ETIMEDOUT` once its retries are over. Two things send in another
host's name. The firewall's `reject with tcp reset` answers as the host that the segment was to. A
socket with `IP_TRANSPARENT` or `IPV6_TRANSPARENT`, which are one option and take root,
`CAP_NET_ADMIN`, or `CAP_NET_RAW`, binds to any address that is not a group's, a broadcast's, or a
foreign link-local one, and connects and sends from it. The option changes nothing about what this
host receives. An answer to such an address goes where the network's routes lead, and this host
takes it only if the address is its own.

When two ports have a lease, both have the routes of their leases. The first one that gets
a default route has the metric 0, and the next one 100. A port keeps its metric while the machine
runs, also when its lease ends and it gets another, so the other port takes over when the first
loses its cable, and gives way when the cable is back. dhcpcd(8) prefers interfaces in the same
way, by the carrier, the lease, and the lowest metric.

Two ports in one network do no harm: each has an address of its own, answers ARP for that one
alone, and what a program sends from it leaves by its port. When one port loses its link, what is
new goes by the other, which does not answer ARP for the address of the first. To have one
address on both cables takes a bond.

## A bond

A bond makes one interface of several ports. It has the addresses, the DHCP client, and the
routes, and its ports have none. Its hardware address is that of the first port that joins it, so
DHCP gives it the address that this port had. This is the setting in `/etc/network/interfaces`, in
the words of Debian:

    auto bond0
    iface bond0 inet dhcp
        bond-slaves eth0 eth1

init makes the bond at the start, before ifup brings it up. The mode is 802.3ad if no `bond-mode`
names another one. The other options have the names that `ip link` has for them, with `bond-` before
them and `-` for `_`: `bond-miimon`, `bond-updelay`, `bond-downdelay`, `bond-min-links`,
`bond-xmit-hash-policy`, `bond-lacp-rate`, `bond-ad-select`, and `bond-primary`. A port that cannot
join stays as it was, and when none can, there is no bond and each port asks DHCP for itself. Without
this setting there is no bond, and nothing of it runs.

By hand, with the port down before it joins:

    ip link add bond0 type bond mode 802.3ad
    ip link set eth1 down
    ip link set eth1 master bond0
    ip link set bond0 up
    ip link set eth1 nomaster
    ip link del bond0

| Mode | Sends by | Needs of the switch |
| --- | --- | --- |
| `802.3ad` | The port that the hash of the packet names, among those that LACP agreed on | LACP, or nothing (below) |
| `active-backup` | One port, and by another when that loses its link | Nothing |
| `balance-xor` | The port that the hash names | A fixed group |
| `broadcast` | Each port | A fixed group |
| `balance-rr` | Each port in turn, so packets of one connection can arrive out of order | A fixed group |

With 802.3ad (IEEE 802.1AX), a port whose link has been up for three seconds without an agreement
carries alone if no other does. That is so with a switch that does not speak LACP, one that speaks
it and never agrees, and one that passes the bond's own messages from port to port. So the
machine can be set up first, and its switch later: once the switch agrees, both ports carry. A
partner that falls silent is given up after 90 seconds, or after 3 with `lacp_rate fast`. With
`min_links` above 1, a bond with fewer ports that carry counts as one without a link.

When another port takes over, the bond tells the switches where it is now: by an ARP request for each
of its IPv4 addresses, a neighbor advertisement of each IPv6 one, and its multicast groups again.
A connection whose port was cut goes on by another port, but not at once: TCP sends what had no answer
again after a second, and then after two more. With a Linux bond at the other end,
connections stood still for about three seconds, because the answer to the first one still went by the
cable that was cut.

The hash is `layer2`, `layer2+3`, or `layer3+4`. One connection keeps to one port in each, so it is
never faster than that port. `layer2` sends everything to one router by the same port;
`layer3+4` spreads connections. With `layer3+4`, the packets of a datagram that is sent in parts can
go by another port than whole ones of the same socket.

`ip -d link`, `/proc/net/bonding/bond0`, and `/sys/class/net/bond0/bonding/` show the bond and what
its partner says. Limits:

- There is one bond, and only the ports of network cards join it.
- The files in sysfs are read only. rtnetlink(7) changes the options.
- ARP monitoring, `fail_over_mac`, the modes `balance-tlb` and `balance-alb`, and a queue of its own
  for a port are not there, and are refused in words.
- The bond does not ask how fast its ports are, so ports of different speeds count as one group, and
  `ad_select bandwidth` counts ports. `ethtool bond0` and `/proc/net/bonding/bond0` show the speed of the
  ports in use together, and the file that of each port, too, where its card says it (the table below).
- The change of a link is acted on when the driver tells of it. `miimon`, 100 without a word, is how
  often the BCM5720's driver looks, and what `updelay` and `downdelay` are rounded to.

### On a machine that is reached over the network alone

The machine comes first, and then the switch:

1. Put both ports in the same network at the switch, without a group there.
2. Write the lines above to `/etc/network/interfaces`, beside those for `lo`. The port whose
   lease the machine is to keep is the first one in `bond-slaves`. `ifquery --list` then names
   `bond0`, and `ifquery bond0` shows its ports.
3. Restart. The bond has its link three seconds after its ports, and its lease about six seconds later.
   `/proc/net/bonding/bond0` says `Number of ports: 1`.
4. Make a group with LACP of the two ports at the switch. Within seconds the file says `Number of ports: 2`.

A fixed group at the switch, one without LACP, does not work with 802.3ad: only one port takes what comes,
and the switch sends by both. To go back, take away the group at the switch first.

Several mistakes leave the machine on the network. A name that nothing describes is passed over. A port that
cannot join stays by itself. A fixed address that cannot be set, such as `10.0.0.5/240`, is replaced
by a lease. A fixed address that is set and is wrong for the network stays, and nothing answers there.

`bonding.rs` decides which port carries, `lacp.rs` speaks with the partner, `bond_table.rs` is the
bond in the interface table, and `bond.rs` carries it out.

## Addresses

| Where from | What happens | File |
| --- | --- | --- |
| The hardware address | A link-local address, checked for duplicates (RFC 4862) | `ndisc.rs` |
| A router's prefix | A lasting private address (RFC 7217), and temporary ones (RFC 8981) if asked for | `own6.rs` |
| DHCPv6 (RFC 8415) | A lease, when a router says that addresses are managed | `dhcp6.rs` |
| By hand | `ip address add`, `ifconfig`, or rtnetlink(7) | `rtnetlink.rs` |

An IPv4 address that `ip address add` gives a port never ends or holds the port's DHCP client,
whenever it comes: the lease then stands beside it. What replaces the port's own address ends the
client: `ifconfig` (SIOCSIFADDR), deleting that address, and a fixed address in the saved settings.
ifup(8) starts it again for a port that is set to DHCP. For a port that `/etc/network/interfaces`
marks `auto` and gives a fixed address, init ends the client before ifup sets the address, and
Preferences does the same. If ifup sets none, the client runs again. A port that has any address
counts as configured: `/proc/net/pnp` says `#MANUAL` where that came by netlink alone, and nothing
waits for a lease then. A client that ends during an exchange sends nothing more.

The DHCPv6 client is the kernel's, as the one for IPv4 is. It renews a lease,
asks any server when its own is silent, and removes the address when the lease is
over. `dhcp release`, or removing the address by hand, gives it back, and ifdown(8)
does that. The client then waits for `dhcp renew`, or for the interface to be taken
down and set up again. Where a router offers other settings alone, the client asks for the name
servers and search domains alone. `/proc/breenix/dhcp6` shows what it does and its
lease, for each port.

These settings are in `/proc/sys/net/ipv6/conf/`, under `eth0`, `all`, and
`default`, which are one setting by three names. It holds for each port: there is no `eth1`
there, nor under `/proc/sys/net/ipv4/conf/`. ifup(8) sets them.

| Setting | Values |
| --- | --- |
| `accept_ra` | 1 takes in what routers say while this host is no router itself, and 2 always. 0 passes over it and asks no router. What they said before stays until its time is over |
| `autoconf` | 1 makes addresses under routers' prefixes, and 0 makes none |
| `use_tempaddr` | 0 makes no temporary addresses, 1 makes them, and 2 sends from them too |

An IPv4 address by hand can have a scope and an end (`ip address add … scope link valid_lft 600
preferred_lft 300`). One of scope `host` is a source for its own network alone, and one of scope
`link` for what no router sends on. When the preferred time is over, new flows are from another
address of the network, if it has one. When the valid time is over, the address goes, and the
routes from it do. Two addresses of one network have the same scope. The ends of an address that
DHCP gave are DHCP's: netlink does not change them.

`lo` takes more addresses. Of an IPv4 network each host is this one, as with 127.0.0.0/8, and
neighbors that ask for one on any port are answered. An IPv6 address there is that one host
(`/128`) and not of the link alone. What an interface without an address sends is from another
one's global address, which may be `lo`'s.

## Routes, rules, and neighbors of others

A route can say the address that its flows are from (`src`), the longest packet by it (`mtu`), and
with IPv4 a table that is not the main one. When an address goes, so do the routes from it. TCP
connections that are open send no longer packets than a new route takes.

Rules (`ip rule`, `rule_table.rs`) say in which tables the way of an IPv4 packet is sought, and in
which order. A rule looks at where the packet is from and to, the interface that it came by
(`iif`, which is `lo` for what this host sends), the one that its socket is bound to (`oif`), and
the socket's mark (`fwmark`, SO_MARK), or at all but those (`not`). It names a table, perhaps
without the shortest prefixes of that (`suppress_prefixlength`), or refuses the packet
(`unreachable`). While there are only the rules from the start, a look-up is one in the main
table, as it would be without them.

A socket without an address of its own looks for its way as from none, so a rule `from` an
address takes what a program bound to that address, and the answers of a connection to it.

`ip neighbor add proxy` names an address that this host answers for when somebody asks who has it
(`proxies.rs`), so that it can send on what is to it. That takes `forwarding`. For IPv4 the way to the
address must lead out by another interface than the question came by, and for IPv6 the setting
`proxy_ndp` beside `accept_ra` must be 1. `arp -s ADDRESS MAC pub` names one too.

What the kernel cannot obey it refuses, and says why:

| Refused | Since |
| --- | --- |
| IPv6 rules, and IPv6 routes in another table | IPv6 has the main table alone |
| Rules by type of service, port, protocol, or user, and `goto`, `blackhole`, and `prohibit` | A rule looks at none of these, and has one way to refuse |
| Deleting the first rule, which is for this host's own addresses | They always go first |
| `mtu lock`, and metrics other than the MTU | A route's MTU is lowered by what routers say of the path |
| A route's MTU under 68 bytes, or 1,280 with IPv6 | Each link takes those |
| Deleting 127.0.0.1 or `::1` | `lo` keeps them while it is up |

There are at most 12 rules and 32 proxies, and the tables share the room for routes.

## Name servers and search domains

`/proc/net/pnp` lists the name servers and the search domains that DHCP, DHCPv6,
and routers (RFC 8106) gave, as long as each lasts. Init copies it to
`/run/resolv.conf` whenever it changes, at the latest within a minute, and
`/etc/resolv.conf` is a link to that file, so getaddrinfo(3) and the commands follow
the network. The servers that a port without a link told of come last, since resolv.conf(5)
counts three.

The newest search domains of a router go first, and the file has at most six, in
a line of at most 1,024 characters, because the programs that read it take no
more.

What somebody writes to `/etc/resolv.conf` goes through the link. It works at once, and
holds until the network says something else. To choose name servers for good, put a file
in place of the link, or use Preferences, which does that. Nothing writes to that file
afterward. This goes back to what the network says:

    ln -sf /run/resolv.conf /etc/resolv.conf

At its start, init turns a link to `/proc/net/pnp`, which older images have, into this one.

## Raw sockets and groups

A raw socket is for one protocol, asks for the right CAP_NET_RAW, and sees the
protocol's packets beside the protocol itself: a program that makes TCP segments
by hand, as `traceroute -T` does, gets the answers, and so does TCP. An IPv4 one
gets the IP header and with `IP_HDRINCL` writes it. An IPv6 one gets the message
alone and has `ICMP6_FILTER` and `IPV6_CHECKSUM` (RFC 3542).

`IPV6_JOIN_GROUP` and `IPV6_LEAVE_GROUP` work on every IPv6 socket, and
`IP_ADD_MEMBERSHIP` and `IP_DROP_MEMBERSHIP` on every IPv4 one but TCP's. Routers
and switches hear of the groups in reports of Multicast Listener Discovery version
2 (RFC 3810) and of IGMP version 3 (RFC 3376), or of an older version while the
link's querier speaks only that. `/proc/net/igmp6` and `/proc/net/igmp` list the
groups.

A UDP or raw socket with `IPV6_RECVPATHMTU` is told when a packet of this host did
not fit the path, whichever program sent it. Each notice comes behind the
datagrams that were there before it, and a connected socket hears of its peer's
path alone. `IPV6_PATHMTU` reads what fits.

## Fragments

The kernel puts the fragments of a packet together for 30 seconds over IPv4 and 60
over IPv6. It holds at most 128 packets and 4 MiB of them, and 32 packets and 1 MiB
from one sender. A new packet always gets in: over a limit the oldest one goes, of
the same sender if that one is over its share. A packet whose fragments overlap is
refused, and the note of that, which drops what still comes with its number (RFC
5722), is one of the 128. So under a flood of fragments the note can go early, and a
late fragment of the refused packet can meet a new one with the same number. That is
a limit of IPv4 itself (RFC 4963). The checksums of UDP and TCP almost always find
such a mixture, and a UDP datagram that was sent without one has no such protection.

## IPv4 options

`IP_OPTIONS` puts options into the packets of a UDP or raw socket: the record of
the route and time stamps, a source route, and the router alert. A program needs
CAP_NET_RAW for a source route and for options that the kernel does not know. This
host adds itself to the records of a packet that comes with them, and an echo's
reply returns them. It drops a packet from the network that a source route brought
(RFC 6274). A TCP socket refuses `IP_OPTIONS` with ENOPROTOOPT.

`SO_MARK` and `SO_PRIORITY` are kept and read back, but no route or queue goes by
them.

## Packet sockets

A packet socket (packet(7)), which needs CAP_NET_RAW, sees the frames of the ports and
the packets that go through `lo`, those twice, on their way out and on their way in.
`PACKET_ADD_MEMBERSHIP` asks for a multicast group, for all of them, or for every
frame on the link, and `PACKET_STATISTICS` counts the packets and those that were
lost for want of room. `SO_TIMESTAMP` and `SO_TIMESTAMPNS` tell when a packet came,
to UDP, raw, and packet sockets.

`SO_ATTACH_FILTER` gives a packet socket a program for the BSD Packet Filter. The
kernel refuses one that could run past its end, go back, or read what it did not
write, so a run ends after at most 4,096 steps. Other sockets take no program.
There is no ring that a program shares with the kernel (`PACKET_RX_RING`): each
packet is one call to recvmsg(2).

## Lists of sockets

sock_diag(7) lists the TCP, UDP, raw, UNIX, and packet sockets, and `ss`, `lsof`, and `fuser`
ask it (`sock_diag.rs` finds them, and `diag.rs` has the messages). It tells of each socket's
state, queues, memory, and owner, of a TCP one's figures, and of a UNIX one's peer and the
inode of its path. `/proc/net/raw`, `/proc/net/raw6`, and `/proc/net/packet` are the older lists.

A request can have a filter of addresses, ports, interfaces, marks, and states. It is a program, and
the kernel checks it before it runs it: each step has to be whole, and may only lead further on, so a
run takes no more steps than the program has. A user without CAP_NET_ADMIN sees every socket, as in
`/proc/net/tcp`, but not the marks and the filters of packet sockets, and cannot ask by mark.
One with it can close another's TCP, UDP, or raw socket (`ss -K`): its program gets ECONNABORTED,
or EINVAL from accept(2). As on Linux, a UDP socket whose program named the port goes on receiving
there, a raw one receives nothing more, and both can still send.

A list is made in parts as its reader reads it, 32 KiB at most each, and one that nobody reads
holds no more than 4 KiB, or one socket where that has more to tell. A socket has one list at a
time, and a request for a second one is EBUSY. A part takes a few sockets at a time out of a table,
and asks each for itself with no table held, so no sender waits for a long list. Every socket that
is there all the time is in the list. One that changes, opens, or closes meanwhile may be missing or
there twice, and the list ends however many open.

These differ from Linux: a TCP socket that is bound, and neither listens nor is connected, is not
listed, and a UNIX datagram socket says 0 for what it sent and nobody read yet.

## Tunnel devices

A program makes an interface of its own with `/dev/net/tun` and is the wire of it: what
the stack sends there it reads, and what it writes comes in as from a card, through the
firewall, the routes, and forwarding. A TUN carries IP packets of both versions, and a TAP
Ethernet frames. Wonderland's `ssh -w` works by it, and `ip tuntap` lists, adds, and
deletes the devices.

```sh
ip tuntap add mode tun name t0 user USER
ip addr add 10.9.0.1/24 dev t0
ip link set t0 up mtu 1400
ip -d link show t0
```

- `TUNSETIFF` takes `IFF_TUN`, `IFF_TAP`, `IFF_NO_PI`, and `IFF_TUN_EXCL`, and a name, one
  with `%d` for the lowest number that is free, or none. `TUNGETIFF`, `TUNGETFEATURES`,
  `TUNSETPERSIST`, `TUNSETOWNER`, `TUNSETGROUP`, and `TUNSETLINK` with the device's own type
  are there too.
- To make a device needs CAP_NET_ADMIN. One that stays (`TUNSETPERSIST`) may be taken by
  its owner and by its group. With neither, it is root's alone, where Linux gives it to anyone.
  To change its owner, its group, or whether it stays needs CAP_NET_ADMIN too.
- One read is one packet, cut to the buffer, and one write or writev(2) is one packet. A write
  that is no packet is EINVAL, and one while the device is down is EIO. A read waits while
  nothing is there, or is EAGAIN with O_NONBLOCK, and poll(2) tells of both.
- The packets that wait for the program are 500 for a TUN and 1,000 for a TAP, and at most
  4 MiB. More are lost, and counted in the interface's statistics. What waits when the device
  is set down is lost too.
- The interface is in netlink, `/proc/net/dev`, and `/sys/class/net`, and is set as the
  others are. A device goes when its program closes it, unless it stays. The file of a device
  that was deleted has none, and gives EBADFD, also when another has its name and number.
- A TUN has no neighbors, so its IPv6 address is valid at once, and nothing asks for it.

There can be 8 devices. There are no several queues, no header for a virtual machine, no
polled input, and no TUNSETIFINDEX. A device is renamed only while it is down. A tunnel
follows no router advertisements, and IPv4's reports of groups go by the ports alone.

On one laptop, a copy of 200 MB from one ARM64 guest to another took 3.2 seconds through
`ssh -w` over a TUN and 2.7 over a TAP, encrypted and over the emulated card, where `lo`
took 0.36 seconds for the same bytes. A round trip through the tunnel took 0.3 to 0.45 ms.

`tools/net-host-tests` checks the devices' names, rights, and addresses,
`tools/udp-host-tests` gives the stack packets that are cut, damaged, and too long, and
the users suite's case `net-tun` is the program at the end of a TUN.

## Forwarding

Breenix sends packets for other hosts on when it is told to. It is off at the start,
and a packet for another host is then dropped, as before.

```sh
echo 1 >/proc/sys/net/ipv4/ip_forward
echo 1 >/proc/sys/net/ipv6/conf/all/forwarding
```

`forwarding` is there for `all`, `default`, `eth0`, and `lo` in both versions, and
writing one changes the others as on Linux. Turning IPv6's on makes the host a router:
it says so in its neighbor advertisements, joins the routers' group, and follows
no router advertisements. Breenix forwards between the networks of its ports, and between two
networks on one of them.

A forwarded packet has one hop less. Its sender is told by ICMP when it has none
left, when there is no route, when the packet is too big and must not be cut, and when
the next host does not answer within three seconds. A sender that could have taken a
shorter way is told with a redirect, at longer and longer intervals
(`send_redirects` turns IPv4's off). An IPv4 packet that may be cut is. Fragments are
passed on as they come, unless a rule asks for connections: then the packet is put
together for the rules, and leaves in fragments that are no longer than those it came in,
or than 1,280 bytes for IPv6. `tools/firewall-suite/forward.py` does all of this on
Linux and on Breenix, whose differences are here:

- not forwarded are packets from or to a group, and from or to what IANA's registries of
  special-purpose addresses have as reserved by the protocol and not forwardable: 0/8,
  127/8, 169.254/16, 192.0.0.170 and .171, 240/4, `::`, `::1`, fe80::/10, and ::ffff:0:0/96.
  Neither are those from or to the broadcast address, or from an address of this host.
  Linux forwards some of them, and answers others with an error. Both forward the other
  kinds, such as those for documentation: a rule can drop them
- a source route is refused, and the record of a route gets the address of the network
  that the packet leaves to
- an error quotes the packet as it came, before its hop was taken
- redirects are for packets that the rules let through as they were, and IPv6's come at
  longer and longer intervals too

An IPv6 packet with a routing header goes on as it is when it is to another host: only
the one that it is to looks at that header (RFC 8200). One to this host is never sent on. It
is taken when no segments are left, and otherwise its sender is told that this host does
not know the header.

Groups are not forwarded, and there are no reverse path filter (`rp_filter`) and no answers
for all others (`proxy_arp`): each is named (see above). Forwarded packets wait for
at most 64 unknown neighbors on an interface, and three for each.

## The firewall

The kernel filters packets by rules that `nft` sets through nfnetlink. Debian's
own `nft` works unchanged. `tools/firewall-suite` compares it with Linux, and
`kernel/src/net/firewall/` has the code, whose interface comes from nft(8), the
netlink specifications on docs.kernel.org, and recordings of what `nft` sends and
gets on Debian.

**What works.** Tables of the families `ip`, `ip6`, and `inet`. Chains of type
`filter` on the hooks `prerouting`, `input`, `forward`, `output`, and `postrouting`, and
of type `nat` on all of them but `forward`, with a priority and a policy, and chains to
`jump` and `goto`. Matches on interfaces, protocols, addresses, ports, ICMP types, TCP
flags, and any other field of the IP and transport headers. `ct state`, `ct status`, and
`ct direction`. `accept`, `drop`, `reject` with each of its kinds, `masquerade`, `snat`,
`dnat`, `redirect`, `counter`, `limit`, `log`, comments, and verdict maps. Named sets with
intervals and timeouts. Handles, `nft -f` as one step that is taken whole or not at all,
and `nft monitor`.

**What is refused,** with the error that Linux gives for a missing module: the hook
`ingress`, chains of type `route`, the families `bridge`, `arp`, and `netdev`, marks,
owners of sockets (`meta skuid`), named counters and limits, sets that rules add to, maps
to anything but verdicts (`dnat to tcp dport map { ... }`), translations of whole networks
(`snat ip prefix to`), concatenations with ranges, `notrack`, `queue`, `fib`, `ct count`,
`log group`, and matches on IPv6 extension headers, IPv4 and TCP options, and Ethernet
headers. `tools/firewall-suite/refused.txt` is the list. No rule is taken and then
ignored.

**Where packets pass.** Each IPv4 and IPv6 packet that comes passes `prerouting`, and
then `input` if it is to this host, or `forward` and `postrouting` if it goes on. It
does so once, whole, before any socket or the kernel's own answers see it. Its fragments
are put together before `input`, and before `prerouting` when a rule asks for
connections. Each one from this host passes `output` and `postrouting` once, before it
is cut into fragments: those of sockets, raw sockets included, and those that the kernel
makes itself, such as resets, ICMP errors, neighbor discovery, and DHCPv6. The
loopback interface is no exception. These go around the rules:

- packet sockets see what comes in before the rules do, and what they send passes
  none, as on Linux
- the kernel's DHCP client for IPv4 hears its server and asks it by frames of its own
- ARP is not IP
- on x86-64, a name lookup that the kernel makes once while it starts, before any
  rule can be set

**Translation.** The first packet of a connection decides, in the chains of type `nat`,
what all of it is translated to, and the answers are translated back. That goes
for TCP, UDP, the questions of ICMP, and other protocols without their ports. An ICMP error about
a translated packet is translated with the packet inside of it. `snat` and
`dnat` take one address or a range, and with TCP and UDP one port or a range, and
`random`, `fully-random`, and `persistent`. A connection keeps its port when no other has
it with the same peer. Otherwise it gets another one that is free, and when 128 tries
find none, its packet is dropped. A translated connection takes two of the 16,384 places.
Packets to groups and to everybody are not translated.

A connection that is masqueraded ends when the address that it got is taken away, or
when the interface goes down, and its next packet begins another one. With `snat` it
keeps the address that the rule names.

As on Linux, a packet that is `invalid`, such as a TCP segment whose header has an impossible
length, is of no connection, and leaves with its address from inside: a ruleset that is not to
let that happen drops `ct state invalid` in `forward`.

A checksum is changed by what the packet changed by, so a wrong one stays wrong. Linux
leaves a TCP segment with a wrong checksum as it is, with the address from
inside on it, and Breenix does not.

**Connections.** While a rule asks for `ct`, the kernel follows up to 16,384
connections. `/proc/sys/net/netfilter/nf_conntrack_count` and `nf_conntrack_max` show
how many there are and may be. The time that each stays is the default in Linux's
documentation of its sysctls. A full table gives up the oldest that is not established,
and drops the packet of a new one when all are, so a flood of SYNs does not push out
an open connection.

Packets from outside alone make no state on a host that does not forward. One whose source is this host itself, or an
address that no host sends from, is dropped before the rules see it, and counts in
`InAddrErrors` of `/proc/net/snmp` and `Ip6InAddrErrors` of `/proc/net/snmp6`. A
connection has one end here and the other outside, or both here over `lo`, or both
outside when it is forwarded: a packet that does not go the way of its end is `invalid`.
Whoever is on the same link as both ends can forge both, and the connection between
them, so a forwarded one never counts as established when the table is full. An ICMP error is `related` only when
it goes to the sender of the packet that it quotes, and the connection has one from
there. Its other numbers may be wrong, as on Linux. `tools/firewall-suite/wire.py` asks
Linux what it says of forged packets. Breenix is stricter where a server loses nothing
by it:

- an ICMP error about an answer that was never sent is `invalid`, not `related`
- the one that asks for a TCP connection must acknowledge the answer to the byte. For
  Linux an acknowledgment that is too low opens it as well, for five days
- a conversation over UDP that another host began never counts as established when
  the table is full, so forged questions keep no new connection away
- dropped as well are a packet from this network's broadcast address, and over IPv6
  one from this host's own address, from an IPv4-mapped one, and from `::` unless it is
  ICMPv6 to a group

Unlike Linux, the state does not depend on the transport checksum, a connection whose
beginning was not seen is not checked against its window, and nothing is set by
sysctl.

**Times.** An element whose time is over does not exist, for packets, lists, the size
of its set, and changes alike, and an interval goes as a whole. An element that is
added again stays as long as it says now, and a set that is added again takes the new
timeout, and the new size if it has one. All of that is as on Linux, except for three
things there that still count an element after its time: a chain that only it goes to
cannot be deleted, `*` cannot have another verdict in a map with intervals, and a set
of intervals with a size stays full.

**Limits.** Setting or listing rules needs CAP_NET_ADMIN over the machine: root in
another user namespace has none of it. There may be 128 expressions in a rule, and 16
chains one inside the other. A `log` line goes to the kernel's log without `MAC=` and
`UID=`, and when many come at once, some are lost. `reject` answers other hosts over
IPv4 with at most ten ICMP errors a second, which is the kernel's bound for all of
them, and drops the rest without a word. TCP resets have no such bound.

The kernel keeps no rules over a restart, and nothing loads `/etc/nftables.conf` yet.

## Notices of changes

A netlink(7) socket that joins the groups for links, addresses, routes, rules, or
neighbors is told of changes, whoever made them: a program, DHCP, a router, or a
timer. `ip monitor` shows them. The kernel compares what there is with what there
was after something changed, so what came and went at once is not told of, and a
router that only renews its route is not either. While nobody listens, nothing is
compared.

## Neighbors, and when TCP sends again

`ip neigh` lists the hardware addresses of both versions with the states of RFC 4861 section
7.3, which the same code keeps for both (`neighbors.rs`). An address that is not known is
incomplete. Everybody is asked for it up to three times, and once a second at the most, however many
packets, connections, and timeouts want it. Up to three datagrams wait meanwhile, and a newer
one takes the place of the oldest. When nobody has answered a second after the last question,
their senders hear that the host is unreachable, and the next packet begins again. TCP sends
again by its own timer and not because an address is missing.

An interface remembers 1,024 neighbors of either version that answered. The first 32 need no
memory of their own, and the others, on every interface and of both versions, are at most 8,192,
which take a little more than 1 MiB. When there is no place or no memory for one more, a neighbor
that no socket of this host sent to goes first, and then the one that a socket used longest ago. The
gateways and those that were set by hand to stay never go, and one that is set by hand gets
ENOBUFS when each place is taken by those. A host that only sends something to this
one, as in a sweep, takes no place of a neighbor that a socket uses and that is not stale: it
is answered, and not remembered.

Each interface has room for 256 addresses of either version that are asked for, beside those
neighbors, so a program can look for each host of a network with 254 of them at once
while others reach new hosts. At most 64 of the 256 are for what no socket of this host began:
packets that it forwards, and its own echo replies, ICMP errors, TCP resets, and answers to a SYN.
When the room is full, a new address takes the place of the one that has been asked for longest, if
that had a full second for its answer. A gateway's place is not given away. All packets that wait, on every interface and of both
versions, hold at most 4 MiB, and what no socket began waits only while less than 1 MiB is
taken. A sender without a place hears at once that the host is unreachable: a program by
EHOSTUNREACH from its call, a TCP connection by the error that a router would send, and the sender
of a forwarded packet by ICMP, at most 10 times a second. An answer of this host's own is counted as
dropped (`OutDiscards`), and nobody is told.

One that nobody confirmed for 30 seconds is stale, and five seconds after the next packet
to it, it is asked by unicast, up to three times, a second apart. Without an answer the entry
goes. When TCP's timeout is over without an answer, the neighbor on the way is asked at once,
unless it answered in the last five seconds, so a connection goes on some seconds after its
neighbor got another network card, or its address moved to another machine.
One that is set by hand (`ip neigh add ... nud permanent`) stays as it is.

The timeout is the smoothed round trip and four times its variation (RFC 6298), with 200 ms as the
least that the second part counts. The RFC has a second as the least of the whole, to keep a late
acknowledgment from a resend that nobody needs. On lines of 0, 20, and 80 ms, whose
round trip varied by as much again, and with peers that kept an acknowledgment for
up to 40 ms, no segment more went again than with a second. The first timeout, before any
round trip is measured, is still a second.

A tail loss probe (RFC 8985 section 7) goes after two round trips, and never later than the
timeout, which begins again after it. The next one waits until that one is settled, and a round
trip was measured since.

A peer may keep an acknowledgment for longer than that. How soon an answer comes proves nothing.
Only a peer that says that exactly the segment that went again came twice (RFC 2883) shows
that a timeout or a probe was in vain. Then the threshold of slow start is what it was, and the
window too, once all that was on its way has arrived. Without that, a timeout is a loss: what
is not acknowledged goes again in slow start, and the longer timeout stays until a segment that went
once has been measured (RFC 6298 section 5). A probe is a repaired loss once something
beyond it is acknowledged without such a report, and an acknowledgment of just the probe decides
nothing.

So a peer that keeps an acknowledgment for 40 ms costs nothing. One that keeps each for 200 ms costs
up to two resends, one that keeps each for 500 ms two, or three with SACK on a line of 20 ms or more,
where a probe goes in place of the first timeout, and none goes after those. Against a
peer without SACK the window shrinks at each of these timeouts.

## What a card says of itself

ethtool(8) asks the drivers by the family `ethtool` of generic netlink (protocol 16 of
netlink(7), `kernel/src/net/genetlink.rs`), and by SIOCETHTOOL for what it still asks that
way. The messages have the numbers and layouts of the kernel's netlink specifications.
Anyone may ask. A change takes the right to administer the network.

| What | Who knows it |
| --- | --- |
| Whether there is a link | every interface |
| Features | every interface. Segmentation by the card can be left unused where the card offers it, and nothing else can change |
| The modes and the partner's, negotiation, speed, and duplex, to read and to set | `bcm5720`, `e1000`, and `rtl8139`, from the PHY's registers (`mii.rs`) |
| Speed and duplex, to read | the bond |
| The driver's name, where the device is, its permanent address, and its counters | each card |
| `eth-mac`, the standard counters of IEEE 802.3 | each card, as far as the stack counts them |
| The lengths of the rings, to read | `virtio-net`, `bcm5720`, and `e1000` |

What a driver does not know is `EOPNOTSUPP`, and a VirtIO card has neither modes nor a
speed. There are no requests for pauses, coalescing, channels, time stamps, Wake-on-LAN,
or registers. The speed of 1000 Mb/s takes negotiation (IEEE 802.3, 40.5.1), so it is
refused without. A setting lasts until the machine stops. The group `monitor` is told of
each change that is made this way.

A question never reaches a card's PHY. The port's own thread reads the registers when the
link changes, after a setting, and once at the start, and it keeps the last reading that
made sense: a register that reads as all zeros or all ones, or that says something other than
what was set here, is read again after 1 s, and then less and less often, up to every 64 s.
Netlink, the ioctl, and the bond take a copy of that reading, without the driver's lock.
A port counts as one that does not negotiate only when an administrator set it so.

`-s` and `-r` write the registers and read each back until it has the new bits twice in a row, for
some milliseconds at most: a PHY that starts to negotiate can need a while to answer. When a step
fails, the command gets the error, over netlink with the reason as text, and the old values are in
place again. The command does not wait for the link.

A new setting of a port that had a link is on trial for 10 s (`mii.rs` has a table of all that
can become of it):

- It is good as soon as the PHY itself says that there is a link, once the old one is gone or
  2 s have passed. From then on a cable that is pulled changes nothing about it.
- When no link has come in 10 s, the last good setting goes back into the registers and
  negotiation starts again. The kernel's log says so, and the group `monitor` is told.
- A second change during the trial has 10 s of its own, and the same good setting to go back to.
- If the PHY does not take the good setting, the port's thread writes it again after 1 s, 2 s,
  4 s, and then each 8 s, with a link or without, until the registers have it. Meanwhile the
  BCM5720 follows the speed that its PHY says, and `-s` and `-r` get EBUSY.
- The port's DHCP client asks for nothing during the trial, and goes on right after it.

A port that had no link before the change has no good setting to go back to, and keeps the
new one.

## A full network card

A connection may send more at once than the send queue of a card holds: 64 frames with a
BCM5720. The card's driver says when the queue is full, and when it has room again
(`ports::note_full`). Until then TCP keeps its data and a FIN, and builds nothing. A reset, or a
timeout without an answer, ends the connection and what waits with it. What a full card
refuses all the same is counted as dropped in `/proc/net/dev`: a datagram, whose sender gets
ENOBUFS, or a lone acknowledgment. An e1000, an RTL8139, and virtio-net on x86-64 do not
say it, so there TCP offers a segment again when something has arrived, or its timer is over.

## Many connections and sockets

A connection, a port, a listener, and a UDP socket are each found by a key, and what
is due, waits to be sent, or waits for accept is taken from the front of a queue. So
the next connection costs the same however many there are, in whatever state
(`kernel/src/net/tcp/`: `buckets.rs`, `ports.rs`, `queues.rs`, and `time_wait.rs`).

The end that closes first keeps its port and the four numbers of the connection for 60
seconds (TIME_WAIT). Once its socket is closed, that is a record of about 170 bytes,
and no socket.

| What | Bound | Beyond it |
| --- | --- | --- |
| Connections in TIME_WAIT | `/proc/sys/net/ipv4/tcp_max_tw_buckets`, 32,768 as on a Linux machine with 8 GB of memory. An administrator can change it | The connection is gone at once, and `time_wait_overflows` in `/proc/net/tcp_stats` counts it |
| Connections that wait for accept | listen(2)'s backlog and one more, and a backlog of at most 4,096 | The SYN is dropped, and comes again |
| Handshakes under way | 256 for each listener | The same |
| Addresses that are asked for on an interface, of each version | 256, and 64 of them for others than sockets | The one that is asked for longest makes room after a second. Before, the sender hears that the host is unreachable |
| Memory of the packets that wait for an address | 4 MiB, and 1 MiB for others than sockets | The sender hears that the host is unreachable |
| Ports that the kernel chooses | 28,232, from 32768 to 60999 | EADDRNOTAVAIL. They are for all peers together, where Linux counts them for each |

A port in TIME_WAIT is used again as follows:

- bind(2) with SO_REUSEADDR takes it, if the socket that had it also set that.
- A peer may connect again from the same port with a SYN beyond all that it has sent
  before (RFC 9293 section 3.6.1, and RFC 6191). An older SYN may be a late one: it draws an
  acknowledgment of the old connection, and nothing begins. A peer that is connecting answers
  that with a reset, which ends the wait, and sends its SYN again at once (section 3.5.1,
  Figure 9). As a client Breenix does so once for each time that its timer would, and
  `syn_retransmits` counts it.
- When the 60 seconds are over the port is free, also if a program kept the socket open for
  some of them after its shutdown(2). While the socket is open, it keeps the port.
- The peer's last FIN again has the 60 seconds begin again. No other segment does: one outside
  the window gets an acknowledgment at most.
- A reset with exactly the next sequence number ends the wait at once (RFC 9293 section
  3.10.7.4). A peer that is gone can send one, in answer to an acknowledgment. So a port can be
  free before the 60 seconds are over.
- If the acknowledgment of the peer's FIN cannot be sent at that moment, it is not tried again.
  The peer sends its FIN again, and gets one then.
- Without memory for the record the connection stays whole for the 60 seconds, and does not
  count towards the bound above.
- This host does not connect again from the same port to the same peer until the 60 seconds
  are over: connect(2) fails with EADDRNOTAVAIL. Linux allows that by TCP timestamps
  (`tcp_tw_reuse`), which Breenix does not have, and refuses it without them, too.

These still look at each of a number that a program chooses:

- The sockets of one SO_REUSEPORT group, and the UDP sockets that share one port: a
  connection or a datagram goes to the one of them that fits best, and each is asked.
- A search for a port when each of the 28,232 has a holder, which may be at another address.
- A list of all sockets, such as `/proc/net/tcp`, which lets go of the tables after every 64.
- A table that is nearly full moves to one twice as large in one step.

## What a connection tells of itself, and signed segments

TCP_INFO gives the figures of a connection by tcp(7), and `ss -i` shows them. TCP_MAXSEG
reads the most data of a segment, and set before a connection it limits both ends.

TCP_MD5SIG and TCP_MD5SIG_EXT give a socket a key for a peer, or for a network of peers
(RFC 2385, `kernel/src/net/tcp/signature.rs`). `nc -S` uses them. Every segment of both ends then has
an MD5 digest of itself and of the key, and one without the right digest is dropped with no
answer; `signatures_refused` in `/proc/net/tcp_stats` counts it. A listener's key goes to
what accept(2) returns. A socket holds up to 512 keys, and nothing shows them. Each
segment is digested alone, so the network card does not divide the data of such a connection. The
digest proves that the peer knows the key. It is no encryption, and MD5 is weak by today's
measure.

A digest is worked out with no lock held and with interrupts as they were. A segment that comes
is looked up first, and nothing is worked out for one that no key is for, that has no
signature of the right length, or whose sequence number is far from the connection's window.
Then it is looked up again. If the key changed meanwhile, all of that is done over once, and
then the segment is dropped. Segments that go out wait in one queue, of at most 64, until the
table of connections is free.

## Segmentation by the network card

TCP over IPv6 cuts its own segments. IPv4's code can leave that to a VirtIO card
that offers it, but QEMU's user network offers neither (its feature bits 0, 11,
and 12 are clear), and no driver for x86-64 has it, so for IPv6 nothing would be
gained on the machines that Breenix runs on.

## Trying it

`tools/ipv6-router/router.py` is a router, a DHCPv6 server, and a name server for
a guest of QEMU. Its first lines say how to use it.
