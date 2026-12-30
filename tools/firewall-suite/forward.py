#!/usr/bin/env python3
"""What a machine between two networks does with their packets: forwarding, and NAT.

The machine has both networks on one cable, 10.1.0.0/24 with fd01::/64, and
10.2.0.0/24 with fd02::/64, and is .1 and ::1 in each. This script is all the other
hosts on that cable. It sends one frame at a time and says what comes back. README.md
tells how to run it on Debian, where it makes the cable itself, and on Breenix, where
the cable is a socket of QEMU's. Names of parts choose what runs; without any, all do.
"""
import ctypes
import fcntl
import os
import re
import select
import shlex
import socket
import struct
import subprocess
import sys
import time

from packets import ACK, FIN, PSH, RST, SYN, address, icmp, packet, summed, tcp, total, udp

ROUTER = b"\2\0\0\0\0\1"
# Who is on the cable, and by which addresses. The last one never answers.
HOSTS = {
    "a": (b"\2\0\0\0\0\x0a", "10.1.0.2", "fd01::2"),
    "A": (b"\2\0\0\0\0\x1a", "10.1.0.3", "fd01::3"),
    "b": (b"\2\0\0\0\0\x0b", "10.2.0.2", "fd02::2"),
    "B": (b"\2\0\0\0\0\x1b", "10.2.0.3", "fd02::3"),
    "far": (b"\2\0\0\0\0\x0f", "10.2.0.9", "fd02::9"),
}
MACS = {mac: name for name, (mac, _, _) in HOSTS.items()}
FLAGS = ((SYN, "S"), (FIN, "F"), (RST, "R"), (PSH, "P"), (ACK, "."))


class Cable:
    """The other end of the machine's cable."""

    def __init__(self, sock, framed):
        self.sock, self.framed, self.held = sock, framed, b""

    def send(self, frame):
        frame = frame.ljust(60, b"\0")
        self.sock.sendall(struct.pack(">I", len(frame)) + frame if self.framed else frame)

    def receive(self, wait):
        """The next frame, or None when none comes in time."""
        end = time.monotonic() + wait
        while True:
            if self.framed and len(self.held) >= 4:
                size = struct.unpack(">I", self.held[:4])[0]
                if len(self.held) >= 4 + size:
                    frame, self.held = self.held[4:4 + size], self.held[4 + size:]
                    return frame
            left = end - time.monotonic()
            if left <= 0 or not select.select([self.sock], [], [], left)[0]:
                return None
            data = self.sock.recv(65536)
            if not self.framed:
                return data
            if not data:
                sys.exit("the cable is gone")
            self.held += data


def cable_here():
    """On Debian: a cable from this namespace to one that is all the other hosts'."""
    def ip(*words):
        subprocess.run(["ip", *words], check=True)

    here = os.open("/proc/self/ns/net", os.O_RDONLY)
    ip("link", "add", "eth0", "address", ROUTER.hex(":"), "type", "veth", "peer", "name", "peer0")
    os.unshare(os.CLONE_NEWNET)
    there = os.open("/proc/self/ns/net", os.O_RDONLY)
    os.setns(here)
    ip("link", "set", "peer0", "netns", "/proc/%d/fd/%d" % (os.getpid(), there))
    # Whatever this end sends is to have its checksum on the cable: SIOCETHTOOL, ETHTOOL_STXCSUM.
    value = ctypes.create_string_buffer(struct.pack("=II", 0x17, 0))
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as any_socket:
        fcntl.ioctl(any_socket, 0x8946, struct.pack("=16sQ16x", b"eth0", ctypes.addressof(value)))
    ip("link", "set", "eth0", "up")
    os.setns(there)
    ip("link", "set", "peer0", "up", "promisc", "on")
    sock = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
    sock.bind(("peer0", 0))
    os.setns(here)
    return Cable(sock, False)


class Lab:
    def __init__(self, cable, prefix):
        self.cable, self.prefix = cable, prefix
        self.router = ROUTER
        self.known = set()
        self.redirects = False
        self.quiet = 0.12 if not prefix else 0.25

    def run(self, command, text=None):
        """Run a line of the shell on the machine."""
        words = self.prefix + [shlex.quote(command)] if self.prefix else ["sh", "-c", command]
        done = subprocess.run(words, input=text, text=True, capture_output=True)
        return done.stdout + done.stderr

    def nft(self, rules):
        said = self.run("nft -f -", "flush ruleset\n" + rules)
        if said.strip():
            print("nft:", said.strip())

    def narrow(self, host, mtu):
        """Have the way to a host take no more than this. A cable of Linux's has one
        limit for both ways, so there it is the route's."""
        if self.prefix:
            self.run("ip link set eth0 mtu %d" % mtu)
        else:
            net = "-6 route replace fd02::/64" if ":" in host else "route change 10.2.0.0/24"
            self.run("ip %s dev eth0 %s mtu lock %d" % (net, "metric 256" if ":" in host else "", mtu))

    def start(self, command):
        words = self.prefix + [shlex.quote(command)] if self.prefix else ["sh", "-c", command]
        return subprocess.Popen(words, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def frame(self, host, whole, to=None):
        kind = b"\x86\xdd" if whole[0] >> 4 == 6 else b"\x08\0"
        self.cable.send((to or self.router) + HOSTS[host][0] + kind + whole)

    def neighborly(self, frame):
        """Answer a question for an address of one of the hosts. Whether it was one."""
        kind, body = frame[12:14], frame[14:]
        if kind == b"\x08\x06":
            for mac, four, _ in HOSTS.values():
                if body[6:8] == b"\0\1" and body[24:28] == address(four):
                    self.cable.send(frame[6:12] + mac + kind + body[:6] + b"\0\2" + mac + body[24:28] + body[8:18])
            return True
        if kind != b"\x86\xdd":
            return kind != b"\x08\0"
        if body[6] == 58 and body[40] == 135:
            for mac, _, six in HOSTS.values():
                if body[48:64] == address(six) and any(body[8:24]):
                    asker = socket.inet_ntop(socket.AF_INET6, body[8:24])
                    said = struct.pack(">BBHI", 136, 0, 0, 0x60000000) + address(six) + b"\2\1" + mac
                    whole = packet(six, asker, 58, summed(six, asker, 58, said, 2), ttl=255)
                    self.cable.send(frame[6:12] + mac + kind + whole)
        if body[6] == 58 and body[40] == 137:
            # Linux cannot be told to send no redirects of IPv6's, and has no fixed time between them.
            return not self.redirects
        # What hosts say about themselves, and to groups.
        return body[24] == 0xFF or body[6] == 0 or body[6] == 58 and body[40] in range(130, 137)

    def comes(self, wait=None):
        """The IP packets that come from the machine until it is quiet, each with who gets it."""
        found = []
        while True:
            frame = self.cable.receive(self.quiet if wait is None else wait)
            if frame is None:
                return found
            if frame[6:12] == self.router and not self.neighborly(frame):
                size = struct.unpack(">H", frame[18:20])[0] + 40 if frame[14] >> 4 == 6 else struct.unpack(">H", frame[16:18])[0]
                found.append((MACS.get(frame[:6], frame[:6].hex(":")), frame[14:14 + size]))

    def port(self, number):
        if 4000 <= number <= 4002:
            return "4000-4002"
        return str(number) if number in self.known or number < 1024 else "?"

    def tell(self, whole, quoted=False):
        """An IP packet in words."""
        six = whole[0] >> 4 == 6
        family, words = (socket.AF_INET6, []) if six else (socket.AF_INET, [])
        if six:
            size, proto, ttl = struct.unpack(">HBB", whole[4:8])
            source, target, head = whole[8:24], whole[24:40], 40
            if proto == 44:
                place = struct.unpack(">H", whole[42:44])[0]
                words.append("frag %d%s" % (place & 0xFFF8, "+" if place & 1 else ""))
                proto, head = (whole[40] if place & 0xFFF8 == 0 else None), 48
            whole = whole[:40 + size]
        else:
            size, ident, place, ttl, proto = struct.unpack(">HHHBB", whole[2:10])
            source, target, head = whole[12:16], whole[16:20], (whole[0] & 15) * 4
            if total(whole[:head]):
                words.append("BAD HEADER")
            if place & 0x4000:
                words.append("df")
            if place & 0x3FFF:
                words.append("frag %d%s" % ((place & 0x1FFF) * 8, "+" if place & 0x2000 else ""))
            if place & 0x1FFF:
                proto = None
            whole = whole[:size]
        data = whole[head:]
        ends = [socket.inet_ntop(family, end) for end in (source, target)]
        part = any(word.startswith("frag") for word in words) or quoted
        about = ""
        if proto in (6, 17) and len(data) >= 8:
            sport, dport = struct.unpack(">HH", data[:4])
            ends = ["%s.%s" % pair for pair in zip(ends, (self.port(sport), self.port(dport)))]
            name = "udp" if proto == 17 else "tcp " + "".join(name for bit, name in FLAGS if len(data) > 13 and data[13] & bit)
            place = 6 if proto == 17 else 16
        elif proto in (1, 58) and len(data) >= 8:
            place = 2
            kind, code = data[0], data[1]
            name = "icmp %d/%d" % (kind, code)
            word = struct.unpack(">I", data[4:8])[0]
            error = kind < 128 if six else kind in (3, 4, 5, 11, 12)
            if kind in (0, 8, 128, 129):
                name += " id %s" % self.port(word >> 16)
            elif six and kind == 137:
                name += " via %s" % socket.inet_ntop(family, data[8:24])
            elif kind == 5 and not six:
                name += " via %s" % socket.inet_ntop(family, data[4:8])
            elif word:
                name += " %d" % word
            if error:
                about = " about [%s]" % self.tell(data[8:], True)
        else:
            name, place = "proto %s" % proto, None
        if place is not None and not part:
            zeroed = data[:place] + b"\0\0" + data[place + 2:]
            here = struct.unpack(">H", data[place:place + 2])[0]
            wants = struct.unpack(">H", summed(*(socket.inet_ntop(family, end) for end in (source, target)), proto, zeroed, place)[place:place + 2])[0]
            if (here or 0xFFFF) != (wants or 0xFFFF):
                words.append("no sum" if here == 0 and proto == 17 else "BAD SUM")
        words = "".join(" " + word for word in words)
        size = "" if quoted else " len %d" % size
        return "%s > %s %s ttl %d%s%s%s" % (ends[0], ends[1], name, ttl, words, size, about)

    def show(self, title, found):
        for who, whole in found or [("", b"")]:
            print("  %-44s %s" % (title, "%s: %s" % (who, self.tell(whole)) if whole else "nothing"))
            title = ""

    def via(self, title, host, whole, to=None):
        """Send a packet from a host by the machine, and show what comes of it."""
        self.frame(host, whole, to)
        found = self.comes()
        self.show(title, found)
        return [whole for _, whole in found]


QUIET = "for f in all eth0; do echo 0 >/proc/sys/net/ipv4/conf/$f/send_redirects; done"


def set_up(lab):
    lab.nft("")
    for line in ("ip addr add 10.1.0.1/24 dev eth0", "ip addr add 10.2.0.1/24 dev eth0",
                 "ip -6 addr add fd01::1/64 dev eth0 nodad", "ip -6 addr add fd02::1/64 dev eth0 nodad",
                 "ip route del default", "echo 0 >/proc/sys/net/ipv6/conf/eth0/accept_ra",
                 "ip -6 route del default", "ip route add 10.9.0.0/16 via 10.2.0.9",
                 "ip -6 route add fd09::/64 via fd02::9"):
        lab.run(line)
    lab.comes(1.5)
    # The machine's own address on the cable, which QEMU chooses on Breenix.
    lab.router = bytes.fromhex(re.search(r"ether ([0-9a-f:]+)", lab.run("ip link show eth0"))[1].replace(":", ""))
    lab.comes(0.5)


def forwards(lab, on):
    lab.run("echo %d >/proc/sys/net/ipv4/ip_forward; echo %d >/proc/sys/net/ipv6/conf/all/forwarding" % (on, on))


FAMILIES = (("10.1.0.2", "10.2.0.2", "10.9.0.5", "10.1.0.1", "10.2.0.66", "203.0.113.5"),
            ("fd01::2", "fd02::2", "fd09::5", "fd01::1", "fd02::66", "2001:db8::5"))


def settings(lab):
    """What the files of /proc/sys say, and what a change of one does to the others."""
    names = ["ipv4/ip_forward"] + ["ipv%d/conf/%s/forwarding" % (v, dev) for v in (4, 6) for dev in ("all", "default", "eth0", "lo")]
    names += ["ipv4/conf/%s/send_redirects" % dev for dev in ("all", "default", "eth0", "lo")]
    read = "cd /proc/sys/net; for f in %s; do cat $f; done" % " ".join(names)

    def told(title):
        said = lab.run(read).split()
        print("  %-44s %s" % (title, " ".join(said)))

    forwards(lab, 0)
    told("off")
    for name, value in (("ipv4/ip_forward", 1), ("ipv4/conf/eth0/forwarding", 0), ("ipv4/ip_forward", 1), ("ipv4/ip_forward", 0),
                        ("ipv4/conf/eth0/forwarding", 1), ("ipv4/ip_forward", 0), ("ipv4/conf/all/forwarding", 1),
                        ("ipv4/conf/default/forwarding", 0), ("ipv4/conf/all/forwarding", 0), ("ipv4/ip_forward", 5), ("ipv4/ip_forward", 0),
                        ("ipv6/conf/all/forwarding", 1), ("ipv6/conf/eth0/forwarding", 0), ("ipv6/conf/all/forwarding", 1),
                        ("ipv6/conf/all/forwarding", 0), ("ipv6/conf/eth0/forwarding", 1), ("ipv6/conf/all/forwarding", 0),
                        ("ipv4/conf/eth0/send_redirects", 0), ("ipv4/conf/eth0/send_redirects", 1), ("ipv4/ip_forward", "x")):
        said = lab.run("echo %s >/proc/sys/net/%s" % (value, name)).strip()
        told("%s = %s%s" % (name, value, " " + said.split(":")[-1].strip() if said else ""))


def forwarding(lab):
    for a, b, beyond, here, dead, nowhere in FAMILIES:
        six = ":" in a
        print("#### " + ("IPv6" if six else "IPv4"))
        lab.known = {5000, 5001}
        ask = lambda src, dst, **how: packet(src, dst, *udp(src, dst, 5000, 53), **how)
        forwards(lab, 0)
        lab.via("while it is off", "a", ask(a, b))
        forwards(lab, 1)
        time.sleep(1)
        lab.via("to the other network", "a", ask(a, b))
        time.sleep(1)
        lab.via("and back", "b", packet(b, a, *udp(b, a, 53, 5000)))
        lab.via("TCP", "a", packet(a, b, *tcp(a, b, 5000, 80, SYN, 7)))
        lab.via("an echo", "a", packet(a, b, *icmp(a, b, 128 if six else 8)))
        lab.via("another protocol", "a", packet(a, b, 47, b"whatever"))
        lab.via("past the next router", "a", ask(a, beyond))
        lab.via("a wrong sum is not its business", "a", packet(a, b, *udp(a, b, 5000, 53, bad=True)))
        time.sleep(1)
        lab.via("no hop left", "a", ask(a, b, ttl=1))
        time.sleep(1)
        lab.via("none at all", "a", ask(a, b, ttl=0))
        time.sleep(1)
        lab.via("two left", "a", ask(a, b, ttl=2))
        lab.via("one left, to this machine", "a", packet(a, here, *icmp(a, here, 128 if six else 8), ttl=1))
        time.sleep(1)
        lab.via("no route", "a", ask(a, nowhere))
        time.sleep(1)
        lab.via("no route, and no hop left", "a", ask(a, nowhere, ttl=1))
        time.sleep(1)
        big = lambda n, src, dst: packet(src, dst, *udp(src, dst, 5000, 53, b"x" * n), **({} if six else {"fragment": 0x4000}))
        lab.narrow(b, 1300)
        lab.via("too big, not to be cut", "a", big(1400, a, b))
        time.sleep(1)
        lab.via("as big as can be", "a", big(1300 - (48 if six else 28), a, b))
        if not six:
            lab.via("too big, and cut", "a", packet(a, b, *udp(a, b, 5000, 53, b"x" * 1400)))
        lab.narrow(b, 1500)
        if not six:
            whole = udp(a, b, 5000, 53, b"y" * 1400)[1]
            lab.via("a first fragment", "a", packet(a, b, 17, whole[:800], fragment=0x2000))
            lab.via("the last one", "a", packet(a, b, 17, whole[800:], fragment=100))
        print("  sources that cannot be")
        wrong = ("::", "::1", "ff02::1", "::ffff:10.1.0.2", "fe80::2", here, "fd02::1") if six else (
            "0.0.0.0", "0.1.2.3", "127.0.0.1", "224.0.0.1", "240.0.0.1", "255.255.255.255", "10.1.0.255", "10.1.0.0", "169.254.1.2", here, "10.2.0.1")
        for source in wrong:
            time.sleep(1.1 if six else 0.6)
            lab.via("from " + source, "a", ask(source, b))
        for source in ("fd77::7",) if six else ("192.0.2.7", "10.2.0.77"):
            lab.via("from " + source, "a", ask(source, b))
        print("  destinations")
        targets = ("ff0e::1:2", "fe80::77", "::1", "::") if six else (
            "10.2.0.255", "255.255.255.255", "224.0.0.9", "239.1.2.3", "127.0.0.1", "0.0.0.0", "240.0.0.1", "169.254.1.2")
        for target in targets:
            time.sleep(1.1 if six else 0.6)
            lab.via("to " + target, "a", ask(a, target))
        lab.via("in a frame to everybody", "a", ask(a, b), to=b"\xff" * 6)
        if not six:
            head = ask(a, b)
            record = b"\x07\x0b\x04" + bytes(8) + b"\0"
            for name, option in (("record the route", record), ("a loose source route", b"\x83\x07\x04" + address("10.2.0.9") + b"\0")):
                time.sleep(1)
                size = 20 + len(option) + len(head) - 20
                made = bytes([0x40 | (20 + len(option)) // 4]) + head[1:2] + struct.pack(">H", size) + head[4:10] + b"\0\0" + head[12:20] + option
                made = made[:10] + struct.pack(">H", total(made)) + made[12:] + head[20:]
                got = lab.via(name, "a", made)
                for whole in got[:1]:
                    print("      options", whole[20:(whole[0] & 15) * 4].hex())
        print("  a neighbor that does not answer")
        time.sleep(1)
        lab.frame("a", ask(a, dead))
        lab.show("within 5 seconds", lab.comes(5))


# One address or more of each kind in IANA's registries of special-purpose addresses, of
# those for groups, and of two kinds that IPv6 has given up.
KINDS = (("0.0.0.0", "0.1.2.3", "10.77.0.1", "100.64.0.1", "127.0.0.1", "169.254.1.2", "172.16.0.1", "192.0.0.1", "192.0.0.8", "192.0.0.9",
          "192.0.0.170", "192.0.2.1", "192.31.196.1", "192.52.193.1", "192.88.99.1", "192.168.0.1", "192.175.48.1", "198.18.0.1",
          "198.51.100.1", "203.0.113.1", "224.0.0.9", "232.1.2.3", "239.1.2.3", "240.0.0.1", "255.255.255.255"),
         ("::", "::1", "::10.1.0.9", "::ffff:10.1.0.9", "64:ff9b::a01:9", "64:ff9b:1::1", "100::1", "100:0:0:1::1", "2001::1", "2001:1::1",
          "2001:2::1", "2001:3::1", "2001:4:112::1", "2001:10::1", "2001:20::1", "2001:30::1", "2001:db8::1", "2002:a01:9::1",
          "2620:4f:8000::1", "3fff::1", "5f00::1", "fc00::1", "fe80::77", "fec0:1::1", "ff02::77", "ff05::77", "ff0e::77"))


def kinds(lab):
    """Packets from and to each kind of address, with a route to all of them, and those
    that say themselves by which hosts they go."""
    forwards(lab, 1)
    lab.known = {5000}
    lab.run("ip route add default via 10.2.0.9; ip -6 route add default via fd02::9")
    for (a, b, beyond, here, dead, nowhere), addresses in zip(FAMILIES, KINDS):
        six = ":" in a
        print("#### " + ("IPv6" if six else "IPv4"))
        for addr in addresses:
            time.sleep(0.3)
            lab.via("from " + addr, "a", packet(addr, b, *udp(addr, b, 5000, 53)))
            lab.via("to " + addr, "a", packet(a, addr, *udp(a, addr, 5000, 53)))
    a, b, beyond, here, dead, nowhere = FAMILIES[1]
    lab.comes(4)
    for left in (1, 0):
        for target in (b, here):
            for kind in (0, 2, 3, 4, 99):
                time.sleep(1.1)
                head = struct.pack(">BBBBI", 17, 2, kind, left, 0) + address(beyond)
                lab.via("type %d with %d left, to %s" % (kind, left, target), "a", packet(a, target, 43, head + udp(a, beyond if left else target, 5000, 53)[1]))
    said = struct.pack(">BBHI", 136, 0, 0, 0x20000000) + address(here) + b"\2\1" + HOSTS["a"][0]
    lab.via("this machine's own advertisement", "a", packet(here, b, 58, summed(here, b, 58, said, 2), ttl=255))
    lab.run("ip route del default; ip -6 route del default")


def redirects(lab):
    forwards(lab, 1)
    lab.redirects = True
    lab.run("echo 1 >/proc/sys/net/ipv4/conf/all/send_redirects; echo 1 >/proc/sys/net/ipv4/conf/eth0/send_redirects")
    lab.known = {5000}
    for a, b, beyond, here, dead, nowhere in FAMILIES:
        six = ":" in a
        print("#### " + ("IPv6" if six else "IPv4"))
        near = "fd01::3" if six else "10.1.0.3"
        lab.run("ip %s route add %s via %s" % (("-6", "fd08::/64", near) if six else ("", "10.8.0.0/16", near)))
        ask = lambda src, dst: packet(src, dst, *udp(src, dst, 5000, 53))
        time.sleep(2)
        lab.via("to its own network", "a", ask(a, near))
        time.sleep(2)
        lab.via("past another router there", "a", ask(a, "fd08::1" if six else "10.8.0.1"))
        time.sleep(2)
        lab.via("to the other network", "a", ask(a, b))
        lab.via("at once again", "a", ask(a, b))
        time.sleep(2)
        lab.via("from far away", "far", ask("fd09::5" if six else "10.9.0.5", b))
        time.sleep(2)
        lab.nft("table inet t { chain f { type filter hook forward priority 0; policy drop; }; }")
        lab.via("a packet that no rule lets through", "a", ask(a, b))
        time.sleep(2)
        lab.nft("table inet t { chain p { type nat hook postrouting priority 100; masquerade; }; }")
        lab.via("one that is translated", "a", ask(a, b))
        lab.nft("")
    lab.redirects = False
    lab.run(QUIET)


COUNTED = re.compile(r'packets (\d+) bytes (\d+)(?=[^\n]*comment "([^"]*)")')


def counted(lab, was=None):
    """What each counter with a comment has more than before."""
    now = {name: (int(p), int(b)) for p, b, name in COUNTED.findall(lab.run("nft list ruleset"))}
    said = []
    for name, (packets, size) in now.items():
        old = (was or {}).get(name, (0, 0))
        if (packets, size) != old:
            said.append("%s %d/%d" % (name, packets - old[0], size - old[1]))
    print("      counted: " + (", ".join(said) or "nothing"))
    return now


HOOKS = """
table inet t {
	chain pre { type filter hook prerouting priority -150; ip saddr 10.0.2.0/24 accept; iif eth0 meta l4proto { tcp, udp, icmp } counter comment "pre"; }
	chain in { type filter hook input priority 0; ip saddr 10.0.2.0/24 accept; iif eth0 meta l4proto { tcp, udp, icmp } counter comment "in"; }
	chain through { type filter hook forward priority 0;
		ip ttl 63 counter comment "ttl 63"
		ip6 hoplimit 63 counter comment "hoplimit 63"
		iif eth0 oif eth0 counter comment "both ways eth0"
		ct state new counter comment "new"
		ct state established counter comment "established"
		ct state related counter comment "related"
		ct state invalid counter comment "invalid"
		udp dport 99 drop
		udp dport 98 reject
		tcp dport 97 reject with tcp reset
	}
	chain out { type filter hook output priority 0; ip saddr 10.0.2.0/24 accept; oif eth0 meta l4proto { tcp, udp, icmp } counter comment "out"; }
	chain post { type filter hook postrouting priority 150; ip saddr 10.0.2.0/24 accept; oif eth0 meta l4proto { tcp, udp, icmp } counter comment "post"; }
}
"""


def hooks(lab):
    """Which chains a packet meets, and what the rules on forward do."""
    forwards(lab, 1)
    lab.known = {5040, 5041, 5042, 5043, 5044, 5045}
    for a, b, beyond, here, dead, nowhere in FAMILIES:
        six = ":" in a
        print("#### " + ("IPv6" if six else "IPv4"))
        lab.nft(HOOKS)
        was = counted(lab)

        def step(title, host, whole):
            nonlocal was
            lab.via(title, host, whole)
            was = counted(lab, was)

        step("to this machine", "a", packet(a, here, *icmp(a, here, 128 if six else 8)))
        step("through it", "a", packet(a, b, *udp(a, b, 5040, 53)))
        step("back", "b", packet(b, a, *udp(b, a, 53, 5040)))
        step("SYN", "a", packet(a, b, *tcp(a, b, 5041, 80, SYN, 100)))
        step("SYN ACK", "b", packet(b, a, *tcp(b, a, 80, 5041, SYN | ACK, 500, 101)))
        step("ACK", "a", packet(a, b, *tcp(a, b, 5041, 80, ACK, 101, 501)))
        step("data out of the window", "b", packet(b, a, *tcp(b, a, 80, 5041, ACK, 90000000, 101)))
        asked = packet(a, b, *udp(a, b, 5040, 53))
        error = (1, 4) if six else (3, 3)
        step("an error about it", "b", packet(b, a, *icmp(b, a, *error, b"\0\0\0\0", asked)))
        step("one about nothing", "b", packet(b, a, *icmp(b, a, *error, b"\0\0\0\0", packet(a, b, *udp(a, b, 9, 9)))))
        step("an answer to nothing", "b", packet(b, a, *tcp(b, a, 80, 5043, SYN | ACK, 500, 101)))
        time.sleep(1)
        step("dropped", "a", packet(a, b, *udp(a, b, 5042, 99)))
        step("rejected", "a", packet(a, b, *udp(a, b, 5042, 98)))
        step("rejected with a reset", "a", packet(a, b, *tcp(a, b, 5042, 97, SYN, 100)))
        time.sleep(1)
        step("no hop left", "a", packet(a, b, *udp(a, b, 5044, 53), ttl=1))
        whole = udp(a, b, 5045, 53, b"y" * 1400)[1]
        if six:
            pieces = [struct.pack(">BBHI", 17, 0, at | (at == 0), 77) + whole[at:at + 800] for at in (0, 800)]
            step("the first half of a packet", "a", packet(a, b, 44, pieces[0]))
            step("the other half", "a", packet(a, b, 44, pieces[1]))
        else:
            step("the first half of a packet", "a", packet(a, b, 17, whole[:800], fragment=0x2000))
            step("the other half", "a", packet(a, b, 17, whole[800:], fragment=100))
    lab.nft("")


NAT = """
table inet n {
	chain pre { type nat hook prerouting priority dstnat;
		ip daddr 10.2.0.1 tcp dport 80 dnat ip to 10.1.0.2:8080 comment "web"
		ip daddr 10.2.0.1 udp dport 81 dnat ip to 10.1.0.2 comment "same port"
		ip6 daddr fd02::1 tcp dport 80 dnat ip6 to [fd01::2]:8080
		ip6 daddr fd02::1 udp dport 81 dnat ip6 to fd01::2
		udp dport 82 redirect to :3000
		tcp dport 83 redirect to :3001
		udp dport 84 redirect to :3002
		udp dport 85 redirect to :3002-3004
	}
	chain post { type nat hook postrouting priority srcnat;
		ip saddr 10.1.0.0/24 ip daddr 10.2.0.0/24 udp dport 70 snat ip to 10.2.0.1:4000-4002
		ip saddr 10.1.0.0/24 ip daddr 10.2.0.0/24 udp dport 71 snat ip to 10.2.0.50
		ip6 saddr fd01::/64 ip6 daddr fd02::/64 udp dport 70 snat ip6 to [fd02::1]:4000-4002
		ip6 saddr fd01::/64 ip6 daddr fd02::/64 udp dport 71 snat ip6 to fd02::50
		ip saddr 10.1.0.0/24 oif eth0 ip daddr != 10.1.0.0/24 masquerade
		ip6 saddr fd01::/64 oif eth0 ip6 daddr != fd01::/64 masquerade
	}
}
"""


def swapped(whole):
    """An answer to a UDP packet or an echo, from whom it came to."""
    six = whole[0] >> 4 == 6
    family, at, size, head = (socket.AF_INET6, 8, 16, 40) if six else (socket.AF_INET, 12, 4, (whole[0] & 15) * 4)
    source, target = (socket.inet_ntop(family, whole[at + n * size:at + (n + 1) * size]) for n in (0, 1))
    proto, data = whole[6] if six else whole[9], whole[head:]
    if proto == 17:
        sport, dport = struct.unpack(">HH", data[:4])
        return packet(target, source, *udp(target, source, dport, sport, data[8:]))
    return packet(target, source, *icmp(target, source, 129 if six else 0, 0, data[4:8], data[8:]))


def resealed(source, target, proto, data, at):
    return proto, summed(source, target, proto, data[:at] + b"\0\0" + data[at + 2:], at)


def nat(lab):
    forwards(lab, 1)
    for a, b, beyond, here, dead, nowhere in FAMILIES:
        six = ":" in a
        print("#### " + ("IPv6" if six else "IPv4"))
        lab.known = {5000, 5001, 5002, 5003, 5005, 5010, 5020, 5021, 5030, 5031, 5032, 5033, 5034, 8080, 3000, 3001, 3002, 3003, 3004}
        lab.nft(NAT)
        near, other, there = ("fd01::3", "fd02::3", "fd02::1") if six else ("10.1.0.3", "10.2.0.3", "10.2.0.1")
        error, slow, echo = ((1, 4), (3, 0), 128) if six else ((3, 3), (11, 0), 8)
        print("  a masqueraded client")
        got = lab.via("UDP", "a", packet(a, b, *udp(a, b, 5000, 53)))
        for whole in got[:1]:
            lab.via("the answer", "b", swapped(whole))
            lab.via("an error of the server's about it", "b", packet(b, there, *icmp(b, there, *error, b"\0\0\0\0", whole)))
            lab.via("one of a router's on the way", "far", packet("fd02::9" if six else "10.2.0.9", there, *icmp("fd02::9" if six else "10.2.0.9", there, *slow, b"\0\0\0\0", whole)))
            lab.via("one that cuts the packet short", "b", packet(b, there, *icmp(b, there, *error, b"\0\0\0\0", whole[:48 if six else 28])))
        lab.via("an answer from another host", "B", packet(other, there, *udp(other, there, 53, 5000)))
        got = lab.via("another client, by the same port", "A", packet(near, b, *udp(near, b, 5000, 53)))
        for whole in got[:1]:
            print("      it has %s" % ("a port of its own" if whole[(40 if six else 20):(42 if six else 22)] != struct.pack(">H", 5000) else "THE SAME PORT"))
            lab.via("the answer to that one", "b", swapped(whole))
        got = lab.via("an echo", "a", packet(a, b, *icmp(a, b, echo, 0, struct.pack(">HH", 5005, 1))))
        for whole in got[:1]:
            lab.via("its answer", "b", swapped(whole))
        got = lab.via("an echo of the other with the same number", "A", packet(near, b, *icmp(near, b, echo, 0, struct.pack(">HH", 5005, 1))))
        for whole in got[:1]:
            lab.via("its answer", "b", swapped(whole))
        lab.via("SYN", "a", packet(a, b, *tcp(a, b, 5001, 22, SYN, 100)))
        lab.via("SYN ACK", "b", packet(b, there, *tcp(b, there, 22, 5001, SYN | ACK, 500, 101)))
        lab.via("data", "a", packet(a, b, *tcp(a, b, 5001, 22, ACK | PSH, 101, 501, b"odd")))
        lab.via("a sum that is wrong stays wrong", "a", packet(a, b, *tcp(a, b, 5001, 22, ACK | PSH, 104, 501, b"odd", bad=True)))
        lab.via("its reset", "b", packet(b, there, *tcp(b, there, 22, 5001, RST | ACK, 501, 104)))
        if not six:
            made = udp(a, b, 5010, 53)
            lab.via("UDP without a sum", "a", packet(a, b, 17, made[1][:6] + b"\0\0" + made[1][8:]))
        lab.via("another protocol", "a", packet(a, b, 47, b"whatever"))
        made = tcp(a, b, 5002, 22, SYN, 100)[1]
        for size in (4, 15):
            lab.via("TCP whose header is %d words" % size, "a", packet(a, b, *resealed(a, b, 6, made[:12] + bytes([size << 4]) + made[13:], 16)))
        for size in (7, 100):
            lab.via("UDP that says it has %d bytes" % size, "a", packet(a, b, *udp(a, b, 5002, 53, length=size)))
        time.sleep(1)
        lab.via("no hop left", "a", packet(a, b, *udp(a, b, 5002, 53), ttl=1))
        print("  a server behind it")
        lab.via("SYN from outside", "b", packet(b, there, *tcp(b, there, 5003, 80, SYN, 100)))
        lab.via("SYN ACK of the server's", "a", packet(a, b, *tcp(a, b, 8080, 5003, SYN | ACK, 500, 101)))
        lab.via("ACK", "b", packet(b, there, *tcp(b, there, 5003, 80, ACK, 101, 501)))
        got = lab.via("data", "b", packet(b, there, *tcp(b, there, 5003, 80, ACK | PSH, 101, 501, b"hello")))
        for whole in got[:1]:
            big = (2, 0, struct.pack(">I", 1280)) if six else (3, 4, struct.pack(">I", 1200))
            lab.via("the server finds it too big", "a", packet(a, b, *icmp(a, b, *big, whole)))
        got = lab.via("UDP to the same port of it", "b", packet(b, there, *udp(b, there, 5003, 81)))
        for whole in got[:1]:
            lab.via("the answer", "a", swapped(whole))
            lab.via("an error about it", "a", packet(a, b, *icmp(a, b, *error, b"\0\0\0\0", whole)))
        print("  this machine's own port")
        lab.via("UDP to a port with nobody", "a", packet(a, here, *udp(a, here, 5020, 82)))
        lab.via("TCP to a port with nobody", "a", packet(a, here, *tcp(a, here, 5020, 83, SYN, 100)))
        lab.via("the same for another host's address", "a", packet(a, b, *tcp(a, b, 5021, 83, SYN, 100)))
        server = lab.start("python3 %s here %s 3002" % ("/suite/forward.py" if lab.prefix else os.path.abspath(__file__), "::" if six else "0.0.0.0"))
        time.sleep(1.5)
        lab.via("UDP to one with somebody", "a", packet(a, here, *udp(a, here, 5020, 84)))
        lab.via("and again", "a", packet(a, here, *udp(a, here, 5020, 84)))
        server.stdin.close()
        print("      " + " ".join(server.stdout.read().split()))
        print("  a range of ports")
        for port in (5030, 5031, 5032, 5033):
            got = lab.via("client's port %d" % port, "a", packet(a, b, *udp(a, b, port, 70)))
        lab.via("an address that is not this machine's", "a", packet(a, b, *udp(a, b, 5030, 71)))
        got = lab.comes(0.2)
        whole = udp(a, b, 5034, 53, b"y" * 1401)[1]
        print("  in pieces")
        if six:
            pieces = [packet(a, b, 44, struct.pack(">BBHI", 17, 0, at | (at == 0), 77) + whole[at:at + 800]) for at in (0, 800)]
        else:
            pieces = [packet(a, b, 17, whole[:800], fragment=0x2000), packet(a, b, 17, whole[800:], fragment=100)]
        lab.via("one", "a", pieces[0])
        lab.via("two", "a", pieces[1])
    lab.nft("")


GONE = """
table inet g {
	chain through { type filter hook forward priority 0;
		udp dport { 53, 71 } ct state new counter comment "UDP new"
		udp dport { 53, 71 } ct state established counter comment "UDP established"
		tcp dport 22 ct state new counter comment "TCP new"
		tcp dport 22 ct state established counter comment "TCP established"
	}
	chain post { type nat hook postrouting priority srcnat;
		ip saddr 10.1.0.0/24 ip daddr 10.2.0.0/24 udp dport 71 snat ip to 10.2.0.1
		ip6 saddr fd01::/64 ip6 daddr fd02::/64 udp dport 71 snat ip6 to fd02::1
		ip saddr 10.1.0.0/24 ip daddr 10.2.0.0/24 masquerade
		ip6 saddr fd01::/64 ip6 daddr fd02::/64 masquerade
	}
}
"""


def gone(lab):
    """What becomes of translated connections when this machine's address, or its
    interface, goes."""
    for a, b, beyond, here, dead, nowhere in FAMILIES:
        six = ":" in a
        print("#### " + ("IPv6" if six else "IPv4"))
        forwards(lab, 1)
        lab.known = {5000, 5001, 5002}
        lab.nft(GONE)
        there, spare = ("fd02::1", "fd02::7") if six else ("10.2.0.1", "10.2.0.7")
        change = lambda what, addr, size: lab.run("ip %s addr %s %s/%d dev eth0 %s" % ("-6" if six else "", what, addr, size, "nodad" if six and what == "add" else ""))
        was = counted(lab)

        def each(title):
            nonlocal was
            print("  " + title)
            got = lab.via("masqueraded UDP", "a", packet(a, b, *udp(a, b, 5000, 53)))
            got += lab.via("UDP with a written address", "a", packet(a, b, *udp(a, b, 5002, 71)))
            lab.via("masqueraded TCP", "a", packet(a, b, *tcp(a, b, 5001, 22, ACK | PSH, 101, 501, b"odd")))
            was = counted(lab, was)
            return got

        lab.via("SYN", "a", packet(a, b, *tcp(a, b, 5001, 22, SYN, 100)))
        lab.via("SYN ACK", "b", packet(b, there, *tcp(b, there, 22, 5001, SYN | ACK, 500, 101)))
        for whole in each("at first"):
            lab.via("an answer", "b", swapped(whole))
        change("add", spare, 64 if six else 25)
        lab.comes(0.5)
        each("with another address")
        change("del", there, 64 if six else 24)
        lab.comes(0.5)
        each("without the first")
        change("add", there, 64 if six else 24)
        change("del", spare, 64 if six else 25)
        lab.comes(0.5)
        each("with that again, and without the other")
        lab.run("ip link set eth0 down; ip link set eth0 up; ip addr add 10.1.0.1/24 dev eth0; ip addr add 10.2.0.1/24 dev eth0; "
                "ip -6 addr add fd01::1/64 dev eth0 nodad; ip -6 addr add fd02::1/64 dev eth0 nodad")
        lab.comes(3)
        each("after the interface was down")
    lab.nft("")
    set_up(lab)


def here(where, port):
    """On the machine: answer UDP at a port, from the address that was asked, until the input ends."""
    six = ":" in where
    sock = socket.socket(socket.AF_INET6 if six else socket.AF_INET, socket.SOCK_DGRAM)
    if six:
        sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
    # IP_PKTINFO is 8.
    sock.setsockopt(*((socket.IPPROTO_IPV6, socket.IPV6_RECVPKTINFO) if six else (socket.IPPROTO_IP, 8)), 1)
    sock.bind((where, int(port)))
    while True:
        ready = select.select([sock, sys.stdin], [], [], 30)[0]
        if sock not in ready:
            return
        data, asked, _, sender = sock.recvmsg(100, 200)
        print("got", data.decode(), "from", sender[0], sender[1], flush=True)
        sock.sendmsg([data.upper()], [part for part in asked if len(part[2]) in (12, 20)], 0, sender)


ORDER = """
table inet o {
	chain raw { type filter hook prerouting priority raw;
		udp dport 60 ct state new counter comment "raw new"
		udp dport 60 ct state invalid counter comment "raw invalid"
		udp dport 60 ct state untracked counter comment "raw untracked"
	}
	chain at { type filter hook prerouting priority -101; udp dport 60 counter comment "filter at -101"; }
	chain after { type filter hook prerouting priority -99; udp dport 3060 counter comment "filter at -99"; }
	chain n1 { type nat hook prerouting priority 300; udp dport 60 counter comment "nat at 300"; udp dport 60 redirect to :3061; }
	chain n2 { type nat hook prerouting priority -150; udp dport 60 counter comment "nat at -150"; udp dport 60 accept; }
	chain n3 { type nat hook prerouting priority 200; udp dport 60 counter comment "nat at 200"; udp dport 60 redirect to :3060; }
	chain in { type filter hook input priority 0; udp dport 3060 ct status dnat counter comment "dnat"; udp dport 3060 ct status != dnat counter comment "not dnat"; }
	chain nin { type nat hook input priority 0;
		meta nfproto ipv4 udp dport 3060 counter snat ip to 10.1.0.77 comment "nat in"
		meta nfproto ipv6 udp dport 3060 counter snat ip6 to fd01::77 comment "nat in 6"
	}
	chain later { type filter hook input priority 101; udp dport 3060 ip saddr 10.1.0.77 counter comment "after it"; udp dport 3060 ip6 saddr fd01::77 counter comment "after it 6"; }
}
"""


def order(lab):
    """Which of several chains comes first, and what each of them sees."""
    forwards(lab, 1)
    for a, b, beyond, here, dead, nowhere in FAMILIES:
        six = ":" in a
        print("#### " + ("IPv6" if six else "IPv4"))
        lab.known = {5060, 5061}
        lab.nft(ORDER)
        was = counted(lab)
        server = lab.start("python3 %s here %s 3060" % ("/suite/forward.py" if lab.prefix else os.path.abspath(__file__), "::" if six else "0.0.0.0"))
        time.sleep(1.5)
        lab.via("the first packet", "a", packet(a, here, *udp(a, here, 5060, 60)))
        was = counted(lab, was)
        lab.via("the second", "a", packet(a, here, *udp(a, here, 5060, 60)))
        was = counted(lab, was)
        server.stdin.close()
        print("      " + " ".join(server.stdout.read().split()))


OWN = """
table inet o {
	chain first { type filter hook output priority -101; udp dport 90 counter comment "before"; }
	chain out { type nat hook output priority -100;
		udp dport 90 dnat ip to 10.2.0.2:91
		udp dport 92 dnat ip to 10.1.0.1:3090
		ip daddr 127.0.0.1 udp dport 93 redirect to :3090
		meta nfproto ipv6 udp dport 94 dnat ip6 to [fd02::2]:91
		meta nfproto ipv6 udp dport 95 redirect to :3090
	}
	chain after { type filter hook output priority 0; udp dport 91 counter comment "after"; oif lo udp dport 3090 counter comment "to lo"; }
	chain post { type nat hook postrouting priority srcnat; oif eth0 udp dport 91 masquerade; oif eth0 udp dport 96 snat ip to 10.2.0.1:4000-4002; udp dport 97 snat ip to 10.1.0.1; }
}
"""


def own(lab):
    """What this machine's own programs send, translated."""
    lab.known = {3090, 5070}
    lab.nft(OWN)
    was = counted(lab)
    say = "python3 %s say " % ("/suite/forward.py" if lab.prefix else os.path.abspath(__file__))
    servers = [lab.start("python3 %s here %s 3090" % ("/suite/forward.py" if lab.prefix else os.path.abspath(__file__), where)) for where in ("0.0.0.0", "::")]
    time.sleep(1.5)
    for title, where, port in (("to another network's host", "10.9.0.5", 90), ("the same in IPv6", "fd09::5", 94), ("to this machine", "10.9.0.5", 92),
                               ("lo to another port", "127.0.0.1", 93), ("a wire's to this machine", "fd09::5", 95),
                               ("a range of ports", "10.2.0.2", 96), ("the other address", "10.2.0.2", 97)):
        program = lab.start(say + "%s %d" % (where, port))
        found = lab.comes(1.5)
        lab.show(title, found)
        for who, whole in found[:1]:
            lab.frame(who, swapped(whole))
        print("      heard: " + " ".join(program.communicate()[0].split()))
        was = counted(lab, was)
    for server in servers:
        server.stdin.close()
        print("      " + " ".join(re.sub(r"\d{5}", "?", line) for line in server.stdout.read().split()))


def say(where, port):
    """On the machine: ask somebody by UDP, and tell what the answer is and from whom."""
    sock = socket.socket(socket.AF_INET6 if ":" in where else socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(4)
    sock.sendto(b"hello", (where, int(port)))
    try:
        data, sender = sock.recvfrom(100)
        print(data.decode(), "from", sender[0], sender[1])
    except OSError as error:
        print(error)


PARTS = {"settings": settings, "forwarding": forwarding, "kinds": kinds, "redirects": redirects, "hooks": hooks, "order": order, "nat": nat, "gone": gone, "own": own}


def main():
    words = sys.argv[1:]
    if words[:1] in (["here"], ["say"]):
        return {"here": here, "say": say}[words[0]](*words[1:])
    prefix = []
    if words[:1] == ["--qemu"]:
        # The port of the cable, and what runs a command on the machine.
        sock = socket.create_connection(("127.0.0.1", int(words[1])))
        cable, prefix, words = Cable(sock, True), shlex.split(words[2]), words[3:]
    else:
        cable = cable_here()
    lab = Lab(cable, prefix)
    set_up(lab)
    for name in words or PARTS:
        print("######## " + name, flush=True)
        lab.run(QUIET)
        PARTS[name](lab)
        sys.stdout.flush()
    forwards(lab, 0)
    lab.nft("")


if __name__ == "__main__":
    main()
