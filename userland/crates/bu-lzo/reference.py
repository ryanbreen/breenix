#!/usr/bin/env python3
"""The experiments behind docs/lzop-format.md, run on the lzop binary.

    reference.py IMAGE

IMAGE is the ID of an image with lzop 1.04. The binary is a black box here: the
script feeds it input and compares status and output with what each rule says.
`decode` states rules S1 to S7 a second time, apart from the Rust decoder.
A failed expectation ends the script with a traceback.
"""
import collections
import io
import itertools
import random
import struct
import subprocess
import sys
import tarfile
from zlib import adler32, crc32

# Run each input through lzop in one container: a tar of inputs in, results out.
EACH = "for f; do timeout 20 lzop $FLAGS <i/$f >r/$f.o 2>r/$f.e; echo $? >r/$f.s; done\n"
ALL = "cd /tmp && tar xf - && mkdir r && ls i | xargs -P 8 -n 64 sh go.sh && tar cf - r"


def container(script, stdin=b"", env=()):
    command = ["docker", "run", "--rm", "-i", "--network=none", "--tmpfs", "/tmp:exec,size=4g"]
    command += [f"-e{pair}" for pair in env] + [sys.argv[1], "sh", "-c", script]
    return subprocess.run(command, input=stdin, stdout=subprocess.PIPE, check=True).stdout


def lzop(inputs, flags="-dc"):
    """(status, stdout, stderr) for each input."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as t:
        for name, data in [("go.sh", EACH.encode()), *((f"i/{i}", d) for i, d in enumerate(inputs))]:
            info = tarfile.TarInfo(name)
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))
    with tarfile.open(fileobj=io.BytesIO(container(ALL, buf.getvalue(), [f"FLAGS={flags}"]))) as t:
        out = {m.name[2:]: t.extractfile(m).read() for m in t if m.isfile()}
    return [(int(out[f"{i}.s"]), out[f"{i}.o"], out[f"{i}.e"].decode(errors="replace"))
            for i in range(len(inputs))]


# The stream.

class Bad(Exception):
    pass


def decode(s, limit=1 << 20):
    out, at = bytearray(), 0

    def byte():
        nonlocal at
        if at == len(s):
            raise Bad("input ends early")
        at += 1
        return s[at - 1]

    def extended(n):
        while True:
            b = byte()
            if b:
                return n + b
            n += 255

    def literals(n):
        out.extend(byte() for _ in range(n))

    def copy(distance, n):
        if distance > len(out):
            raise Bad("distance beyond the start")
        if len(out) + n > limit:
            raise Bad("too long")
        for _ in range(n):
            out.append(out[-distance])

    state = 0
    if s[0] >= 18:
        n = byte() - 17
        literals(n)
        state = min(n, 4)
    while True:
        op = byte()
        if op >= 0x40:
            copy(1 + (op >> 2 & 7) + (byte() << 3), (op >> 5) + 1)
            trailing = op & 3
        elif op >= 0x20:
            n = extended(33) if op == 0x20 else (op & 31) + 2
            word = byte() | byte() << 8
            copy(1 + (word >> 2), n)
            trailing = word & 3
        elif op >= 0x10:
            n = (op & 7) + 2 if op & 7 else extended(9)
            word = byte() | byte() << 8
            distance = 16384 + ((op & 8) << 11) + (word >> 2)
            if distance == 16384:
                if at != len(s):
                    raise Bad("bytes after the end")
                return bytes(out)
            copy(distance, n)
            trailing = word & 3
        elif state == 0:
            literals(op + 3 if op else extended(18))
            state = 4
            continue
        else:
            b = byte()
            copy((2049 if state == 4 else 1) + (op >> 2) + (b << 2), 3 if state == 4 else 2)
            trailing = op & 3
        literals(trailing)
        state = trailing


def count(n):
    """The S2 form of n, which is at least 1."""
    zeros, last = divmod(n - 1, 255)
    return bytes(zeros) + bytes([last + 1])


def run(data):
    """At least four literals in state 0."""
    n = len(data)
    return (bytes([n - 3]) if n <= 18 else b"\0" + count(n - 18)) + data


def pairs(seed):
    """65,536 bytes in which every pair of bytes occurs once, so that any copy
    from a wrong distance shows."""
    r = random.Random(seed)
    left = {a: r.sample(range(256), 256) for a in range(256)}
    stack, path = [0], []
    while stack:
        if left[stack[-1]]:
            stack.append(left[stack[-1]].pop())
        else:
            path.append(stack.pop())
    return bytes(path[:0:-1])


R = pairs(5)
END = b"\x11\0\0"


# The container.

MAGIC = bytes.fromhex("894c5a4f000d0a1a0a")
STDIN = 0x0300000C
u32 = struct.Struct(">I").pack


def header(flags=STDIN, method=1, level=5, name=b"", mode=0o100644, mtime=0, writer=0x1040,
           library=0x20A0, needed=0x0940, long=True, extra=b"", total=adler32, after=b""):
    h = struct.pack(">HH", writer, library) + (struct.pack(">H", needed) if long else b"")
    h += bytes([method]) + (bytes([level]) if long else b"") + u32(flags) + extra
    h += u32(mode) + u32(mtime & 0xFFFFFFFF) + (u32(mtime >> 32) if long else b"")
    h += bytes([len(name)]) + name
    return MAGIC + h + u32(total(h)) + after


def block(data, size, sums=()):
    return u32(size) + u32(len(data)) + b"".join(map(u32, sums)) + data


ZERO = bytes(4)
GOOD = bytes.fromhex("12 61 20 a6 00 00 11 00 00")
PLAIN = b"a" * 200
BODY = block(GOOD, 200) + ZERO


def accepted(conts, flags="-dc"):
    """The keys of the containers that decode to PLAIN without an error."""
    results = lzop(list(conts.values()), flags)
    return {k for k, r in zip(conts, results) if r[0] in (0, 2) and r[1] == PLAIN}


def same(got, want):
    assert got == want, f"got {got}, want {want}"


def compare(streams, **fields):
    """Both decoders on each stream, at the plain size that the rules give."""
    inputs, wants, seen = [], [], collections.Counter()
    for s in streams:
        try:
            plain, why = decode(s), None
        except Bad as e:
            # Any size serves here, if only the stream is shorter.
            plain, why = None, str(e)
        size = len(plain) if plain is not None else len(s) + 12000
        assert size > len(s), "the stream does not shrink"
        inputs.append(header(**fields) + block(s, size) + ZERO)
        wants.append((plain, why))
    for (plain, why), (status, out, _) in zip(wants, lzop(inputs)):
        if plain is None:
            assert status == 1 and not out, f"lzop accepts: {why}"
            seen[why] += 1
        else:
            assert (status, out) == (0, plain), "lzop disagrees"
            seen["decoded"] += 1
    return ", ".join(f"{n} {what}" for what, n in seen.most_common())


# Experiments, in the order of the notes.

def e1():
    """Each first byte from 18 up, with literals and a long copy after it."""
    tail = b"\x20" + count(700) + b"\0\0" + END
    return compare([bytes([f]) + R[:f - 17] + tail for f in range(18, 256)])


def e2():
    """Every instruction in every state, with both lengths of history."""
    result = []
    for history in (20000, 60000):
        for state in range(5):
            start = run(R[:history]) + b"\x20" + count(9000 - 33) + bytes([0x40 | state & 3, 0x10])
            start += R[-state:] if state in (1, 2, 3) else run(R[300:320]) if state == 4 else b""
            streams = []
            for op in range(256):
                for a, b in ((0, 0), (1, 0), (0x83, 0x12), (0xFC, 0xFF)):
                    if op >= 0x40 or op < 0x10 and state:
                        s, trailing = bytes([op, a]), op & 3
                    elif op >= 0x10:
                        s = bytes([op, 7] if op in (0x10, 0x18, 0x20) else [op]) + bytes([a, b])
                        trailing = a & 3
                    else:
                        s, trailing = (bytes([op]) if op else b"\0\5"), op + 3 if op else 23
                    streams.append(start + s + R[900:900 + trailing] + END)
                    # Also with the operand bytes where the rules do not expect them.
                    streams.append(start + bytes([op, a, b]) + R[400:403] + END)
            result.append(compare(streams))
    return f"{len(result)} tables, the last with " + result[-1]


def e3():
    """The end: each instruction with distance 16384, each length, and bytes after it."""
    start = run(R[:20000]) + b"\x20" + count(9000 - 33) + b"\x40\x10"
    ends = [bytes([op, low, 0]) for op in range(0x11, 0x18) for low in range(4)]
    ends += [b"\x10" + count(n) + b"\0\0" for n in (1, 255, 256)]
    good = compare([start + e for e in ends])
    assert good == f"{len(ends)} decoded", good
    bad = compare([start + e + b"\0" for e in ends] + [start + END + END, start, start + END[:2]])
    wrong = [header() + block(start + END, len(decode(start + END)) + d) + ZERO for d in (-1, 1)]
    same([r[0] for r in lzop(wrong)], [1, 1])
    return f"{good}; {bad}; both wrong sizes refused"


def stream(r, honest):
    """A random sequence of instructions. `honest` keeps distances in the history."""
    n = r.choice([1, 2, 3, 4, 30, 200, 3000])
    s = bytes([17 + n]) + r.randbytes(n) if n <= 238 else run(r.randbytes(n))
    size, state = n, min(n, 4)
    for _ in range(r.randrange(1, 25)):
        t = r.randrange(4)
        limit = size if honest or r.random() < .97 else 49151
        kind = r.choice("NMMFSS")
        if kind == "N":
            d = min(limit, r.choice([1, 2, 8, 9, 2048, r.randint(1, 2048)]))
            n = r.randint(3, 8)
            s += bytes([(n - 1) << 5 | (d - 1 & 7) << 2 | t, d - 1 >> 3])
        elif kind == "M":
            d = min(limit, r.choice([1, 2, 3, 16384, r.randint(1, 16384)]))
            n = r.choice([r.randint(3, 33), 33, 34, 288, 289, r.randint(34, 2000)])
            s += bytes([0x20 | n - 2]) if n <= 33 else b"\x20" + count(n - 33)
            s += struct.pack("<H", d - 1 << 2 | t)
        elif kind == "F":
            if limit <= 16384:
                continue
            d = r.randint(1, min(limit, 49151) - 16384)
            n = r.choice([3, 9, 10, r.randint(10, 700)])
            s += bytes([0x10 | d >> 14 << 3 | (n - 2 if n <= 9 else 0)])
            s += (b"" if n <= 9 else count(n - 9)) + struct.pack("<H", (d & 16383) << 2 | t)
        elif state == 0:
            n = r.choice([4, 5, 18, 19, 273, 274, r.randint(4, 20000)])
            s, size, state = s + run(r.randbytes(n)), size + n, 4
            continue
        else:
            near, reach, n = (2049, 1024, 3) if state == 4 else (1, 1024, 2)
            if limit < near:
                continue
            d = r.randint(0, min(limit - near, reach - 1))
            s += bytes([(d & 3) << 2 | t, d >> 2])
        s, size, state = s + r.randbytes(t), size + n + t, t
    # A long copy makes the stream shorter than its output.
    return s + b"\x20" + count(len(s) + 50) + b"\0\0" + END


def e4():
    """Random streams, some with distances beyond the start, some with changed bytes."""
    r, result = random.Random(8), []
    result.append(compare([stream(r, True) for _ in range(4000)]))
    result.append(compare([stream(r, False) for _ in range(2000)]))
    changed = []
    while len(changed) < 4000:
        s = bytearray(stream(r, True))
        for _ in range(r.randint(1, 2)):
            s[r.randrange(len(s))] = r.randrange(256)
        try:
            if len(decode(s)) <= len(s):
                continue
        except Bad:
            pass
        changed.append(bytes(s))
    result.append(compare(changed))
    return "; ".join(result)


def e5():
    """The same random streams under the other two method bytes."""
    r = random.Random(9)
    return "; ".join(compare([stream(r, i % 2 == 0) for i in range(2000)], method=m, level=9)
                     for m in (2, 3))


def e6():
    """Header fields: versions, methods, levels, flag bits, names, modes, times, and the older layout."""
    versions = (0, 0x08FF, 0x0900, 0x0939, 0x093F, 0x0940, 0x0941, 0x1001, 0x1040, 0x1041, 0xFFFF)
    field = lambda name, values, **more: accepted({v: header(**{name: v}, **more) + BODY for v in values})
    same(field("needed", versions), {v for v in versions if 0x0900 <= v <= 0x1040})
    same(field("library", versions), set(versions))
    same(field("method", range(256)), {1, 2, 3})
    same(field("level", range(256)), set(range(10)))
    # The output is standard output here, so the name does not choose a file.
    names = (b"", b"a", b"../x", b"/a", b"a\0b", b"\xff\n", bytes(range(255)))
    same(field("name", names), set(names))
    modes = (0, 0o100000, 0o40755, 0o120777, 0o107777, 0xFFFFFFFF)
    same(field("mode", modes), set(modes))
    times = (0, 1, 1 << 31, (1 << 32) - 1, 1 << 32, 1 << 63, (1 << 64) - 1)
    same(field("mtime", times), set(times))
    same(field("writer", versions), {v for v in versions if v >= 0x0940})
    same(field("writer", versions, long=False), {v for v in versions if 0x0900 <= v < 0x0940})
    bits = accepted({b: header(flags=STDIN ^ 1 << b) + BODY for b in range(32)})
    same(bits, {2, 3, 4, 5, 7, 10, 13, *range(20, 32)})
    # A sum of packed bytes alone ends in an assertion, not in a message.
    alone = lzop([header(flags=STDIN | 1 << b) + BODY for b in (1, 9)])
    same([(r[0], "Assertion" in r[2]) for r in alone], [(134, True)] * 2)
    same(accepted({"sum": header(total=lambda h: adler32(h) ^ 1) + BODY}), set())
    h = header()[9:-4]
    same(accepted({"sum with the magic": MAGIC + h + u32(adler32(MAGIC + h)) + BODY}), set())
    return ("11 versions in 4 places, 256 methods, 256 levels, 32 flag bits, "
            f"{len(names)} names, {len(modes)} modes, {len(times)} times")


def e7():
    """The header CRC, the filter field's place, and the extra field."""
    crc = {"adler": adler32, "crc": crc32}
    same(accepted({k: header(flags=STDIN | 1 << 12, total=f) + BODY for k, f in crc.items()}), {"crc"})
    # An amount of 0 leaves the data alone, so only the place of the field matters.
    tried, whole = {}, header(flags=STDIN | 1 << 11)[9:-4]
    for at in range(len(whole) + 1):
        h = whole[:at] + ZERO + whole[at:]
        tried[at] = MAGIC + h + u32(adler32(h)) + BODY
    # The four bytes of value 0 make the same header at each place next to another 0.
    places = accepted(tried)
    assert 12 in places and all(tried[p] == tried[12] for p in places), places
    tried = {}
    for n in (0, 5, 300):
        field = u32(n) + R[:n]
        for bits, right in ((0, "adler"), (1 << 12, "crc")):
            for k, f in crc.items():
                for covered, data in (("field", field), ("data", R[:n])):
                    after = field + u32(f(data))
                    h = header(flags=STDIN | 1 << 6 | bits, total=crc[right], after=after)
                    tried[n, bits, k, covered] = h + BODY
    want = {k for k in tried if k[2] == ("crc" if k[1] else "adler") and k[3] == "field"}
    same(accepted(tried), want)
    return f"{len(whole) + 1} places for the filter field, {len(tried)} extra fields"


def e8():
    """Block sums: every order of every set, for packed and for stored blocks."""
    sums = {"adler plain": adler32(PLAIN), "crc plain": crc32(PLAIN),
            "adler packed": adler32(GOOD), "crc packed": crc32(GOOD)}
    bits = {"adler plain": 1, "adler packed": 2, "crc plain": 0x100, "crc packed": 0x200}
    tried = 0
    for flags in (0x1, 0x3, 0x100, 0x300, 0x101, 0x103, 0x301, 0x303):
        chosen = [k for k in sums if flags & bits[k]]
        for data, want in ((GOOD, chosen), (PLAIN, [k for k in chosen if "plain" in k])):
            orders = [o for n in range(5) for o in itertools.permutations(sums, n)]
            conts = {o: header(flags=STDIN | flags) + block(data, 200, [sums[k] for k in o]) + ZERO
                     for o in orders}
            tried += len(conts)
            same(accepted(conts), {tuple(want)})
    return f"{tried} blocks"


def blocks(lzo, flags):
    """Split what the encoder wrote, with an Adler-32 sum of each plain block."""
    at = 34 + lzo[33 + (4 if flags & 0x800 else 0)] + 4 + (4 if flags & 0x800 else 0)
    while struct.unpack_from(">I", lzo, at)[0]:
        size, packed, total = struct.unpack_from(">III", lzo, at)
        yield size, packed, total, lzo[at + 12:at + 12 + packed]
        at += 12 + packed
    same(at + 4, len(lzo))


def e9():
    """Block sizes: what the encoder writes and what the decoder takes."""
    for n in (1, 262143, 262144, 262145, 600000):
        for level in ("-1", "-3", "-9"):
            [(_, out, _)] = lzop([b"q" * n], level + " -c")
            same([b[0] for b in blocks(out, 0)], [262144] * (n // 262144) + [n % 262144] * (n % 262144 > 0))
    cases = {"stored": block(R[:50], 50) + ZERO, "packed size 0": u32(20) + ZERO + ZERO,
             "packed size above the plain size": block(bytes(24), 20) + ZERO,
             "copy from the block before": block(R[:5000], 5000) + block(b"\x20\xc8\x9c\x0f" + END, 233) + ZERO,
             "no end mark": block(GOOD, 200)}
    for n in (262144, 262145, 1 << 26, (1 << 26) + 1):
        cases[n] = block(b"\x12a\x20" + count(n - 34) + b"\0\0" + END, n) + ZERO
    got = {k for k, r in zip(cases, lzop([header() + c for c in cases.values()])) if r[0] == 0}
    same(got, {"stored", 262144})
    return f"15 encoded files, {len(cases)} built ones"


def e10():
    """The filter: each amount, sums over plain bytes, a fresh start in each block, and packed sums."""
    data = (R * 5)[:300000]
    for n in range(1, 17):
        [(_, out, _)] = lzop([data], f"--filter={n} -c")
        flags, amount = struct.unpack_from(">I", out, 17)[0], struct.unpack_from(">I", out, 21)[0]
        same((flags & 0x800, amount, out[13:15]), (0x800, n, b"\x09\x50"))
        found = list(blocks(out, flags))
        same(len(found), 2)
        for (size, packed, total, body), plain in zip(found, (data[:262144], data[262144:])):
            same((size, total), (len(plain), adler32(plain)))
            body = body if packed == size else decode(body)
            same(body, bytes(b - (plain[i - n] if i >= n else 0) & 255 for i, b in enumerate(plain)))
    amounts = {n: header(flags=STDIN | 0x800, extra=u32(n)) + block(b"\x12a\x20\xa6\0\0" + END, 200) + ZERO
               for n in (0, 1, 16, 17)}
    def undone(n):
        out = bytearray(b"a" * 200)
        for i in range(n or 200, 200):
            out[i] = out[i] + out[i - n] & 255
        return bytes(out)
    same([r[:2] for r in lzop(list(amounts.values()))], [(0, undone(n)) for n in (0, 1, 16)] + [(1, b"")])
    # A filtered block that is stored, under each set of sums. No sum makes it
    # pass with a flag for packed bytes, even in the encoder's own output.
    plain, stored, tried = b"abc", b"a\1\1", {}
    kinds = ((0x1, adler32, plain), (0x100, crc32, plain), (0x2, adler32, stored), (0x200, crc32, stored))
    for flags in (0, 0x1, 0x100, 0x101, 0x3, 0x300, 0x303):
        for data in (plain, stored):
            some = [f(data) for bit, f, _ in kinds[:2] if flags & bit]
            full = [f(d) for bit, f, d in kinds if flags & bit]
            for what, sums in (("some", some), ("full", full)):
                tried[flags, data, what] = (header(flags=STDIN | 0x800 | flags, extra=u32(1))
                                            + block(stored, 3, sums) + ZERO)
    good = {k for k, r in zip(tried, lzop(list(tried.values()))) if r[:2] == (0, plain)}
    same(good, {k for k in tried if not k[0] & 0x202 and (k[0] == 0 or k[1] == plain or k[2] == "full")})
    for flags in ("-CC", "-CC --crc32"):
        for data, status in ((plain, 1), (b"a" * 20000, 0)):
            [(_, out, _)] = lzop([data], f"{flags} --filter=1 -c")
            same(lzop([out])[0][0], status)
    return f"amounts 1 to 16 over two blocks, 17 refused, and {len(tried)} stored blocks with sums"


def e11():
    """What follows the end mark."""
    one = header() + BODY
    cases = {"nothing": b"", "zeros": bytes(20), "junk": b"junk", "zeros, then junk": bytes(9) + b"x",
             "part of the magic": MAGIC[:4], "another member": one, "zeros, then a member": bytes(9) + one}
    got = {k: (r[0], len(r[1])) for k, r in zip(cases, lzop([one + c for c in cases.values()]))}
    want = {k: (0 if k in ("nothing", "zeros") else 2, 400 if k == "another member" else 200) for k in cases}
    same(got, want)
    return f"{len(cases)} endings"


FILE = """cd /tmp; printf abc >f; chmod 640 f; touch -d @%d f; mkdir d; cp -p f d/g
lzop %s; cat %s"""


FLAGS = """cd /tmp; printf abc >a; printf def >b; mkdir d
lzop -o 1 a; lzop -c a >2; lzop -o 3 <a; lzop <a >4
lzop -o 5 a b; lzop -c a b >6; lzop -pd a b; cp d/a.lzo 7; cp d/b.lzo 8
for f in 1 2 3 4 5 6 7 8; do head -c 21 $f | tail -c 4; done; tail -c +46 5"""


def e12():
    """Header fields that the encoder writes, for files and for standard input and output."""
    def fields(flags, name="f", out="f.lzo", time=946684800):
        b = container(FILE % (time, flags + " " + name, out))
        low, high = struct.unpack_from(">II", b, 25)
        same(u32(adler32(b[9:34 + b[33]])) if not b[19] & 0x10 else u32(crc32(b[9:34 + b[33]])),
             b[34 + b[33]:38 + b[33]])
        return b[9:17].hex(), b[17:21].hex(), b[21:25].hex(), high << 32 | low, b[34:34 + b[33]]
    plain = fields("")
    same(plain, ("104020a009400105", "03000001", "000081a0", 946684800, b"f"))
    for level, pair in {**{n: "0105" for n in range(2, 7)}, 1: "0201", 7: "0307", 8: "0308", 9: "0309"}.items():
        same(fields(f"-{level}")[0], "104020a00940" + pair)
    for flags, want in {"-F": "03000000", "-CC": "03000003", "--crc32": "03001100", "-CC --crc32": "03001300"}.items():
        same(fields(flags)[1], want)
    same(fields("--crc32")[0][8:12], "1001")
    same(fields("", "d/g", "d/g.lzo")[4], b"g")
    path = fields("-P", "d/g", "d/g.lzo")
    same((path[0][8:12], path[1], path[4]), ("1001", "03002001", b"d/g"))
    same(fields("", time=7258118400)[3], 7258118400)
    same(fields("", time=-1)[3], 0)
    # From a file or standard input (bit 2), to a file or standard output (bit
    # 3), and two inputs into one output (bit 10) or into one output each.
    b = container(FLAGS)
    same([b[i:i + 4].hex() for i in range(0, 32, 4)],
         ["03000001", "03000009", "03000005", "0300000d", "03000401", "03000409", "03000001", "03000001"])
    # The second member of the shared output has bit 10 too.
    second = b.index(MAGIC, 32)
    same(b[second + 17:second + 21].hex(), "03000401")
    return "18 files, and 8 pairs of input and output"


# A member with the stored name f meets something else with that name. /tmp is
# mounted without devices, so this runs outside it.
NAMES = """mkdir /w; cd /w; printf new >f; chmod 640 f; lzop -o a.lzo f; rm f; mkdir d
for o in -dN -x -dfN -xf; do for k in none file link missing null device pipe dirlink dir; do
rm -rf f t; case $k in
file) printf old >f;; link) printf old >t; ln -s t f;; missing) ln -s t f;;
null) ln -s /dev/null f;; device) mknod f c 1 3;; pipe) mkfifo f; timeout 5 cat f >got & ;;
dirlink) ln -s d f;; dir) mkdir f;; esac
lzop -q $o a.lzo 2>/dev/null; s=$?; case $k$s in pipe0) wait; t=$(cat got);; *) t=$(cat t 2>/dev/null);; esac
# After a refusal no writer opens the pipe, so its reader is let go here.
[ $k$s = pipe1 ] && : >f && wait
echo $o $k $s $(stat -c '%F' f | tr ' ' -) $( [ $k = device ] && stat -c %a f) $([ -f f ] && cat f) ${t:-.}
done; done"""


def e13():
    """A stored name that meets a file, link, pipe, device, or directory."""
    got = container(NAMES).decode().splitlines()
    want = []
    for option in ("-dN", "-x"):
        want += [f"{option} {row}" for row in (
            "none 0 regular-file new .", "file 1 regular-file old .", "link 1 symbolic-link old old",
            "missing 1 symbolic-link .", "null 1 symbolic-link .", "device 1 character-special-file 644 .",
            "pipe 1 fifo .", "dirlink 1 symbolic-link .", "dir 1 directory .")]
    for option in ("-dfN", "-xf"):
        want += [f"{option} {row}" for row in (
            "none 0 regular-file new .", "file 0 regular-file new .", "link 0 symbolic-link new new",
            "missing 0 symbolic-link new new", "null 0 symbolic-link .", "device 0 character-special-file 640 .",
            "pipe 0 fifo new", "dirlink 1 symbolic-link .", "dir 1 directory .")]
    same(got, want)
    return f"{len(want)} pairs of options and existing entries"


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    for number in range(1, 14):
        experiment = globals()[f"e{number}"]
        print(f"E{number} {experiment.__doc__.splitlines()[0]}\n    {experiment()}", flush=True)


if __name__ == "__main__":
    main()
