# Networking: IPv6, name servers, and notices

What a user of Breenix can expect of IPv6 on the Ethernet interface `eth0`, and
how to try it without a router. The kernel's part is in `kernel/src/net/`, one
file for each RFC or two, named below.

## Addresses

| Where from | What happens | File |
| --- | --- | --- |
| The hardware address | A link-local address, checked for duplicates (RFC 4862) | `ndisc.rs` |
| A router's prefix | A lasting private address (RFC 7217), and temporary ones (RFC 8981) if asked for | `own6.rs` |
| DHCPv6 (RFC 8415) | A lease, when a router says that addresses are managed | `dhcp6.rs` |
| By hand | `ip address add`, `ifconfig`, or rtnetlink(7) | `rtnetlink.rs` |

The DHCPv6 client is the kernel's, as the one for IPv4 is. It renews a lease,
asks any server when its own is silent, and removes the address when the lease is
over. `dhcp release`, or removing the address by hand, gives it back, and ifdown(8)
does that. The client then waits for `dhcp renew`, or for the interface to be taken
down and set up again. Where a router offers other settings alone, the client asks for the name
servers and search domains alone. `/proc/breenix/dhcp6` shows what it does and its
lease.

These settings are in `/proc/sys/net/ipv6/conf/`, under `eth0`, `all`, and
`default`, which are one setting by three names, because there is one interface.
ifup(8) sets them.

| Setting | Values |
| --- | --- |
| `accept_ra` | 1 or 2 (the same here) takes in what routers say. 0 passes over it and asks no router. What they said before stays until its time is over |
| `autoconf` | 1 makes addresses under routers' prefixes, and 0 makes none |
| `use_tempaddr` | 0 makes no temporary addresses, 1 makes them, and 2 sends from them too |

## Name servers and search domains

`/proc/net/pnp` lists the name servers and the search domains that DHCP, DHCPv6,
and routers (RFC 8106) gave, as long as each lasts. Init keeps `/etc/resolv.conf`
the same, so getaddrinfo(3) and the commands follow the network.

The newest search domains of a router go first, and the file has at most six, in
a line of at most 1,024 characters, because the programs that read it take no
more.

To choose name servers by hand, write to `/etc/resolv.conf`, or use Preferences.
Init knows its own file by the sum in the first line, and leaves a file that was
changed alone. This goes back to what the network says:

    ln -sf /proc/net/pnp /etc/resolv.conf

## Raw sockets and groups

A raw IPv6 socket asks for the right that an IPv4 one asks for, CAP_NET_RAW, and
has `ICMP6_FILTER` and `IPV6_CHECKSUM` (RFC 3542). There is none for TCP or UDP.

`IPV6_JOIN_GROUP` and `IPV6_LEAVE_GROUP` work on every IPv6 socket. Routers and
switches hear of the groups in reports of Multicast Listener Discovery version 2
(RFC 3810), or of version 1 (RFC 2710) while the link's querier speaks only that.
`/proc/net/igmp6` lists the groups.

A UDP or raw socket with `IPV6_RECVPATHMTU` is told when a packet of this host did
not fit the path, whichever program sent it. Each notice comes behind the
datagrams that were there before it, and a connected socket hears of its peer's
path alone. `IPV6_PATHMTU` reads what fits.

## Notices of changes

A netlink(7) socket that joins the groups for links, addresses, routes, or
neighbors is told of changes, whoever made them: a program, DHCP, a router, or a
timer. `ip monitor` shows them. The kernel compares what there is with what there
was after something changed, so what came and went at once is not told of, and a
router that only renews its route is not either. While nobody listens, nothing is
compared.

## Segmentation by the network card

TCP over IPv6 cuts its own segments. IPv4's code can leave that to a VirtIO card
that offers it, but QEMU's user network offers neither (its feature bits 0, 11,
and 12 are clear), and no driver for x86-64 has it, so for IPv6 nothing would be
gained on the machines that Breenix runs on.

## Trying it

`tools/ipv6-router/router.py` is a router, a DHCPv6 server, and a name server for
a guest of QEMU. Its first lines say how to use it.
