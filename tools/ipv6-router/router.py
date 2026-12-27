#!/usr/bin/env python3
"""An IPv6 router, DHCPv6 server, and name server for guests of QEMU, on an Ethernet switch of its own.

QEMU's user network announces no name server and never goes away. This does what it does not. Start
it, then give each guest a card on it:

    router.py --prefix 2001:db8:5:: --dns --name six.test=2001:db8:5::9 --name both.test=192.0.2.9
    qemu-system-... -netdev socket,id=n0,connect=127.0.0.1:24860 -device virtio-net-device,netdev=n0

It advertises itself (RFC 4861, RFC 8106), answers for its addresses and to pings, and answers
questions about the names it was given. It forwards nothing, so an address outside of the link never
answers. SIGUSR1 has it say goodbye, with a lifetime of 0, and SIGUSR2 has it come back.

With --dhcp addresses, guests get their addresses from its DHCPv6 server (RFC 8415), and with --dhcp
settings the name server and the search domains alone, which its advertisements then leave out. SIGHUP
has that server fall silent, or answer again. With --query it asks for the groups that guests are in
(RFC 3810, or RFC 2710 with --query-version 1). Each question that it is asked and each report goes to
standard output.
"""
import argparse
import ipaddress
import itertools
import selectors
import signal
import socket
import struct
import time

MAC = bytes.fromhex('02005e000001')
LINK_LOCAL = ipaddress.IPv6Address('fe80::1')
ALL_NODES = ipaddress.IPv6Address('ff02::1')
DHCP_SERVERS = ipaddress.IPv6Address('ff02::1:2')
UNSPECIFIED = ipaddress.IPv6Address('::')
IPV6 = struct.pack('!H', 0x86dd)
UDP, ICMPV6 = 17, 58
ECHO, ECHO_REPLY, SOLICIT_ROUTER, ADVERTISE_ROUTER, SOLICIT, ADVERTISE = 128, 129, 133, 134, 135, 136
QUERY, REPORT_1, DONE_1, REPORT_2 = 130, 131, 132, 143
KINDS = {1: ('A', 4), 28: ('AAAA', 6)}
MESSAGES = {1: 'solicit', 3: 'request', 4: 'confirm', 5: 'renew', 6: 'rebind', 8: 'release', 9: 'decline',
            11: 'information-request'}
# To take packets from no source is to be out of the group, and from all but none to be in it.
RECORDS = {1: 'out of', 2: 'in', 3: 'left', 4: 'joined', 5: 'allows', 6: 'blocks'}


def checksum(data):
    data += bytes(len(data) % 2)
    total = sum(struct.unpack(f'!{len(data) // 2}H', data))
    while total >> 16:
        total = (total & 0xffff) + (total >> 16)
    return ~total & 0xffff


def packet(src, dst, kind, payload, at):
    """An IPv6 packet whose checksum goes at byte `at` of the payload."""
    pseudo = src.packed + dst.packed + struct.pack('!II', len(payload), kind)
    payload = payload[:at] + struct.pack('!H', checksum(pseudo + payload) or 0xffff) + payload[at + 2:]
    return struct.pack('!IHBB', 6 << 28, len(payload), kind, 255) + src.packed + dst.packed + payload


def said(*words):
    print(time.strftime('%H:%M:%S'), *words, flush=True)


def option(code, value):
    return struct.pack('!HH', code, len(value)) + value


def options(data):
    """The options of a DHCPv6 message, each with its code."""
    while len(data) >= 4:
        code, length = struct.unpack('!HH', data[:4])
        yield code, data[4:4 + length]
        data = data[4 + length:]


def group_of(address):
    return b'\x33\x33' + address.packed[12:]


def frame(to, data):
    return to + MAC + IPV6 + data


def labels(name):
    return b''.join(bytes([len(part)]) + part.encode() for part in name.split('.') if part) + b'\0'


class Router:
    def __init__(self, options):
        self.options = options
        self.address = options.prefix + 1 if options.prefix else LINK_LOCAL
        self.addresses = {LINK_LOCAL, self.address}
        self.names = {}
        for given in options.name:
            name, _, address = given.partition('=')
            self.names.setdefault(name.lower(), []).append(ipaddress.ip_address(address))
        self.lifetime = options.lifetime
        self.next = 0
        self.next_query = 0
        self.answers = True
        self.leases = {}
        self.declined = set()

    def advertisement(self):
        dhcp = self.options.dhcp
        flags = {'addresses': 0xc0, 'settings': 0x40}.get(dhcp, 0)
        body = struct.pack('!BBHBBHII', ADVERTISE_ROUTER, 0, 0, 64, flags, self.lifetime, 0, 0) + b'\x01\x01' + MAC
        if self.options.prefix:
            valid = self.options.valid
            of_prefix = 0x80 if dhcp == 'addresses' else 0xc0
            body += struct.pack('!BBBBIII', 3, 4, 64, of_prefix, valid, valid // 2, 0) + self.options.prefix.packed
        # The name server and the domains end with the router (RFC 8106 sections 5.1 and 5.2).
        if self.options.dns and not dhcp:
            body += struct.pack('!BBHI', 25, 3, 0, self.lifetime) + self.address.packed
        if self.options.search and not dhcp:
            text = b''.join(map(labels, self.options.search))
            text += bytes(-len(text) % 8)
            body += struct.pack('!BBHI', 31, 1 + len(text) // 8, 0, self.lifetime) + text
        return frame(group_of(ALL_NODES), packet(LINK_LOCAL, ALL_NODES, ICMPV6, body, 2))

    def query(self):
        """A question for all groups, whose answers may take a second."""
        body = struct.pack('!BBHHH', QUERY, 0, 0, 1000, 0) + UNSPECIFIED.packed
        if self.options.query_version == 2:
            body += struct.pack('!BBH', 2, int(self.options.query), 0)
        whole = packet(LINK_LOCAL, ALL_NODES, ICMPV6, body, 2)
        # The router alert goes in a header of its own ahead of the message.
        header = struct.pack('!IHBB', 6 << 28, 8 + len(body), 0, 1)
        return frame(group_of(ALL_NODES), header + whole[8:40] + bytes([ICMPV6, 0, 5, 2, 0, 0, 1, 0]) + whole[40:])

    def due(self):
        """What nobody asked for, when its time has come."""
        frames, now = [], time.monotonic()
        if self.lifetime and now >= self.next:
            self.next = now + self.options.interval
            frames.append(self.advertisement())
        if self.options.query and now >= self.next_query:
            self.next_query = now + self.options.query
            frames.append(self.query())
        return frames

    def hush(self):
        self.answers = not self.answers
        said('the DHCPv6 server', 'answers' if self.answers else 'is silent')

    def lease(self, client):
        """The client's address: the one it has, or the first that nobody has."""
        if client not in self.leases:
            taken = self.declined.union(self.leases.values())
            free = (self.options.prefix + 0x100 + n for n in itertools.count())
            self.leases[client] = next(address for address in free if address not in taken)
        return self.leases[client]

    def dhcp(self, message):
        """The answer to a DHCPv6 message (RFC 8415), or None."""
        kind, transaction, given = message[0], message[1:4], list(options(message[4:]))
        value = dict(given).get
        client = value(1)
        text = MESSAGES.get(kind, kind)
        named = options((value(3) or b'')[12:])
        asked = [ipaddress.IPv6Address(address[:16]) for code, address in named if code == 5]
        said('dhcp', text, *asked, *([] if self.answers else ['unanswered']))
        if not self.answers or not client or not self.options.dhcp:
            return None
        body = option(1, client) + option(2, bytes([0, 3, 0, 1]) + MAC)
        if value(3) is not None and self.options.dhcp == 'addresses':
            valid = self.options.lease
            if kind in (8, 9):
                self.leases.pop(client, None)
                # Another host has what a client declines.
                self.declined.update(asked if kind == 9 else [])
                body += option(13, struct.pack('!H', 0))
            else:
                address = option(5, self.lease(client).packed + struct.pack('!II', valid * 3 // 4, valid))
                body += option(3, value(3)[:4] + struct.pack('!II', 0, 0) + address)
        if self.options.dns:
            body += option(23, self.address.packed)
        if self.options.search:
            body += option(24, b''.join(map(labels, self.options.search)))
        return bytes([2 if kind == 1 else 7]) + transaction + body

    def goodbye(self):
        self.lifetime = 0
        return [self.advertisement()]

    def hello(self):
        self.lifetime = self.options.lifetime
        return [self.advertisement()]

    def receive(self, received):
        """The frames that answer one."""
        if len(received) < 54 or received[12:14] != IPV6:
            return []
        back, data = received[6:12], received[14:]
        length, kind = struct.unpack('!HB', data[4:7])
        src, dst = ipaddress.IPv6Address(data[8:24]), ipaddress.IPv6Address(data[24:40])
        payload = data[40:40 + length]
        if kind == 0 and len(payload) >= 16:
            # A report has a router alert ahead of it.
            kind, payload = payload[0], payload[8 * (payload[1] + 1):]
        if kind == ICMPV6 and len(payload) >= 8:
            self.report(src, payload)
            if payload[0] == SOLICIT_ROUTER and self.lifetime:
                return [self.advertisement()]
            if payload[0] == SOLICIT and len(payload) >= 24 and not src.is_unspecified:
                target = ipaddress.IPv6Address(payload[8:24])
                if target in self.addresses:
                    # Asked for, and a router while it is one.
                    flags = 0xe000_0000 if self.lifetime else 0x6000_0000
                    body = struct.pack('!BBHI', ADVERTISE, 0, 0, flags) + target.packed + b'\x02\x01' + MAC
                    return [frame(back, packet(target, src, ICMPV6, body, 2))]
            if payload[0] == ECHO and dst in self.addresses:
                return [frame(back, packet(dst, src, ICMPV6, bytes([ECHO_REPLY, 0, 0, 0]) + payload[4:], 2))]
        if kind == UDP and dst == DHCP_SERVERS and payload[2:4] == struct.pack('!H', 547) and len(payload) > 12:
            answer = self.dhcp(payload[8:])
            if answer:
                body = struct.pack('!HHHH', 547, 546, 8 + len(answer), 0) + answer
                return [frame(back, packet(LINK_LOCAL, src, UDP, body, 6))]
        if kind == UDP and dst in self.addresses and len(payload) > 8 and payload[2:4] == struct.pack('!H', 53):
            answer = self.answer(payload[8:])
            if answer:
                body = payload[2:4] + payload[:2] + struct.pack('!HH', 8 + len(answer), 0) + answer
                return [frame(back, packet(dst, src, UDP, body, 6))]
        return []

    def report(self, src, message):
        """Say which groups a guest is in."""
        if message[0] in (REPORT_1, DONE_1) and len(message) >= 24:
            group = ipaddress.IPv6Address(message[8:24])
            said('mld 1', src, 'left' if message[0] == DONE_1 else 'in', group)
        if message[0] == REPORT_2:
            (count,), at = struct.unpack('!H', message[6:8]), 8
            for _ in range(count):
                kind, extra, sources = struct.unpack('!BBH', message[at:at + 4])
                group = ipaddress.IPv6Address(message[at + 4:at + 20])
                said('mld 2', src, RECORDS.get(kind, kind), group, *([f'with {sources} sources'] if sources else []))
                at += 20 + 16 * sources + 4 * extra

    def answer(self, question):
        """A name server's answer (RFC 1035): what was given for the name, or that there is no such name."""
        at, parts = 12, []
        while at < len(question) and question[at]:
            parts.append(question[at + 1:at + 1 + question[at]].decode('ascii', 'replace'))
            at += 1 + question[at]
        if len(question) < at + 5:
            return None
        name, (kind,) = '.'.join(parts), struct.unpack('!H', question[at + 1:at + 3])
        text, version = KINDS.get(kind, (kind, None))
        found = self.names.get(name.lower())
        records = [address for address in found or [] if address.version == version]
        said(name, text, *(records or ['nothing']))
        reply = question[:2] + struct.pack('!HHHHH', 0x8580 if found else 0x8583, 1, len(records), 0, 0)
        reply += question[12:at + 5]
        for address in records:
            reply += struct.pack('!HHHIH', 0xc00c, kind, 1, 60, len(address.packed)) + address.packed
        return reply


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--port', type=int, default=24860, help='of 127.0.0.1, where the guests connect')
    parser.add_argument('--prefix', type=ipaddress.IPv6Address, help='of 64 bits, for the addresses of the link')
    parser.add_argument('--lifetime', type=int, default=1800, help='of the router, in seconds')
    parser.add_argument('--valid', type=int, default=86400, help='how long the prefix lasts, in seconds')
    parser.add_argument('--interval', type=float, default=30, help='between two advertisements, in seconds')
    parser.add_argument('--dns', action='store_true', help='announce itself as the name server')
    parser.add_argument('--search', action='append', default=[], metavar='DOMAIN', help='announce a search domain')
    parser.add_argument('--dhcp', choices=['addresses', 'settings'], help='what its DHCPv6 server has')
    parser.add_argument('--lease', type=int, default=3600, help='how long a leased address lasts, in seconds')
    parser.add_argument('--query', type=float, default=0, help='between two questions for groups, in seconds')
    parser.add_argument('--query-version', type=int, choices=[1, 2], default=2)
    parser.add_argument('--name', action='append', default=[], metavar='NAME=ADDRESS', help='answer this')
    options = parser.parse_args()
    if options.dhcp == 'addresses' and not options.prefix:
        parser.error('--dhcp addresses needs --prefix')
    router = Router(options)

    guests, waiting = {}, []
    signal.signal(signal.SIGUSR1, lambda *_: waiting.extend(router.goodbye()))
    signal.signal(signal.SIGUSR2, lambda *_: waiting.extend(router.hello()))
    signal.signal(signal.SIGHUP, lambda *_: router.hush())
    listener = socket.create_server(('127.0.0.1', router.options.port))
    ready = selectors.DefaultSelector()
    ready.register(listener, selectors.EVENT_READ)

    def leave(guest):
        if guests.pop(guest, None) is not None:
            ready.unregister(guest)
            guest.close()

    def send(frames, but=None):
        # QEMU's stream of frames: each after its length.
        stream = b''.join(struct.pack('!I', len(each)) + each for each in frames)
        for guest in [guest for guest in guests if stream and guest is not but]:
            try:
                guest.sendall(stream)
            except OSError:
                leave(guest)

    while True:
        for key, _ in ready.select(0.2):
            guest = key.fileobj
            if guest is listener:
                guest, _ = listener.accept()
                guest.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                guests[guest] = b''
                ready.register(guest, selectors.EVENT_READ)
                continue
            try:
                data = guest.recv(1 << 18)
            except OSError:
                data = b''
            if not data:
                leave(guest)
                continue
            data = guests.get(guest, b'') + data
            while len(data) >= 4 and len(data) >= 4 + (size := struct.unpack('!I', data[:4])[0]):
                received, data = data[4:4 + size], data[4 + size:]
                send([received], guest)
                send(router.receive(received))
            if guest in guests:
                guests[guest] = data
        send(router.due() + waiting)
        waiting.clear()


if __name__ == '__main__':
    main()
