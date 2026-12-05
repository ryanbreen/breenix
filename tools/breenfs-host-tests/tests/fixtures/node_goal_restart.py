"""Encode a one-ROOT leaf/leaf cut one node unit below R0 (7 units) whose
recovery needs three promotions, for the #3575 review's restart case.

Layout (block addresses; every one-block data run belongs to file 18):
  21-32, 34-45   FREE, two isolated 12-block runs (6 node units)
  47             PENDING, 1 block, released at generation 2
  48-54          PENDING, 7 blocks, released at generation 1
  56, 58, ... 84 PENDING, 15 isolated blocks, released at generation 2
  86, 90         the FS and SPACE leaves
  95-16379       PENDING, released at generation 2, sorted last
The first promotion takes only the 7-block run. The second takes block 47
and the 15 single blocks: it gains a node unit only when block 47 joins the
7-block run, so its SPACE copy must not land at block 48. Design 2.5's best
fit takes the smallest fitting range, which is that run, so origin/main does
not recover this cut either (#3576).

"best-fit-restart" shrinks the first FREE run to 21-28 (8 blocks) and grows
the second to 30-45 (16 blocks), with data at block 29. Best fit puts the
first promotion's SPACE copy at block 21 and the second's in the exact
4-block range left at 25, so block 47 joins the 7-block run and best fit
certifies the cut in three promotions.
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


def write_node(address, tree, entries):
    raw = bytearray(NODE)
    pack_into("<8sIBBH16sQQ", raw, 0, b"BREENFSN", 0, tree, 0, len(entries), UUID, address, GENERATION)
    end = NODE
    used = 48
    for index, (key, payload) in enumerate(sorted(entries)):
        end -= len(payload)
        raw[end:end + len(payload)] = payload
        pack_into("<QBQHH", raw, 48 + index * 21, *key, end, len(payload))
        used += 21 + len(payload)
    assert used <= NODE, "a leaf/leaf cut needs every item in one node"
    checksum = crc(raw[12:])
    pack_into("<I", raw, 8, checksum)
    image[address * BLOCK:(address + 4) * BLOCK] = raw
    return (address, GENERATION, checksum, 0)


FS_NODE, SPACE_NODE = 86, 90
BEST_FIT = sys.argv[2:] == ["best-fit-restart"]
free_runs = [(21, 8), (30, 16)] if BEST_FIT else [(21, 12), (34, 12)]
singles = list(range(56, 86, 2))
pending_runs = [(47, 1, 2), (48, 7, 1)] + [(start, 1, 2) for start in singles] + [(95, TOTAL - 4 - 95, 2)]
data_runs = [20, 29 if BEST_FIT else 33, 46, 55] + [start + 1 for start in singles] + [94]
assert len(singles) == 15

data_block = b"A" * BLOCK
data_crc = crc(data_block)
for address in data_runs:
    image[address * BLOCK:(address + 1) * BLOCK] = data_block

fs_records = [
    ((2, 1, 0), inode(0o40755, 2, size=2, parent=2, cookie=4)),
    ((17, 1, 0), inode(0o100644, 1)),
    ((18, 1, 0), inode(0o100644, 1, size=len(data_runs) * BLOCK, blocks=len(data_runs))),
    ((2, 0x10, 1850141795194614755), pack("<QBB4s", 17, 1, 4, b"next")),
    ((2, 0x11, 2), pack("<QBB4s", 17, 1, 4, b"next")),
    ((2, 0x10, 12185459913159613724), pack("<QBB4s", 18, 1, 4, b"fill")),
    ((2, 0x11, 3), pack("<QBB4s", 18, 1, 4, b"fill")),
]
fs_records += [((18, 0x20, i * BLOCK), pack("<QIIII", address, 1, 0, 1, 0))
               for i, address in enumerate(data_runs)]
fs_root = write_node(FS_NODE, 1, fs_records)


def reference(kind, length):
    return pack("<IB3xQ", 1, kind, 1) + (pack("<I", data_crc) * length if kind == 3 else b"")


space_records = [((address, 0x80, 1), reference(3, 1)) for address in data_runs]
space_records += [((FS_NODE, 0x80, 4), reference(1, 4)), ((SPACE_NODE, 0x80, 4), reference(2, 4))]
space_records += [((FREE, 0x81, start), pack("<Q", length)) for start, length in free_runs]
space_records += [((PENDING, 0x82, start), pack("<2Q", length, released))
                  for start, length, released in pending_runs]
space_records.append(((ROOT, 0x90, 1), encode_ptr(fs_root) + pack("<QQQ", 19, 0, 1)
                      + bytes(16) + bytes([4]) + b"root"))
space_root = write_node(SPACE_NODE, 2, space_records)

# The loop asserts that blocks 20 to TOTAL - 5 are owned exactly once.
owned = sorted([(a, 1) for a in data_runs] + [(FS_NODE, 4), (SPACE_NODE, 4)] + free_runs
               + [(s, n) for s, n, _ in pending_runs])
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
