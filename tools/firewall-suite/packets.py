#!/usr/bin/env python3
"""Which packets rules let through, and what their counters say, by Debian's nft.

Run it as root where the machine's rules may be thrown away, on Debian and on
Breenix, and compare the two outputs (README.md). Every packet goes over the
loopback interface. Arguments name the parts to run; without any, all run.
"""
import errno
import json
import socket
import struct
import subprocess
import sys
import time

FIN, SYN, RST, PSH, ACK, URG = 1, 2, 4, 8, 16, 32
V4, V6 = ("127.0.0.1", "127.0.0.2"), ("::1", "::1")


def nft(rules):
    done = subprocess.run(["nft", "-f", "-"], input=rules, text=True, capture_output=True)
    if done.returncode:
        print("nft:", done.stderr.strip())


def counters():
    """The packets and bytes of every counter, by its rule's comment."""
    out = subprocess.run(["nft", "-j", "list", "ruleset"], text=True, capture_output=True).stdout
    found = {}
    for item in json.loads(out)["nftables"]:
        rule = item.get("rule", {})
        for part in rule.get("expr", []):
            if isinstance(part, dict) and isinstance(part.get("counter"), dict):
                found[rule.get("comment", str(len(found)))] = (part["counter"]["packets"], part["counter"]["bytes"])
    return found


def show(title, before=None):
    now = counters()
    old = before or {}
    changed = []
    for name, (packets, count) in now.items():
        was = old.get(name, (0, 0))
        if (packets, count) != was:
            changed.append("%s %d/%d" % (name, packets - was[0], count - was[1]))
    print("%-34s %s" % (title, ", ".join(changed) or "nothing"))
    return now


def total(data):
    if len(data) % 2:
        data += b"\0"
    value = sum(struct.unpack(">%dH" % (len(data) // 2), data))
    while value >> 16:
        value = (value & 0xFFFF) + (value >> 16)
    return ~value & 0xFFFF


def address(name):
    return socket.inet_pton(socket.AF_INET6 if ":" in name else socket.AF_INET, name)


def summed(source, target, proto, data, at, bad=False):
    """`data` with the checksum of its transport header at `at`."""
    src, dst = address(source), address(target)
    if len(src) == 4:
        pseudo = src + dst + struct.pack(">BBH", 0, proto, len(data))
    else:
        pseudo = src + dst + struct.pack(">IHBB", len(data), 0, 0, proto)
    value = total((b"" if proto == 1 else pseudo) + data)
    if bad:
        value ^= 0x5555
    return data[:at] + struct.pack(">H", value) + data[at + 2:]


def tcp(source, target, sport, dport, flags, seq=0, ack=0, data=b"", window=8192, bad=False):
    head = struct.pack(">HHIIBBHHH", sport, dport, seq & 0xFFFFFFFF, ack & 0xFFFFFFFF, 5 << 4, flags, window, 0, 0)
    return 6, summed(source, target, 6, head + data, 16, bad)


def udp(source, target, sport, dport, data=b"hello", bad=False, length=None):
    head = struct.pack(">HHHH", sport, dport, length or 8 + len(data), 0)
    return 17, summed(source, target, 17, head + data, 6, bad)


def icmp(source, target, kind, code=0, rest=b"\0\1\0\1", data=b"ping", bad=False):
    proto = 58 if ":" in source else 1
    return proto, summed(source, target, proto, struct.pack(">BBH", kind, code, 0) + rest + data, 2, bad)


def packet(source, target, proto, data, fragment=0, ident=7, ttl=64):
    """An IP packet whole, header and all."""
    src, dst = address(source), address(target)
    if len(src) == 4:
        head = struct.pack(">BBHHHBBH", 0x45, 0, 20 + len(data), ident, fragment, ttl, proto, 0) + src + dst
        return head[:10] + struct.pack(">H", total(head)) + head[12:] + data
    return struct.pack(">IHBB", 6 << 28, len(data), proto, ttl) + src + dst + data


RAW = {}


def raw(source, target, made, **how):
    """Send a packet of our own making. The header of an IPv6 one is the
    kernel's: Breenix has no raw socket for whole ones."""
    six = ":" in source
    kind = made[0] if six else 255
    if (six, kind) not in RAW:
        RAW[six, kind] = socket.socket(socket.AF_INET6 if six else socket.AF_INET, socket.SOCK_RAW, kind)
    whole = made[1] if six else packet(source, target, *made, **how)
    try:
        RAW[six, kind].sendto(whole, (target, 0))
        return "sent"
    except OSError as error:
        return errno.errorcode.get(error.errno, str(error.errno))


STATES = """flush ruleset
table inet t {
	chain input {
		type filter hook input priority 0;
		iif != lo accept
		ct state new counter comment "new"
		ct state established counter comment "established"
		ct state related counter comment "related"
		ct state invalid counter comment "invalid"
		ct state untracked counter comment "untracked"
		ct direction reply counter comment "reply"
		drop
	}
}
"""


def states():
    """What a packet of our own is to the table of connections. Nothing answers:
    the rules drop every packet once they have looked at it."""
    port = [2000]

    def fresh():
        port[0] += 1
        return port[0]

    def run(title, steps):
        nft(STATES)
        was = counters()
        print("-- " + title)
        for name, source, target, made in steps:
            how = raw(source, target, made)
            was = show(name if how == "sent" else name + " " + how, was)

    for one, two in (V4, ("::1", "::1")):
        kind = "IPv6" if ":" in one else "IPv4"

        def flow(*steps):
            """Steps of (name, forward, flags, seq, ack, bytes)."""
            a, b = fresh(), 9000
            made = []
            for name, forward, flags, seq, ack, size in steps:
                source, target, sport, dport = (one, two, a, b) if forward else (two, one, b, a)
                made.append((name, source, target, tcp(source, target, sport, dport, flags, seq, ack, b"x" * size)))
            return made

        run(kind + " TCP, a whole connection", flow(
            ("SYN", 1, SYN, 100, 0, 0), ("SYN again", 1, SYN, 100, 0, 0),
            ("SYN ACK", 0, SYN | ACK, 500, 101, 0), ("ACK", 1, ACK, 101, 501, 0),
            ("data", 1, PSH | ACK, 101, 501, 10), ("its ACK", 0, ACK, 501, 111, 0),
            ("FIN", 1, FIN | ACK, 111, 501, 0), ("ACK of it", 0, ACK, 501, 112, 0),
            ("data after it", 0, ACK, 501, 112, 5), ("other FIN", 0, FIN | ACK, 506, 112, 0),
            ("last ACK", 1, ACK, 112, 507, 0), ("SYN on the same ports", 1, SYN, 9000, 0, 0)))
        run(kind + " TCP, ended by a reset", flow(
            ("SYN", 1, SYN, 100, 0, 0), ("SYN ACK", 0, SYN | ACK, 500, 101, 0), ("ACK", 1, ACK, 101, 501, 0),
            ("RST far away", 0, RST, 500000000, 0, 0), ("data", 1, ACK, 101, 501, 5),
            ("RST", 0, RST | ACK, 501, 106, 0), ("ACK after it", 1, ACK, 106, 501, 0),
            ("SYN after it", 1, SYN, 700, 0, 0)))
        run(kind + " TCP, a SYN of the one that did not begin", flow(
            ("SYN", 1, SYN, 100, 0, 0), ("SYN ACK", 0, SYN | ACK, 500, 101, 0), ("ACK", 1, ACK, 101, 501, 0),
            ("SYN back", 0, SYN, 9000, 0, 0), ("RST", 1, RST, 101, 0, 0), ("SYN back after it", 0, SYN, 9000, 0, 0)))
        run(kind + " TCP, refused", flow(
            ("SYN", 1, SYN, 100, 0, 0), ("RST ACK", 0, RST | ACK, 0, 101, 0), ("SYN again", 1, SYN, 100, 0, 0)))
        run(kind + " TCP, far from the window", flow(
            ("SYN", 1, SYN, 100, 0, 0), ("SYN ACK", 0, SYN | ACK, 500, 101, 0), ("ACK", 1, ACK, 101, 501, 0),
            ("data far ahead", 1, ACK, 100000000, 501, 5), ("ACK far ahead", 1, ACK, 101, 100000000, 0),
            ("old data", 1, ACK, 50, 501, 5), ("FIN far ahead", 0, FIN | ACK, 100000000, 101, 0),
            ("data", 1, ACK, 101, 501, 5)))
        for name, flags in (("SYN ACK", SYN | ACK), ("ACK", ACK), ("PSH ACK", PSH | ACK), ("RST", RST),
                            ("RST ACK", RST | ACK), ("FIN ACK", FIN | ACK), ("FIN", FIN), ("no flags", 0),
                            ("SYN FIN", SYN | FIN), ("SYN RST", SYN | RST), ("FIN PSH URG", FIN | PSH | URG),
                            ("PSH", PSH), ("URG", URG), ("SYN PSH", SYN | PSH), ("SYN URG", SYN | URG),
                            ("FIN RST ACK", FIN | RST | ACK), ("SYN ACK PSH", SYN | ACK | PSH), ("all", 63)):
            run(kind + " TCP alone: " + name, flow((name, 1, flags, 100, 100, 0)))
        a = fresh()
        run(kind + " TCP, picked up in its middle", flow(
            ("ACK", 1, ACK, 100, 500, 0), ("ACK back", 0, ACK, 500, 100, 5), ("ACK again", 1, ACK, 100, 505, 0)))
        run(kind + " TCP, damaged", [
            ("bad checksum", one, two, tcp(one, two, a, 9000, SYN, bad=True)),
            ("half a header", one, two, (6, tcp(one, two, a, 9000, SYN)[1][:12])),
            ("a header longer than the packet", one, two, summed_offset(one, two, a))])
        a = fresh()
        run(kind + " UDP", [
            ("first", one, two, udp(one, two, a, 53)), ("again", one, two, udp(one, two, a, 53)),
            ("reply", two, one, udp(two, one, 53, a)), ("after the reply", one, two, udp(one, two, a, 53)),
            ("from another port", two, one, udp(two, one, 54, a)),
            ("bad checksum", one, two, udp(one, two, a + 500, 53, bad=True)),
            ("half a header", one, two, (17, b"\0\1\0\2")),
            ("length past its end", one, two, udp(one, two, a + 501, 53, length=500)),
            ("port 0", one, two, udp(one, two, 0, 53))])
        run(kind + " protocol 47 and 253", [
            ("GRE", one, two, (47, b"\0\0\x08\0abcd")), ("back", two, one, (47, b"\0\0\x08\0abcd")),
            ("253", one, two, (253, b"abcdefgh"))])

        def quote(proto, made):
            whole = packet(one, two, proto, made)
            return whole if ":" in one else whole[:28]
        a = fresh()
        known = udp(one, two, a, 53)
        unknown = udp(one, two, a + 700, 53)
        steps = [("UDP", one, two, known)]
        if ":" in one:
            errors = (("unreachable", 1, 4), ("too big", 2, 0), ("time exceeded", 3, 0), ("parameter problem", 4, 0))
        else:
            errors = (("unreachable", 3, 3), ("too big", 3, 4), ("source quench", 4, 0), ("redirect", 5, 1),
                      ("time exceeded", 11, 0), ("parameter problem", 12, 0))
        for name, number, code in errors:
            steps.append((name, two, one, icmp(two, one, number, code, b"\0\0\0\0", quote(*known))))
        steps.append(("unreachable, of nothing", two, one, icmp(two, one, errors[0][1], errors[0][2], b"\0\0\0\0", quote(*unknown))))
        steps.append(("unreachable, cut short", two, one, icmp(two, one, errors[0][1], errors[0][2], b"\0\0\0\0", quote(*known)[:10])))
        steps.append(("from another address", two, one, icmp(two, one, errors[0][1], errors[0][2], b"\0\0\0\0", quote(*known))))
        back = quote(*udp(two, one, 53, a))
        steps.append(("unreachable, to the packet's target", one, two, icmp(one, two, errors[0][1], errors[0][2], b"\0\0\0\0", quote(*known))))
        steps.append(("UDP back", two, one, udp(two, one, 53, a)))
        steps.append(("unreachable, of that", one, two, icmp(one, two, errors[0][1], errors[0][2], b"\0\0\0\0", back)))
        run(kind + " ICMP errors", steps)
        ask, tell = (128, 129) if ":" in one else (8, 0)
        run(kind + " echo", [
            ("request", one, two, icmp(one, two, ask, rest=b"\0\5\0\1")),
            ("reply", two, one, icmp(two, one, tell, rest=b"\0\5\0\1")),
            ("next request", one, two, icmp(one, two, ask, rest=b"\0\5\0\2")),
            ("reply of no request", two, one, icmp(two, one, tell, rest=b"\0\6\0\1")),
            ("bad checksum", one, two, icmp(one, two, ask, rest=b"\0\7\0\1", bad=True)),
            ("half a header", one, two, (58 if ":" in one else 1, b"\x08\0"))])
        others = (130, 131, 132, 133, 134, 135, 136, 137, 139, 140, 143, 144, 151, 200) if ":" in one else (1, 6, 9, 10, 13, 14, 15, 17, 18, 40, 42)
        run(kind + " other ICMP types", [
            (str(number), one, two, icmp(one, two, number, rest=b"\0\7\0\1", data=b"\0" * 20)) for number in others])


def summed_offset(source, target, sport):
    head = struct.pack(">HHIIBBHHH", sport, 9000, 1, 0, 15 << 4, SYN, 100, 0, 0)
    return 6, summed(source, target, 6, head, 16)


# ---- parts
def table(body, output=""):
    """The rules of one table that counts what enters, with `body` in it."""
    nft("flush ruleset\ntable inet t {\n" + body + "\n}\n")
    return counters()


def base(rules, hook="input", priority=0, policy="accept", name=None):
    """A chain where packets come, for the loopback interface's alone: whoever
    looks on from afar goes on."""
    here = ["%s != lo accept" % ("oif" if hook == "output" else "iif")]
    lines = "\n".join("\t\t" + line for line in here + rules)
    return "\tchain %s {\n\t\ttype filter hook %s priority %d; policy %s;\n%s\n\t}\n" % (
        name or hook, hook, priority, policy, lines)


def chains():
    """Jumps, returns, priorities, and policies, by the counters they leave."""
    one, two = V4
    send = lambda port: raw(one, two, udp(one, two, 4000, port))
    was = table("""
	chain a { udp dport 1 counter return comment "a"; udp dport 2 goto b; udp dport 3 drop; counter comment "end of a"; }
	chain b { counter comment "b"; udp dport 2 return; }
""" + base(['counter comment "in"', "jump a", 'counter comment "after a"', "udp dport 4 accept",
            'udp dport 5 return', 'counter comment "last"'], policy="drop")
        + base(['counter comment "later"'], priority=10, name="later")
        + base(['counter comment "earlier"', "udp dport 6 drop"], priority=-10, name="earlier"))
    for port in range(1, 8):
        send(port)
        was = show("port %d" % port, was)
    was = table("".join(base(['counter comment "%s"' % name, "udp dport %d drop" % port], name=name)
                        for name, port in (("one", 1), ("two", 2), ("three", 3))))
    for port in range(1, 5):
        send(port)
        was = show("one priority, port %d" % port, was)
    nft("flush ruleset")
    nft("table ip four {\n" + base(['counter comment "ip"']) + "}\ntable ip6 six {\n" + base(['counter comment "ip6"'])
        + "}\ntable inet both {\n" + base(['counter comment "inet"']) + "}\n")
    was = counters()
    send(9)
    was = show("an IPv4 packet", was)
    raw("::1", "::1", udp("::1", "::1", 4000, 9))
    was = show("an IPv6 packet", was)
    nft("table ip four { flags dormant; }")
    send(9)
    was = show("one table asleep", was)
    nft("table ip four { }")
    send(9)
    show("awake again", was)
    was = table(base(["ct state new drop", 'counter comment "seen"'], hook="output")
                + base(['counter comment "in"']))
    print("dropped going out:", send(9))
    was = show("dropped going out", was)
    print("again:", send(9))
    show("again", was)


MATCHES = """
	set nets { type ipv4_addr; flags interval; elements = { 127.0.0.0/31, 127.0.0.9, 127.1.0.0-127.1.0.5 } }
	set fixed { type ipv4_addr; elements = { 127.0.0.1, 127.0.0.4 } }
	set edge { type ipv4_addr; flags interval; elements = { 0.0.0.0/8, 255.0.0.0/8 } }
	set ports { type inet_service; flags interval; elements = { 0-9, 65530-65535 } }
	map say { type inet_service : verdict; flags interval; elements = { 10-19 : drop, 20 : jump twenty, 21-29 : accept, * : continue } }
	chain twenty { counter comment "twenty"; }
"""
RULES = """udp dport 7
udp dport != 7
udp dport 7-9
udp dport != 7-9
udp dport > 40
udp dport <= 7
udp dport { 7, 53, 80 }
udp dport != { 7, 53, 80 }
udp dport { 5-7, 53 }
udp dport @ports
udp sport 4000
tcp dport 7
th dport 7
meta l4proto udp
meta l4proto { icmp, udp }
ip protocol udp
ip6 nexthdr udp
meta nfproto ipv4
meta protocol ip6
ip saddr 127.0.0.1
ip saddr 127.0.0.0/8
ip saddr 127.0.0.0/30
ip saddr != 127.0.0.1
ip saddr 127.0.0.1-127.0.0.3
ip saddr @nets
ip saddr != @nets
ip saddr @fixed
ip daddr @fixed
ip saddr @edge
ip daddr 127.0.0.2
ip saddr . udp dport { 127.0.0.1 . 7, 127.0.0.1 . 80 }
ip saddr { 127.0.0.1, 10.0.0.0/8 }
ip ttl 64
ip ttl < 64
ip version 4
ip length > 30
ip id 7
ip frag-off & 0x1fff == 0
ip dscp cs0
ip6 saddr ::1
ip6 saddr ::/64
ip6 saddr fe80::/10
ip6 saddr { ::1, 2001:db8::/32 }
ip6 hoplimit 64
udp length 13
udp length 0-12
meta length 30-60
iif lo
iifname "lo"
iifname "l*"
iifname != "lo"
iifname { "lo", "eth0" }
oifname "lo"
meta iiftype loopback
meta pkttype host
icmp type echo-request
icmpv6 type echo-request
icmp type { echo-reply, echo-request }
icmp code 0
tcp flags syn
tcp flags syn / fin,syn,rst,ack
tcp flags & (fin | syn) == (fin | syn)
tcp flags != syn
tcp sequence 100
@th,16,16 7
@nh,64,8 64
udp dport vmap { 7 : drop, 80 : accept }
udp dport vmap @say
udp dport & 1 == 1
udp dport 7 udp sport 4000 ip saddr 127.0.0.1"""


def matches():
    """One rule for each kind of match, and the packets that each one counts."""
    one, two = V4
    rules = RULES.split("\n")
    packets = [
        ("udp 7", one, two, udp(one, two, 4000, 7)),
        ("udp 8, long", one, two, udp(one, two, 4001, 8, b"x" * 50)),
        ("udp 53 from .4", "127.0.0.4", two, udp("127.0.0.4", two, 4000, 53)),
        ("udp 80 from 127.1.0.5", "127.1.0.5", two, udp("127.1.0.5", two, 80, 80)),
        ("udp 15 from 127.1.0.6", "127.1.0.6", two, udp("127.1.0.6", two, 80, 15)),
        ("udp 20 from .9", "127.0.0.9", two, udp("127.0.0.9", two, 80, 20)),
        ("udp 25", one, two, udp(one, two, 4000, 25)),
        ("udp 65535", one, two, udp(one, two, 4000, 65535)),
        ("udp without a header", one, two, (17, b"\0")),
        ("tcp 7, SYN", one, two, tcp(one, two, 4000, 7, SYN, 100)),
        ("tcp 80, SYN FIN", one, two, tcp(one, two, 4000, 80, SYN | FIN, 100)),
        ("tcp 80, ACK", one, two, tcp(one, two, 4000, 80, ACK, 101)),
        ("tcp of 4 bytes", one, two, (6, b"\0\7\0\7")),
        ("echo request", one, two, icmp(one, two, 8)),
        ("timestamp", one, two, icmp(one, two, 13, data=b"\0" * 12)),
        ("ip6 udp 7", "::1", "::1", udp("::1", "::1", 4000, 7)),
        ("ip6 udp 53", "::1", "::1", udp("::1", "::1", 4001, 53)),
        ("ip6 tcp 7, SYN", "::1", "::1", tcp("::1", "::1", 4000, 7, SYN, 100)),
        ("ip6 echo request", "::1", "::1", icmp("::1", "::1", 128)),
        ("ip6 of nothing known", "::1", "::1", (253, b"")),
    ]
    was = table(MATCHES + base(['%s counter comment "%s"' % (rule, rule.replace('"', "'")) for rule in rules[:60]])
                + base(['%s counter comment "%s"' % (rule, rule.replace('"', "'")) for rule in rules[60:]] + ["drop"],
                       priority=5, name="more"))
    for name, source, target, made in packets:
        raw(source, target, made)
        now = counters()
        print("%s: %s" % (name, "; ".join(rule for rule in now if now[rule] != was.get(rule, (0, 0))) or "none"))
        was = now


def server(family, kind, host):
    s = socket.socket(family, kind)
    s.bind((host, 0))
    s.settimeout(0.4)
    if kind == socket.SOCK_STREAM:
        s.listen(5)
    return s


def failed(call, *args):
    try:
        return call(*args) or "done"
    except socket.timeout:
        return "timeout"
    except OSError as error:
        return errno.errorcode.get(error.errno, str(error.errno))


def sockets():
    """What programs see of accept, drop, and reject, coming in and going out."""
    kinds = ["accept", "drop", "reject", "reject with tcp reset", "reject with icmp host-unreachable",
             "reject with icmp prot-unreachable", "reject with icmp net-unreachable", "reject with icmp host-prohibited",
             "reject with icmp net-prohibited", "reject with icmp admin-prohibited", "reject with icmpv6 no-route",
             "reject with icmpv6 admin-prohibited", "reject with icmpv6 addr-unreachable",
             "reject with icmpv6 port-unreachable", "reject with icmpv6 policy-fail", "reject with icmpv6 reject-route",
             "reject with icmpx port-unreachable", "reject with icmpx admin-prohibited", "reject with icmpx no-route",
             "reject with icmpx host-unreachable"]
    for hook in ("input", "output"):
        for host, family in (("127.0.0.1", socket.AF_INET), ("::1", socket.AF_INET6)):
            for kind in kinds:
                if family == socket.AF_INET6 and "icmp " in kind or family == socket.AF_INET and "icmpv6" in kind:
                    continue
                stream = server(family, socket.SOCK_STREAM, host)
                datagram = server(family, socket.SOCK_DGRAM, host)
                ports = stream.getsockname()[1], datagram.getsockname()[1]
                rules = ["tcp dport %d %s" % (ports[0], kind)]
                if "reset" not in kind:
                    rules.append("udp dport %d %s" % (ports[1], kind))
                table(base(rules, hook=hook))
                c = socket.socket(family, socket.SOCK_STREAM)
                # Linux hears an ICMPv6 error only when it answers the second SYN.
                c.settimeout(0.4 if kind == "drop" else 2.5)
                said = [failed(c.connect, (host, ports[0]))]
                if "reset" not in kind:
                    u = socket.socket(family, socket.SOCK_DGRAM)
                    u.settimeout(0.1)
                    u.connect((host, ports[1]))
                    said += ["udp", str(failed(u.send, b"hello")), str(failed(u.recv, 10)), str(failed(u.send, b"more"))]
                    got = failed(datagram.recv, 10)
                    said.append("arrived" if got == b"hello" else "arrived later" if isinstance(got, bytes) else "lost")
                    u.close()
                c.close()
                stream.close()
                datagram.close()
                print("%s %s %s: %s" % (hook, "IPv6" if ":" in host else "IPv4", kind, " ".join(said)))
    # A connection that rules cut in its middle, and one that they let go on.
    for rule in ("ct state established accept", "ct state new accept", "tcp flags syn accept"):
        s = server(socket.AF_INET, socket.SOCK_STREAM, "127.0.0.1")
        port = s.getsockname()[1]
        table(base([rule, "ct state new tcp dport %d accept" % port, "tcp dport %d reject with tcp reset" % port]))
        c = socket.socket()
        c.settimeout(0.5)
        said = failed(c.connect, ("127.0.0.1", port))
        try:
            peer = s.accept()[0]
            peer.settimeout(0.5)
            said += " %s %s" % (failed(c.send, b"hello"), failed(peer.recv, 10))
            said += " %s %s" % (failed(peer.send, b"back"), failed(c.recv, 10))
            peer.close()
        except OSError as error:
            said += " accept " + str(error)
        c.close()
        s.close()
        print("a connection with only `%s`: %s" % (rule, said))


def own():
    """Packets that the kernel makes itself pass the rules too."""
    one, two = V4

    def ping(family, host):
        six = family == socket.AF_INET6
        s = socket.socket(family, socket.SOCK_RAW, 58 if six else 1)
        s.settimeout(0.2)
        s.sendto(icmp(host, host, 128 if six else 8, rest=b"\0\x21\0\1")[1], (host, 0))
        while True:
            try:
                got = s.recv(200)
            except socket.timeout:
                return "no answer"
            except OSError as error:
                return str(error)
            if got[0 if six else 20] == (129 if six else 0):
                return "answered"
    for name, rule in (("nothing", ""), ("echo-request in", "icmp type echo-request drop"),
                       ("echo-reply out", "icmp type echo-reply drop"), ("v6 echo-reply out", "icmpv6 type echo-reply drop")):
        table(base([rule], hook="output" if "out" in name else "input"))
        print("drop %s: IPv4 %s, IPv6 %s" % (name, ping(socket.AF_INET, "127.0.0.1"), ping(socket.AF_INET6, "::1")))
    # The reset of a closed port, and the ICMP error of one.
    for name, rule in (("nothing", ""), ("resets out", "tcp flags rst drop"),
                       ("unreachables out", "icmp type destination-unreachable drop")):
        was = table(base([rule, 'tcp flags rst counter comment "reset"', 'icmp type destination-unreachable counter comment "unreachable"'], hook="output"))
        c = socket.socket()
        c.settimeout(0.3)
        said = failed(c.connect, ("127.0.0.1", 9))
        u = socket.socket(type=socket.SOCK_DGRAM)
        u.settimeout(0.1)
        u.connect(("127.0.0.1", 9))
        print("drop %s: tcp %s, udp %s %s" % (name, said, failed(u.send, b"x"), failed(u.recv, 5)))
        show("  counted", was)
    # A packet socket sees what the rules drop.
    p = socket.socket(17, socket.SOCK_DGRAM, socket.htons(0x0800))
    p.settimeout(0.2)
    p.bind(("lo", 0x0800))
    r = socket.socket(socket.AF_INET, socket.SOCK_RAW, 17)
    r.settimeout(0.2)
    table(base(["udp dport 77 drop"]))
    raw(one, two, udp(one, two, 4000, 77))
    print("dropped coming in: packet socket %s, raw socket %s" % (
        "sees it" if isinstance(failed(p.recv, 100), bytes) else "does not", "sees it" if isinstance(failed(r.recv, 100), bytes) else "does not"))
    while isinstance(failed(p.recv, 100), bytes):
        pass
    table(base(["udp dport 77 drop"], hook="output"))
    raw(one, two, udp(one, two, 4000, 77))
    print("dropped going out: packet socket %s" % ("sees it" if isinstance(failed(p.recv, 100), bytes) else "does not"))
    # Rejections are not made for ICMP errors, resets, or broadcasts.
    was = table(base(['icmp type { echo-request, destination-unreachable } reject', "tcp dport 9 reject with tcp reset"])
                + base(['%s %scounter comment "%s"' % (match, state and "ct state " + state + " ", name + state)
                        for match, name in (("icmp type destination-unreachable", "unreachable "), ("tcp flags & rst == rst", "reset "))
                        for state in ("", "new", "established", "related", "invalid")], hook="output"))
    raw(one, two, icmp(one, two, 8))
    was = show("reject an echo request", was)
    raw(one, two, icmp(one, two, 3, 1, b"\0\0\0\0", packet(two, one, *udp(two, one, 1, 2))))
    was = show("reject an unreachable", was)
    raw(one, two, tcp(one, two, 4000, 9, SYN, 5))
    was = show("reject a SYN", was)
    raw(one, two, tcp(one, two, 4000, 9, RST, 6))
    was = show("reject a RST", was)
    raw(one, two, tcp(one, two, 4000, 9, ACK, 5, 6))
    was = show("reject an ACK", was)
    raw(one, two, tcp(one, two, 4000, 9, FIN | ACK, 5, 6, b"abc"))
    show("reject a FIN with data", was)


def limits():
    """How many of 40 packets sent at once each limit lets pass."""
    one, two = V4
    for limit in ("rate 1/hour", "rate 1/hour burst 1 packets", "rate 5/hour", "rate 10/hour burst 7 packets", "rate over 5/hour",
                  "rate over 5/hour burst 20 packets", "rate 100 bytes/hour", "rate 330 bytes/hour burst 0 bytes",
                  "rate 100 bytes/hour burst 330 bytes", "rate over 330 bytes/hour", "rate 1 kbytes/hour"):
        was = table(base(['udp dport 9 limit %s counter comment "passed"' % limit]))
        for _ in range(40):
            raw(one, two, udp(one, two, 4000, 9))
        show("limit " + limit, was)
    was = table(base(['udp dport 9 limit rate 10/second burst 1 packets counter comment "passed"']))
    raw(one, two, udp(one, two, 4000, 9))
    time.sleep(0.15)
    raw(one, two, udp(one, two, 4000, 9))
    raw(one, two, udp(one, two, 4000, 9))
    show("a packet, 150 ms, and two", was)


def fragments():
    """A packet in pieces is filtered whole."""
    one, two = V4
    data = udp(one, two, 4000, 9, b"y" * 100)[1]
    for name, rules in (("a rule for its port", ['udp dport 9 counter comment "port"', 'counter comment "all"']),
                        ("a rule for pieces", ['ip frag-off & 0x3fff != 0 counter comment "pieces"', 'counter comment "all"'])):
        was = table(base(rules))
        raw(one, two, (17, data[:56]), fragment=0x2000)
        was = show(name + ", first piece", was)
        raw(one, two, (17, data[56:]), fragment=7)
        was = show(name + ", second piece", was)
    s = server(socket.AF_INET, socket.SOCK_DGRAM, "127.0.0.2")
    port = s.getsockname()[1]
    data = udp(one, two, 4000, port, b"z" * 100)[1]
    for verdict in ("accept", "drop"):
        table(base(["udp dport %d %s" % (port, verdict)]))
        raw(one, two, (17, data[56:]), fragment=7, ident=9)
        raw(one, two, (17, data[:56]), fragment=0x2000, ident=9)
        got = failed(s.recv, 200)
        print("in pieces, last first, %s: %s" % (verdict, "arrived" if isinstance(got, bytes) else got))


def timeouts():
    """An element with a timeout stops matching, and leaves the list."""
    one, two = V4
    was = table("\tset s { type inet_service; flags timeout; elements = { 9 timeout 1s, 10 } }\n"
                + base(['udp dport @s counter comment "in the set"']))
    for wait in (0, 1.2):
        time.sleep(wait)
        raw(one, two, udp(one, two, 4000, 9))
        raw(one, two, udp(one, two, 4000, 10))
        was = show("after %s seconds" % wait, was)
    print(subprocess.run(["nft", "list", "set", "inet", "t", "s"], text=True, capture_output=True).stdout)
    nft("add element inet t s { 9 timeout 10s }")
    raw(one, two, udp(one, two, 4000, 9))
    show("added again", was)
    # An interval, and what is for every other port, leave whole.
    was = table("\tmap m { type inet_service : verdict; flags interval, timeout; "
                "elements = { 9-12 timeout 1s : drop, 20-22 : drop, * timeout 1s : drop } }\n"
                + base(["udp dport vmap @m", 'counter comment "passed"']))
    for wait in (0, 1.2):
        time.sleep(wait)
        for port in (10, 21, 99):
            raw(one, two, udp(one, two, 4000, port))
            was = show("port %d after %s seconds" % (port, wait), was)
    print(subprocess.run(["nft", "list", "map", "inet", "t", "m"], text=True, capture_output=True).stdout)
    nft("add element inet t m { 50-60 : drop, 11-13 : drop }")
    for port in (10, 11, 55, 99):
        raw(one, two, udp(one, two, 4000, port))
        was = show("port %d, others added" % port, was)


def main():
    parts = {"states": states, "chains": chains, "matches": matches, "sockets": sockets, "own": own,
             "limits": limits, "fragments": fragments, "timeouts": timeouts}
    try:
        for name in sys.argv[1:] or parts:
            print("#### " + name)
            parts[name]()
    finally:
        nft("flush ruleset")


if __name__ == "__main__":
    main()
