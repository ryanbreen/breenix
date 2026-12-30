#!/usr/bin/env python3
"""What Linux says of packets that a stranger forges on the wire. For Debian alone.

It makes a network of its own: this host at one end of a cable, and at the other
end one that sends whatever it likes. tools/firewall-host-tests has the same cases
for Breenix, in connections.rs and in the tests of the packets' sources.
"""
import os
import socket
import struct
import subprocess
import time

from packets import ACK, FIN, RST, SYN, counters, icmp, nft, packet, tcp, udp

RULES = """flush ruleset
table inet t {
	chain wire { type filter hook prerouting priority -400; iif s0 counter comment "came"; }
	chain mine { type filter hook output priority -400; oif s0 meta mark != 1 drop; }
	chain input {
		type filter hook input priority 0; policy accept;
		iif lo accept
		ct state new counter comment "new"
		ct state established counter comment "established"
		ct state related counter comment "related"
		ct state invalid counter comment "invalid"
		ct state untracked counter comment "untracked"
	}
}
"""
MAC = {"s0": "02:00:00:00:00:01", "a0": "02:00:00:00:00:02"}


def ip(*words):
    subprocess.run(["ip", *words], check=True)


def cable():
    """The stranger's end of the cable to this host, as a packet socket."""
    here = os.open("/proc/self/ns/net", os.O_RDONLY)
    ip("link", "add", "s0", "address", MAC["s0"], "type", "veth", "peer", "name", "a0", "address", MAC["a0"])
    os.unshare(os.CLONE_NEWNET)
    there = os.open("/proc/self/ns/net", os.O_RDONLY)
    os.setns(here)
    ip("link", "set", "a0", "netns", "/proc/%d/fd/%d" % (os.getpid(), there))
    for address in ("10.0.0.1/24", "10.0.0.3/24", "fd00::1/64", "fd00::3/64"):
        ip("address", "add", address, "dev", "s0", *(["nodad"] if ":" in address else []))
    ip("link", "set", "s0", "up")
    for address in ("10.0.0.2", "fd00::2"):
        ip("neighbor", "add", address, "lladdr", MAC["a0"], "dev", "s0")
    os.setns(there)
    ip("link", "set", "a0", "up")
    sock = socket.socket(socket.AF_PACKET, socket.SOCK_RAW)
    sock.bind(("a0", 0))
    os.setns(here)
    time.sleep(1)
    return sock


OWN = {}


def out(source, target, made):
    """A packet that this host sends."""
    family, option = (socket.AF_INET6, 36) if ":" in source else (socket.AF_INET, socket.IP_HDRINCL)
    if family not in OWN:
        OWN[family] = socket.socket(family, socket.SOCK_RAW, 255)
        OWN[family].setsockopt(41 if family == socket.AF_INET6 else 0, option, 1)
        OWN[family].setsockopt(socket.SOL_SOCKET, 36, 1)
    OWN[family].sendto(packet(source, target, *made), (target, 0))


def main():
    stranger = cable()
    nft(RULES)
    port = [3000]

    def into(name, source, target, made, whole=None):
        """A packet of the stranger's, and what the rules see of it."""
        was = counters()
        mac = bytes.fromhex(MAC["s0"].replace(":", ""))
        if target in ("255.255.255.255", "10.0.0.255"):
            mac = b"\xff" * 6
        kind = 0x86DD if ":" in target else 0x0800
        stranger.send(mac + b"\2\0\0\0\0\2" + struct.pack(">H", kind) + (whole or packet(source, target, *made)))
        time.sleep(0.01)
        now = counters()
        seen = [state for state in now if state != "came" and now[state] != was.get(state)]
        print("  %-52s %s" % (name, " ".join(seen) or ("dropped" if now["came"] != was["came"] else "never came")))

    def fresh(title):
        port[0] += 1
        print(title)
        return port[0]

    for host, other, far, router in (("10.0.0.1", "10.0.0.3", "10.0.0.2", "10.0.0.9"), ("fd00::1", "fd00::3", "fd00::2", "fd00::9")):
        six = ":" in host
        kind = (1, 4) if six else (3, 3)

        def error(name, made, source, target, to=host, sender=router, edit=lambda whole: whole):
            whole = edit(packet(source, target, *made))
            into(name, sender, to, icmp(sender, to, *kind, b"\0\0\0\0", whole))

        print("#### " + ("IPv6" if six else "IPv4"))
        p = fresh("UDP that came in, and errors")
        ask, answer = udp(far, host, p, 53), udp(host, far, 53, p)
        into("the question", far, host, ask)
        error("about the question", ask, far, host)
        error("about the question, from its sender", ask, far, host, sender=far)
        error("about an answer that there was not", answer, host, far)
        out(host, far, answer)
        error("about the answer", answer, host, far)
        error("about the question, once it is answered", ask, far, host)

        p = fresh("UDP that went out, and errors")
        ask, answer = udp(host, far, p, 53), udp(far, host, 53, p)
        out(host, far, ask)
        error("about it", ask, host, far)
        error("about it, to another address of this host", ask, host, far, to=other)
        error("about an answer that did not come", answer, far, host)
        error("about another port", udp(host, far, p + 500, 53), host, far)
        lengths = (lambda n: lambda w: w[:4] + struct.pack(">H", n) + w[6:]) if six else (lambda n: lambda w: w[:2] + struct.pack(">H", n) + w[4:])
        error("with a length of 9999", ask, host, far, edit=lengths(9999))
        error("with a length of 0", ask, host, far, edit=lengths(0))
        head = 40 if six else 20
        error("with a UDP length of 9999", ask, host, far, edit=lambda w: w[:head + 4] + b"\x27\x0f" + w[head + 6:])
        error("with a UDP length of 0", ask, host, far, edit=lambda w: w[:head + 4] + b"\0\0" + w[head + 6:])
        error("with 8 bytes behind the header", ask, host, far, edit=lambda w: w[:head + 8])
        error("with 7", ask, host, far, edit=lambda w: w[:head + 7])
        into("the answer", far, host, answer)
        error("about the answer", answer, far, host)

        p = fresh("TCP that went out, and errors")
        out(host, far, tcp(host, far, p, 80, SYN, 100))
        error("about the SYN", tcp(host, far, p, 80, SYN, 100), host, far)
        error("about another number", tcp(host, far, p, 80, SYN, 90000000), host, far)
        into("SYN ACK", far, host, tcp(far, host, 80, p, SYN | ACK, 500, 101))
        out(host, far, tcp(host, far, p, 80, ACK, 101, 501, b"x" * 50))
        error("about the data", tcp(host, far, p, 80, ACK, 101, 501), host, far)
        error("about another number", tcp(host, far, p, 80, ACK, 90000000, 501), host, far)
        error("about the SYN ACK, which came in", tcp(far, host, 80, p, SYN | ACK, 500, 101), far, host)

        p = fresh("an echo that went out, and errors")
        ident = struct.pack(">HH", p, 1)
        out(host, far, icmp(host, far, 128 if six else 8, rest=ident))
        error("about it", icmp(host, far, 128 if six else 8, rest=ident), host, far)
        error("about a reply that did not come", icmp(far, host, 129 if six else 0, rest=ident), far, host)
        into("the reply", far, host, icmp(far, host, 129 if six else 0, rest=ident))

        def opened(title, begins):
            """A TCP connection that this host began, or the stranger."""
            p = fresh(title)
            mine, his = ((p, 80), (80, p)) if begins else ((80, p), (p, 80))
            sent = lambda flags, seq, ack: out(host, far, tcp(host, far, *mine, flags, seq, ack))
            came = lambda name, flags, seq, ack: into(name, far, host, tcp(far, host, *his, flags, seq, ack))
            if begins:
                sent(SYN, 100, 0)
                came("SYN ACK", SYN | ACK, 500, 101)
                sent(ACK, 101, 501)
            else:
                came("SYN", SYN, 500, 0)
                sent(SYN | ACK, 100, 501)
                came("ACK", ACK, 501, 101)
            return sent, came

        sent, came = opened("TCP that went out, open", True)
        came("SYN from there", SYN, 9000, 0)
        sent, came = opened("TCP that went out, reset by this host", True)
        sent(RST, 101, 0)
        came("SYN from there", SYN, 9000, 0)
        came("ACK from there", ACK, 9001, 1)
        sent, came = opened("TCP that went out, reset by the other", True)
        came("RST", RST, 501, 0)
        came("SYN from there", SYN, 9000, 0)
        sent, came = opened("TCP that went out, ended", True)
        sent(FIN | ACK, 101, 501)
        came("FIN", FIN | ACK, 501, 102)
        sent(ACK, 102, 502)
        came("SYN from there", SYN, 9000, 0)
        sent, came = opened("TCP that came in, reset by this host", False)
        sent(RST, 101, 0)
        came("SYN again", SYN, 9000, 0)
        sent, came = opened("TCP that came in, open", False)
        came("SYN again", SYN, 9000, 0)
        p = fresh("TCP that came in, its answer not known")
        into("SYN", far, host, tcp(far, host, p, 80, SYN, 500))
        out(host, far, tcp(host, far, 80, p, SYN | ACK, 100, 501))
        into("ACK of the byte before it", far, host, tcp(far, host, p, 80, ACK, 501, 100))
        into("ACK of the byte after it", far, host, tcp(far, host, p, 80, ACK, 501, 102))
        p = fresh("TCP, a SYN of both")
        out(host, far, tcp(host, far, p, 80, SYN, 100))
        into("SYN from there", far, host, tcp(far, host, 80, p, SYN, 500))

        p = fresh("sources")
        broad = [] if six else ["10.0.0.255", "255.255.255.255"]
        for source in ("::", "::1", "ff02::1", "::ffff:10.0.0.2", host, other, "fd00::77") if six else (
                "0.0.0.0", "0.1.2.3", "127.0.0.1", "224.0.0.1", "239.1.2.3", "240.0.0.1", "255.255.255.255", "10.0.0.255",
                "10.0.0.0", host, other, "10.0.0.77"):
            for target in [host] + broad:
                into("from %s to %s" % (source, target), source, target, udp(source, target, p, 53))
        into("from %s's port 53 to port %d" % (host, p), host, host, udp(host, host, 53, p))


if __name__ == "__main__":
    main()
