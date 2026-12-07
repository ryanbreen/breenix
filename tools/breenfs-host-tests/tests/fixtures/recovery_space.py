"""Encode the D10 v1 pressure cut, or a linked TRIM on a detached root."""
import mmap
from pathlib import Path
from struct import pack, pack_into
import sys

BLOCK = 4096
NODE = 4 * BLOCK
KIND = sys.argv[2]
# "unlink-edge-N", "dead-edge-N" and "low-N" start with N COW units (DEV-250
# boundaries; "low-N" is the eligible-PENDING cut and "orphan-N" the
# 1,800-extent orphan, each with N units, DEV-251). "promote-edge-N" is
# "unlink-edge" with N units that keeps its eligible PENDING range.
# "orphan-N-xK" gives that orphan K one-record XATTR buckets.
# "rename-edge-N" is "unlink-edge-N" with RENAME_FRAGMENTS more FREE blocks
# in three-block runs: blocks for main's grant but no COW unit.
# "linked-N" is "orphan-N" with the 1,800-extent file still linked as "next".
# A "-j" suffix gives the cut a BreenFS v2 journal (docs/plans/breenfs-v2/
# design.md 2): an 8-block region taken from the end of "fill"'s data, and
# one entry at its start holding a TOUCH of the root directory.
JOURNAL = KIND.endswith("-j")
KIND = KIND.removesuffix("-j")
JOURNAL_BLOCKS = 8 if JOURNAL else 0
TOUCH_SECONDS = 1_700_000_000
ORPHAN_XATTRS = 0
if KIND.startswith("orphan-") and "-x" in KIND:
    KIND, xattr_count = KIND.rsplit("-x", 1)
    ORPHAN_XATTRS = int(xattr_count)
EDGE_UNITS = None
for base in ("unlink-edge-", "promote-edge-", "rename-edge-", "dead-edge-", "low-", "orphan-", "linked-"):
    if KIND.startswith(base) and KIND.removeprefix(base).isdigit():
        EDGE_UNITS = int(KIND.removeprefix(base))
        KIND = base[:-1]
LINKED = KIND == "linked"
PROMOTE_EDGE = KIND == "promote-edge"
RENAME_FRAGMENTS = 6000 if KIND == "rename-edge" else 0
UNLINK_EDGE = KIND in ("unlink-edge", "invalid-stock", "promote-edge", "rename-edge")
GROWTH_ORPHAN = KIND == "wide-growth-orphan"
FRAGMENTED = KIND.startswith("fragmented-8g")
# "fragmented-8g-E" or "fragmented-8g-E-uN": E orphan extents, N tail COW units.
FRAGMENTED_SPEC = KIND.removeprefix("fragmented-8g-").split("-u") if KIND.startswith("fragmented-8g-") else ["1"]
FRAGMENTED_ORPHAN = int(FRAGMENTED_SPEC[0])
TAIL_UNITS = int(FRAGMENTED_SPEC[1]) if len(FRAGMENTED_SPEC) > 1 else 8192
FREE_ORPHAN = KIND == "wide-free-orphan"
DEAD_EDGE = KIND == "dead-edge"
TOTAL = 2_097_152 if FRAGMENTED else (65536 if GROWTH_ORPHAN else (16384 if UNLINK_EDGE or DEAD_EDGE else 32768))
LOW = KIND == "low"
TRIM = KIND in ("trim", "low")
WIDE = KIND == "wide-space"
WIDE_ORPHAN = KIND == "wide-orphan" or GROWTH_ORPHAN
EDGE = KIND in ("hold-edge", "hold-slack") or WIDE
DEAD_COUNT = 1 if DEAD_EDGE else (int(KIND.removeprefix("dead-")) if KIND.startswith("dead-") else 0)
VICTIM_EXTENTS = (FRAGMENTED_ORPHAN if FRAGMENTED else 1 if WIDE_ORPHAN or FREE_ORPHAN
                  else 0 if DEAD_COUNT or EDGE or UNLINK_EDGE else 40 if TRIM else 1800)
# "orphan-low" is the single-ROOT 1,800-extent orphan with no COW unit.
FREE_COUNT = (24576 if FREE_ORPHAN else 64 if DEAD_EDGE else 128 if UNLINK_EDGE
              else 10240 if WIDE_ORPHAN else 8192 if EDGE else 4096)
UNITS = FREE_COUNT // 4 if WIDE_ORPHAN else (
    3 if DEAD_EDGE else (14 if UNLINK_EDGE else (0 if LOW or KIND == "orphan-low" else (1280 if KIND == "hold-slack" else 1024)))
)
if EDGE_UNITS is not None:
    UNITS = EDGE_UNITS
    FREE_COUNT = max(FREE_COUNT, 4 * UNITS + 64) + RENAME_FRAGMENTS
PENDING_START = 512 if UNLINK_EDGE else (TOTAL - 260 if LOW else TOTAL - 4)
UUID = bytes(range(16))
GENERATION = 2
ORPHAN = 0xFFFFFFFFFFFFFF00
ROOT = 0xFFFFFFFFFFFFFF10
FREE = 0xFFFFFFFFFFFFFF20
if FRAGMENTED:
    with open(sys.argv[1], "w+b") as sparse:
        sparse.truncate(TOTAL * BLOCK)
        image = mmap.mmap(sparse.fileno(), 0)
else:
    image = bytearray(TOTAL * BLOCK)

def crc_entry(byte):
    for _ in range(8):
        byte = (byte >> 1) ^ (0x82F63B78 if byte & 1 else 0)
    return byte

CRC_TABLE = [crc_entry(byte) for byte in range(256)]

def crc(data):
    value = 0xFFFFFFFF
    for byte in data:
        value = (value >> 8) ^ CRC_TABLE[(value ^ byte) & 255]
    return value ^ 0xFFFFFFFF

def siphash24(key, message):
    """SipHash-2-4 (Aumasson and Bernstein, 2012): the name hash of XATTR
    and DIR_ENTRY offsets, keyed by the ROOT's 16-byte hash key."""
    mask = (1 << 64) - 1
    def rotl(x, b):
        return ((x << b) | (x >> (64 - b))) & mask
    k0 = int.from_bytes(key[:8], "little")
    k1 = int.from_bytes(key[8:], "little")
    v = [k0 ^ 0x736F6D6570736575, k1 ^ 0x646F72616E646F6D,
         k0 ^ 0x6C7967656E657261, k1 ^ 0x7465646279746573]
    def rounds(n):
        for _ in range(n):
            v[0] = (v[0] + v[1]) & mask; v[1] = rotl(v[1], 13); v[1] ^= v[0]; v[0] = rotl(v[0], 32)
            v[2] = (v[2] + v[3]) & mask; v[3] = rotl(v[3], 16); v[3] ^= v[2]
            v[0] = (v[0] + v[3]) & mask; v[3] = rotl(v[3], 21); v[3] ^= v[0]
            v[2] = (v[2] + v[1]) & mask; v[1] = rotl(v[1], 17); v[1] ^= v[2]; v[2] = rotl(v[2], 32)
    tail = len(message) % 8
    for i in range(0, len(message) - tail, 8):
        m = int.from_bytes(message[i:i + 8], "little")
        v[3] ^= m
        rounds(2)
        v[0] ^= m
    last = ((len(message) & 255) << 56) | int.from_bytes(message[len(message) - tail:], "little")
    v[3] ^= last
    rounds(2)
    v[0] ^= last
    v[2] ^= 0xFF
    rounds(4)
    return v[0] ^ v[1] ^ v[2] ^ v[3]

# The ROOT records below store bytes(16) as the hash key. The DIR_ENTRY
# offset written for "next" ties siphash24 to the kernel's hash.
assert siphash24(bytes(16), b"next") == 1850141795194614755

def inode(mode, links, size=0, blocks=0, parent=0, cookie=0):
    result = bytearray(128)
    pack_into("<4I6Q", result, 0, mode, links, 0, 0,
              size, blocks, parent, 0, cookie, 1)
    return result

def encode_ptr(pointer):
    return pack("<QQIB3x", *pointer)

def chunks(entries):
    result = [[]]
    used = 48
    for key, payload in sorted(entries):
        width = 21 + len(payload)
        if used + width > NODE:
            result.append([])
            used = 48
        result[-1].append((key, payload))
        used += width
    return result

def write_node(address, tree, level, entries):
    raw = bytearray(NODE)
    pack_into("<8sIBBH16sQQ", raw, 0, b"BREENFSN", 0, tree, level,
              len(entries), UUID, address, GENERATION)
    end = NODE
    for index, (key, payload) in enumerate(entries):
        if level == 0:
            end -= len(payload)
            raw[end:end + len(payload)] = payload
            pack_into("<QBQHH", raw, 48 + index * 21, *key, end, len(payload))
        else:
            pack_into("<QBQQQI", raw, 48 + index * 37, *key, *payload[:3])
    checksum = crc(raw[12:])
    pack_into("<I", raw, 8, checksum)
    image[address * BLOCK:(address + 4) * BLOCK] = raw
    return (address, GENERATION, checksum, level)

def node_total(leaves):
    total = leaves
    while leaves > 1:
        leaves = (leaves + 299) // 300
        total += leaves
    return total

def space_groups(records):
    if WIDE_ORPHAN:
        records = sorted(records)
        width = 2 if GROWTH_ORPHAN else 3
        return [records[i:i + width] for i in range(0, len(records), width)]
    leaves = chunks(records)
    if WIDE:
        return [leaf[i:i + 8] for leaf in leaves for i in range(0, len(leaf), 8)]
    return leaves

def write_tree(tree, leaves, addresses):
    addresses = iter(addresses)
    children = [(leaf[0][0], write_node(next(addresses), tree, 0, leaf)) for leaf in leaves]
    level = 0
    while len(children) > 1:
        level += 1
        children = [(group[0][0], write_node(next(addresses), tree, level, group))
                    for i in range(0, len(children), 300) if (group := children[i:i+300])]
    assert next(addresses, None) is None
    return children[0][1]

def reference(kind, length):
    return pack("<IB3xQ", 1, kind, 1) + (pack("<I", data_crc) * length if kind == 3 else b"")

def records(node_count):
    used = 20 + 4 * node_count
    if FRAGMENTED:
        # Pair one allocated block with one isolated FREE block through
        # the fragmented portion. The tail supplies 8192 COW units.
        tail = PENDING_START - 4 * TAIL_UNITS
        runs = [(addr, 1) for addr in range(used, tail, 2)]
        free = [(addr + 1, 1) for addr, _ in runs]
        return runs, free + [(tail, 4 * TAIL_UNITS)]
    if WIDE_ORPHAN:
        free_start = PENDING_START - FREE_COUNT
        # Use live refs to make the tree wide, leaving one FREE run so the
        # cleanup stays within the trial workspace before restart is priced.
        individual_end = used + 5600
        assert individual_end < free_start
        runs = [(addr, 1) for addr in range(used, individual_end)]
        runs += [(addr, min(256, free_start - addr))
                 for addr in range(individual_end, free_start, 256)]
        return runs, [(free_start, FREE_COUNT)]
    runs = []
    free = []
    remaining = FREE_COUNT - UNITS * 4
    sizes = [4] * UNITS + [3] * (remaining // 3)
    if remaining % 3:
        sizes.append(remaining % 3)
    for size in sizes:
        free.append((used + 1, size))
        runs.append((used, 1))
        used += size + 1
    named_end = PENDING_START - JOURNAL_BLOCKS
    while used < named_end:
        length = 1 if len(runs) < VICTIM_EXTENTS else min(256, named_end - used)
        runs.append((used, length))
        used += length
    return runs, free

data_block = bytes(BLOCK) if FRAGMENTED else b"A" * BLOCK
data_crc = crc(data_block)
node_count = (node_total((VICTIM_EXTENTS + 362) // 363 or 1) if FRAGMENTED else VICTIM_EXTENTS) + DEAD_COUNT + 20
while True:
    data_runs, free_runs = records(node_count)
    assert all(length == 1 for _, length in data_runs[:VICTIM_EXTENTS])
    orphan_runs = data_runs[:VICTIM_EXTENTS]
    named_runs = data_runs[VICTIM_EXTENTS:]
    blocks = sum(length for _, length in named_runs)
    fs_records = [
        ((2, 1, 0), inode(0o40755, 2, size=3 if TRIM else 2, parent=2, cookie=5 if TRIM else 4)),
        ((16, 1, 0), inode(0o100644, int(TRIM), size=BLOCK if TRIM else VICTIM_EXTENTS * BLOCK, blocks=VICTIM_EXTENTS)),
        ((17, 1, 0), inode(0o100644, 1)),
        ((18, 1, 0), inode(0o100644, 1, size=blocks * BLOCK, blocks=blocks)),
        ((2, 0x10, 1850141795194614755), pack("<QBB4s", 17, 1, 4, b"next")),
        ((2, 0x11, 2), pack("<QBB4s", 17, 1, 4, b"next")),
        ((2, 0x10, 12185459913159613724), pack("<QBB4s", 18, 1, 4, b"fill")),
        ((2, 0x11, 3), pack("<QBB4s", 18, 1, 4, b"fill")),
    ]
    if TRIM:
        # Link victim under the name "next", and preserve the original second file
        # as its own inode only in the large ORPHAN fixture.
        fs_records = [(key, value) for key, value in fs_records
                      if key != (17, 1, 0)]
        fs_records[0] = ((2, 1, 0), inode(0o40755, 2, size=2, parent=2, cookie=4))
        fs_records = [(key, pack("<QBB4s", 16, 1, 4, b"next")
                       if key in ((2, 0x10, 1850141795194614755), (2, 0x11, 2))
                       else value) for key, value in fs_records]
        fs_records.append(((ORPHAN, 0x41, 16), pack("<Q", BLOCK)))
    elif UNLINK_EDGE:
        address, _ = named_runs.pop(0)
        fs_records = [(key, inode(0o100644, 1, size=BLOCK, blocks=1) if key == (17, 1, 0)
                       else inode(0o100644, 1, size=(blocks - 1) * BLOCK, blocks=blocks - 1)
                       if key == (18, 1, 0) else value)
                      for key, value in fs_records if key != (16, 1, 0)]
        fs_records.append(((17, 0x20, 0), pack("<QIIII", address, 1, 0, 1, 0)))
    elif DEAD_COUNT or EDGE:
        fs_records = [(key, value) for key, value in fs_records if key != (16, 1, 0)]
    elif LINKED:
        fs_records = [(key, inode(0o100644, 1, size=VICTIM_EXTENTS * BLOCK, blocks=VICTIM_EXTENTS)
                       if key == (16, 1, 0) else pack("<QBB4s", 16, 1, 4, b"next")
                       if key in ((2, 0x10, 1850141795194614755), (2, 0x11, 2)) else value)
                      for key, value in fs_records if key != (17, 1, 0)]
    else:
        fs_records.append(((ORPHAN, 0x40, 16), b""))
    offset = 0
    for address, length in named_runs:
        fs_records.append(((18, 0x20, offset * BLOCK),
                           pack("<QIIII", address, length, 0, length, 0)))
        offset += length
    orphan_records = [((16, 0x20, i * BLOCK), pack("<QIIII", address, 1, 0, 1, 0))
                      for i, (address, _) in enumerate(orphan_runs)]
    prefix = sorted(entry for entry in fs_records if entry[0][0] <= 16)
    suffix = [entry for entry in fs_records if entry[0][0] > 16]
    orphan_leaves = chunks(orphan_records) if FRAGMENTED_ORPHAN > 1 else [[item] for item in orphan_records]
    # XATTR (0x30) items sort after the orphan's EXTENT (0x20) items.
    xattr_records = [((16, 0x30, siphash24(bytes(16), name)), pack("<BH", len(name), 1) + name + b"v")
                     for name in (f"user.k{n}".encode() for n in range(ORPHAN_XATTRS))]
    xattr_leaves = chunks(sorted(xattr_records)) if xattr_records else []
    fs_leaves = [prefix] + orphan_leaves + xattr_leaves + chunks(suffix)
    if DEAD_COUNT or EDGE or UNLINK_EDGE:
        fs_leaves = chunks(fs_records)
    fs_count = node_total(len(fs_leaves))
    addresses = list(range(20, 20 + 4 * node_count, 4))
    space_records = [((addr, 0x80, size), reference(3, size)) for addr, size in data_runs]
    if JOURNAL:
        space_records.append(((PENDING_START - JOURNAL_BLOCKS, 0x80, JOURNAL_BLOCKS), reference(4, JOURNAL_BLOCKS)))
    space_records += [((FREE, 0x81, addr), pack("<Q", size)) for addr, size in free_runs]
    if LOW or (UNLINK_EDGE and (EDGE_UNITS is None or PROMOTE_EDGE)):
        space_records.append(((FREE + 16, 0x82, PENDING_START),
                              pack("<2Q", TOTAL - 4 - PENDING_START, 1 if LOW else 2)))
    first_dead = fs_count + int(TRIM)
    after_dead = first_dead + DEAD_COUNT
    space_records += [((addr, 0x80, 4), reference(1 if i < first_dead else 2, 4))
                      for i, addr in enumerate(addresses) if not first_dead <= i < after_dead]
    space_records += [((addr, 0x83, 4), b"") for addr in addresses[first_dead:after_dead]]
    space_records.append(((ROOT, 0x90, 1), bytes(65) + b"root"))
    if TRIM:
        space_records.append(((ROOT, 0x90, 2), bytes(65) + b"staged"))
    space_leaves = space_groups(space_records)
    expected_nodes = after_dead + node_total(len(space_leaves))
    if expected_nodes == node_count:
        break
    node_count = expected_nodes
fs_root = write_tree(1, fs_leaves, addresses[:fs_count])
root_record = (encode_ptr(fs_root) + pack("<QQQ", 19, 0, 1) + bytes(16) + bytes([4]) + b"root")
if TRIM:
    default = write_node(addresses[fs_count], 1, 0,
                         [((2, 1, 0), inode(0o40755, 2, parent=2, cookie=2))])
    space_records[-2] = ((ROOT, 0x90, 1), encode_ptr(default)
                        + pack("<QQQ", 16, 0, 1) + bytes(16) + bytes([4]) + b"root")
    space_records[-1] = ((ROOT, 0x90, 2), root_record[:-5] + bytes([6]) + b"staged")
else:
    space_records[-1] = ((ROOT, 0x90, 1), root_record)
for address in addresses[first_dead:after_dead]:
    write_node(address, 1, 0, [((2, 1, 0), inode(0o40755, 2, parent=2, cookie=2))])
space_leaves = space_groups(space_records)
space_root = write_tree(2, space_leaves, addresses[after_dead:])
if not FRAGMENTED:
    for address, length in data_runs:
        image[address * BLOCK:(address + length) * BLOCK] = data_block * length

free_blocks = sum(length for _, length in free_runs)
node_units = sum(length // 4 for _, length in free_runs)
if FRAGMENTED:
    assert free_blocks > 1_000_000 and node_units == TAIL_UNITS
else:
    assert (free_blocks, node_units) == (FREE_COUNT, UNITS)
for ring, start in enumerate((16, TOTAL - 4)):
    if LOW and ring == 1:
        continue
    slot = GENERATION % 4
    raw = bytearray(BLOCK)
    pack_into("<8sII16sQBB2xII4x4Q", raw, 0, b"BREENFSS", 0, 1, UUID,
              GENERATION, ring, slot, BLOCK, NODE, TOTAL, 0, int(TRIM), 3 if JOURNAL else 1)
    raw[88:112] = encode_ptr(space_root)
    pack_into("<QQQ", raw, 112, free_blocks + int(KIND == "invalid-stock"), 4096, 3 if TRIM else 2)
    if JOURNAL:
        # journal_start, journal_blocks, journal_seq (the first entry's).
        pack_into("<QQQ", raw, 296, PENDING_START - JOURNAL_BLOCKS, JOURNAL_BLOCKS, 1)
    pack_into("<I", raw, 8, crc(raw[12:]))
    image[(start + slot) * BLOCK:(start + slot + 1) * BLOCK] = raw
if JOURNAL:
    # One entry (design 2.2): header (its first record number 0, matching the
    # journal_record of 0 the superblock holds at byte 328), a TOUCH record (tag 2:
    # ino, then atime, mtime and ctime as seconds and nanoseconds) for the
    # root directory, padded to one block, CRC-32C over bytes 12.. at offset 8.
    stamp = pack("<qI", TOUCH_SECONDS, 0)
    body = pack("<Q", 2) + stamp * 3
    payload = pack("<BI", 2, len(body)) + body
    entry = bytearray(BLOCK)
    pack_into("<8sII16sQQIIIIQ", entry, 0, b"BFSJENT1", 0, 1, UUID, 0, 1, 1, len(payload), 1, 0, 1)
    entry[72:72 + len(payload)] = payload
    pack_into("<I", entry, 8, crc(entry[12:]))
    start = PENDING_START - JOURNAL_BLOCKS
    image[start * BLOCK:(start + 1) * BLOCK] = entry
if FRAGMENTED:
    image.close()
else:
    Path(sys.argv[1]).write_bytes(image)
print(f"generation={GENERATION} FREE={free_blocks} units={node_units} DEAD={DEAD_COUNT} "
      f"orphan_extents={VICTIM_EXTENTS} free_runs={len(free_runs)}")
