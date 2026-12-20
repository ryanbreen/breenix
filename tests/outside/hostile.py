"""Write malformed archives and compressed streams for the advisory cases.

Every layout comes from a published format description: POSIX pax and ustar,
cpio(5), PKWARE APPNOTE, ar(5), RFC 1951, RFC 1952, and the bzip2, LZW, LZMA,
and locatedb(5) descriptions. Nothing here comes from a proof of concept.
"""
import bz2
import gzip
import io
import struct
import zlib

REGULAR, HARD, SYMLINK, DIRECTORY = b"0", b"1", b"2", b"5"


def tar_header(name, size=0, kind=REGULAR, link=b"", mode=0o644, user=b"", group=b"",
               mtime=b"00000000000\0", magic=b"ustar\x0000", prefix=b""):
    fields = [
        (name, 100), (b"%07o\0" % mode, 8), (b"0000000\0", 8), (b"0000000\0", 8),
        (b"%011o\0" % size, 12), (mtime, 12), (b" " * 8, 8), (kind, 1), (link, 100),
        (magic, 8), (user, 32), (group, 32), (b"0000000\0", 8), (b"0000000\0", 8),
        (prefix, 155), (b"", 12),
    ]
    block = b"".join(value.ljust(width, b"\0")[:width] for value, width in fields)
    return block[:148] + b"%06o\0 " % sum(block) + block[156:]


def padded(data, unit=512):
    return data + b"\0" * (-len(data) % unit)


def tar_member(name, data=b"", **fields):
    return tar_header(name, len(data), **fields) + padded(data)


def tar(*members):
    return b"".join(members) + b"\0" * 1024


def pax_record(key, value):
    body = b" " + key + b"=" + value + b"\n"
    size = len(body) + 1
    while size != len(str(size)) + len(body):
        size = len(str(size)) + len(body)
    return str(size).encode() + body


def pax(records):
    return tar_member(b"pax", records, kind=b"x")


def newc(name, data=b"", mode=0o100644, size=None, namesize=None, inode=1):
    """One member in the SVR4 portable cpio format."""
    fields = [inode, mode, 0, 0, 1, 0, len(data) if size is None else size, 0, 0, 0, 0,
              len(name) + 1 if namesize is None else namesize, 0]
    head = b"070701" + b"".join(b"%08X" % value for value in fields)
    return padded(head + name + b"\0", 4) + padded(data, 4)


def cpio(*members):
    return b"".join(members) + newc(b"TRAILER!!!", mode=0, inode=0)


class Zip:
    """Assemble local records and a central directory field by field."""

    def __init__(self):
        self.body = b""
        self.central = b""
        self.count = 0

    def add(self, name, data=b"", raw=None, method=0, mode=0o100644, flags=0, size=None,
            packed=None, crc=None, extra=b"", local_extra=None, offset=None, comment=b""):
        raw = data if raw is None else raw
        size = len(data) if size is None else size
        packed = len(raw) if packed is None else packed
        crc = zlib.crc32(data) if crc is None else crc
        local_extra = extra if local_extra is None else local_extra
        common = struct.pack("<HHHHHIII", 20, flags, method, 0, 0x21, crc, packed, size)
        if offset is None:
            offset = len(self.body)
            self.body += (b"PK\3\4" + common + struct.pack("<HH", len(name), len(local_extra))
                          + name + local_extra + raw)
        self.central += (b"PK\1\2" + struct.pack("<H", 0x031E) + common
                         + struct.pack("<HHHHHII", len(name), len(extra), len(comment), 0, 0,
                                       mode << 16, offset)
                         + name + extra + comment)
        self.count += 1
        return self

    def done(self, comment=b""):
        return (self.body + self.central + b"PK\5\6"
                + struct.pack("<HHHHIIH", 0, 0, self.count, self.count, len(self.central),
                              len(self.body), len(comment)) + comment)


def gz(data, name=None):
    """A gzip member that can record any original name."""
    flags = 8 if name is not None else 0
    head = b"\x1f\x8b\x08" + bytes([flags]) + b"\0\0\0\0\x02\xff"
    if name is not None:
        head += name + b"\0"
    return (head + deflate(data)
            + struct.pack("<II", zlib.crc32(data), len(data) & 0xFFFFFFFF))


def deflate(data):
    packer = zlib.compressobj(9, zlib.DEFLATED, -15)
    return packer.compress(data) + packer.flush()


class Low:
    """Pack bits from the low end, as deflate and LZW do."""

    def __init__(self):
        self.value = 0
        self.width = 0

    def put(self, value, width):
        self.value |= value << self.width
        self.width += width
        return self

    def done(self):
        return self.value.to_bytes((self.width + 7) // 8, "little")


def deflate_crowded():
    """A dynamic block whose code length code has too many one-bit codes."""
    bits = Low().put(1, 1).put(2, 2).put(0, 5).put(0, 5).put(15, 4)
    for _ in range(19):
        bits.put(1, 3)
    return bits.put(0, 64).done()


def deflate_far():
    """A fixed-code match that reaches back before the first byte."""
    # Length symbol 257 (3 bytes) is 0000001, and distance code 4 is 00100.
    bits = Low().put(1, 1).put(1, 2)
    for bit in "0000001" + "00100" + "0" + "0000000":
        bits.put(int(bit), 1)
    return bits.put(0, 16).done()


def lzw(codes, width=9, limit=0x90):
    """A compress(1) stream. The caller chooses the raw codes."""
    bits = Low()
    for code in codes:
        bits.put(code, width)
    return b"\x1f\x9d" + bytes([limit]) + bits.done()


def bzip2_bits(data):
    return bin(int.from_bytes(b"\1" + bz2.compress(data), "big"))[3:]


def bits_to_bytes(bits):
    bits += "0" * (-len(bits) % 8)
    return int(bits, 2).to_bytes(len(bits) // 8, "big")


def bzip2_layout(bits):
    """Find the group count, selector count, and first selector of block one."""
    at = 32 + 48 + 32 + 1 + 24
    used = bits[at:at + 16]
    at += 16 + 16 * used.count("1")
    return at, at + 3, at + 18


def bzip2_selectors(data, count):
    """A valid stream that declares `count` selectors and stores them all."""
    bits = bzip2_bits(data)
    _, counter, first = bzip2_layout(bits)
    old = int(bits[counter:first], 2)
    end = first
    for _ in range(old):
        end = bits.index("0", end) + 1
    # The end-of-stream marker and its checksum follow the block directly, so
    # the decoder must still find them after the longer table.
    marker = bits.index(format(0x177245385090, "048b"))
    body = bits[end:marker + 80]
    return bits_to_bytes(bits[:counter] + format(count, "015b") + bits[first:end]
                         + "0" * (count - old) + body)


def bzip2_origin(data, origin):
    bits = bzip2_bits(data)
    at = 32 + 48 + 32 + 1
    return bits_to_bytes(bits[:at] + format(origin, "024b") + bits[at + 24:])


def bzip2_runs(count):
    """One block whose entropy-coded body is an unbroken string of run symbols."""
    # One used byte gives four symbols: RUNA, RUNB, a literal, and end of block.
    out = format(0x425A6839, "032b") + format(0x314159265359, "048b")
    out += "0" * 32 + "0" + "0" * 24
    used = 0x61
    out += "".join("1" if used >> 4 == i else "0" for i in range(16))
    out += "".join("1" if used & 15 == i else "0" for i in range(16))
    symbols = 3
    selectors = count // 50 + 1
    out += format(2, "03b") + format(selectors, "015b") + "0" * selectors
    for _ in range(2):
        out += format(2, "05b") + "0" * symbols
    # Canonical two-bit codes: RUNA is 00, RUNB is 01, end of block is 10.
    out += "01" * count + "10"
    return bits_to_bytes(out)


def lzma_alone(size, dictionary=1 << 16, properties=0x5D, body=b"\0" * 32):
    return bytes([properties]) + struct.pack("<IQ", dictionary, size) + body


def xz_number(value):
    out = b""
    while value > 127:
        out += bytes([value & 127 | 128])
        value >>= 7
    return out + bytes([value])


def xz_blocks(*blocks, damaged=None):
    """One .xz stream whose block headers record both sizes, as a threaded encoder writes them.

    A decoder can give such a block to a worker. Each block is one stored LZMA2 chunk. The
    chunk of block `damaged` starts with a reserved control byte.
    """
    def summed(data):
        return data + struct.pack("<I", zlib.crc32(data))

    kind = b"\0\1"
    out = b"\xfd7zXZ\0" + summed(kind)
    index = b"\0" + xz_number(len(blocks))
    for number, data in enumerate(blocks):
        control = 3 if number == damaged else 1
        packed = bytes([control]) + struct.pack(">H", len(data) - 1) + data + b"\0"
        head = b"\xc0" + xz_number(len(packed)) + xz_number(len(data)) + b"\x21\1\0"
        head += b"\0" * (-(len(head) + 1) % 4)
        head = summed(bytes([(len(head) + 1) // 4]) + head)
        out += head + packed + b"\0" * (-len(packed) % 4) + struct.pack("<I", zlib.crc32(data))
        index += xz_number(len(head) + len(packed) + 4) + xz_number(len(data))
    index = summed(index + b"\0" * (-len(index) % 4))
    tail = struct.pack("<I", len(index) // 4 - 1) + kind
    return out + index + struct.pack("<I", zlib.crc32(tail)) + tail + b"YZ"


def ar_member(field, data=b"", size=None):
    head = field.ljust(16) + b"0".ljust(12) + b"0".ljust(6) + b"0".ljust(6) + b"644".ljust(8)
    head += str(len(data) if size is None else size).encode().ljust(10) + b"`\n"
    return head + data + (b"\n" if len(data) % 2 else b"")


def ar(*members):
    return b"!<arch>\n" + b"".join(members)


def zipped(data):
    """Plain gzip output with no name or time."""
    out = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=out, mtime=0) as stream:
        stream.write(data)
    return out.getvalue()
