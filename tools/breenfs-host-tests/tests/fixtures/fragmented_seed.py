"""Encode the #3575 review's fragmented one-ROOT cut: a leaf FS tree, a
height-one SPACE tree rooted at block 204, and 60 FREE node units against an
R0 of 61 (DEV-271).

Layout (block addresses; every data run belongs to file 18):
  20-23            the FS leaf
  24-199           FREE, 176 blocks (44 node units)
  200-203, 208-211 the SPACE leaves; 204-207 the SPACE root
  212-219          data
  220-228          PENDING, 9 blocks, released at generation 1
  229-295          FREE, 67 blocks (16 node units)
  296-297          data
  298, 300 .. 326  PENDING, 15 isolated blocks, released at generation 1
  299 .. 325, odd  data
  327-2249         data, in extents of at most 256 blocks
  2250-16379       PENDING, released at generation 2, sorted last
Recovery reaches R0 only if its first promotion, of the first 16 PENDING
runs, keeps the node units it has: the 9-block release adds three units when
it joins the intact 67-block run, and two when a SPACE copy has taken that
run's first node. Design 2.5's best fit takes the 67-block run, so origin/main
does not recover this cut either (#3576).

"fragmented-seed-mirror" swaps the two FREE runs' sizes: (24, 64) and
(229, 179), with the 15 isolated releases at 409, 411 .. 437 and data at 88-199
and 408. Best fit spends the 64-block run, and the 9-block release joins the
intact 179-block run for three units, so main recovers it; a node goal at the
SPACE root's end (block 208) takes block 229 instead.
"""
from pathlib import Path
from struct import pack, pack_into
import sys

BLOCK = 4096
NODE = 4 * BLOCK
TOTAL = 16384
GENERATION = 2
UUID = bytes(range(16))
ROOT = 0xFFFFFFFFFFFFFF10
FREE = 0xFFFFFFFFFFFFFF20
PENDING = 0xFFFFFFFFFFFFFF30
MIRROR = sys.argv[2:] == ["fragmented-seed-mirror"]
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


def inode(mode, links, size=0, blocks=0, parent=0, cookie=0):
    result = bytearray(128)
    pack_into("<4I6Q", result, 0, mode, links, 0, 0, size, blocks, parent, 0, cookie, 1)
    return result


def encode_ptr(pointer):
    return pack("<QQIB3x", *pointer)


def write_node(address, tree, level, entries):
    raw = bytearray(NODE)
    pack_into("<8sIBBH16sQQ", raw, 0, b"BREENFSN", 0, tree, level, len(entries), UUID, address, GENERATION)
    end = NODE
    used = 48
    for index, (key, payload) in enumerate(sorted(entries)):
        if level == 0:
            end -= len(payload)
            raw[end:end + len(payload)] = payload
            pack_into("<QBQHH", raw, 48 + index * 21, *key, end, len(payload))
            used += 21 + len(payload)
        else:
            pack_into("<QBQQQI", raw, 48 + index * 37, *key, *payload[:3])
            used += 37
    assert used <= NODE, "every node's items fit in one node"
    checksum = crc(raw[12:])
    pack_into("<I", raw, 8, checksum)
    image[address * BLOCK:(address + 4) * BLOCK] = raw
    return (address, GENERATION, checksum, level)


FS_NODE, SPACE_LEAF_A, SPACE_ROOT, SPACE_LEAF_B = 20, 200, 204, 208
if MIRROR:
    free_runs = [(24, 64), (229, 179)]
    singles = list(range(409, 438, 2))
    data_runs = [(88, 112), (212, 8), (408, 1)]
else:
    free_runs = [(24, 176), (229, 67)]
    singles = list(range(298, 327, 2))
    data_runs = [(212, 8), (296, 2)]
assert len(singles) == 15
assert sum(length // 4 for _, length in free_runs) == 60
pending_runs = [(220, 9, 1)] + [(start, 1, 1) for start in singles] + [(2250, TOTAL - 4 - 2250, 2)]
data_runs += [(start + 1, 1) for start in singles[:-1]]
tail = singles[-1] + 1
data_runs += [(start, min(256, 2250 - start)) for start in range(tail, 2250, 256)]

data_block = b"A" * BLOCK
data_crc = crc(data_block)
for address, length in data_runs:
    image[address * BLOCK:(address + length) * BLOCK] = data_block * length

data_blocks = sum(length for _, length in data_runs)
fs_records = [
    ((2, 1, 0), inode(0o40755, 2, size=2, parent=2, cookie=4)),
    ((17, 1, 0), inode(0o100644, 1)),
    ((18, 1, 0), inode(0o100644, 1, size=data_blocks * BLOCK, blocks=data_blocks)),
    ((2, 0x10, 1850141795194614755), pack("<QBB4s", 17, 1, 4, b"next")),
    ((2, 0x11, 2), pack("<QBB4s", 17, 1, 4, b"next")),
    ((2, 0x10, 12185459913159613724), pack("<QBB4s", 18, 1, 4, b"fill")),
    ((2, 0x11, 3), pack("<QBB4s", 18, 1, 4, b"fill")),
]
offset = 0
for address, length in data_runs:
    fs_records.append(((18, 0x20, offset * BLOCK), pack("<QIIII", address, length, 0, length, 0)))
    offset += length
fs_root = write_node(FS_NODE, 1, 0, fs_records)


def reference(kind, length):
    return pack("<IB3xQ", 1, kind, 1) + (pack("<I", data_crc) * length if kind == 3 else b"")


# Leaf A holds the references, leaf B the ROOT, FREE and PENDING items.
leaf_a = [((address, 0x80, length), reference(3, length)) for address, length in data_runs]
leaf_a += [((FS_NODE, 0x80, 4), reference(1, 4))]
leaf_a += [((address, 0x80, 4), reference(2, 4)) for address in (SPACE_LEAF_A, SPACE_ROOT, SPACE_LEAF_B)]
leaf_b = [((ROOT, 0x90, 1), encode_ptr(fs_root) + pack("<QQQ", 19, 0, 1) + bytes(16) + bytes([4]) + b"root")]
leaf_b += [((FREE, 0x81, start), pack("<Q", length)) for start, length in free_runs]
leaf_b += [((PENDING, 0x82, start), pack("<2Q", length, released)) for start, length, released in pending_runs]
a = write_node(SPACE_LEAF_A, 2, 0, leaf_a)
b = write_node(SPACE_LEAF_B, 2, 0, leaf_b)
space_root = write_node(SPACE_ROOT, 2, 1, [(min(leaf_a)[0], a), (min(leaf_b)[0], b)])

# Blocks 20 to TOTAL - 5 are owned exactly once.
owned = sorted(data_runs + [(FS_NODE, 4), (SPACE_LEAF_A, 4), (SPACE_ROOT, 4), (SPACE_LEAF_B, 4)]
               + free_runs + [(s, n) for s, n, _ in pending_runs])
cursor = 20
for start, length in owned:
    assert start == cursor, (start, cursor)
    cursor += length
assert cursor == TOTAL - 4

free_blocks = sum(length for _, length in free_runs)
for ring, start in enumerate((16, TOTAL - 4)):
    slot = GENERATION % 4
    raw = bytearray(BLOCK)
    pack_into("<8sII16sQBB2xII4x4Q", raw, 0, b"BREENFSS", 0, 1, UUID,
              GENERATION, ring, slot, BLOCK, NODE, TOTAL, 0, 0, 1)
    raw[88:112] = encode_ptr(space_root)
    pack_into("<QQQ", raw, 112, free_blocks, 4096, 2)
    pack_into("<I", raw, 8, crc(raw[12:]))
    image[(start + slot) * BLOCK:(start + slot + 1) * BLOCK] = raw
Path(sys.argv[1]).write_bytes(image)
