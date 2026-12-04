"""Build a two-ROOT v1 image whose 4096 FREE blocks hold UNITS four-block runs (argv[2])."""
from pathlib import Path
from struct import pack, pack_into
import sys

BLOCK = 4096
NODE = 4 * BLOCK
TOTAL = 16384
UUID = bytes(range(16))
UNITS = int(sys.argv[2])
GENERATION = 2
ORPHAN = 0xFFFFFFFFFFFFFF00
ROOT = 0xFFFFFFFFFFFFFF10
FREE = 0xFFFFFFFFFFFFFF20
image = bytearray(TOTAL * BLOCK)

def crc(data):
    value = 0xFFFFFFFF
    for byte in data:
        value ^= byte
        for _ in range(8):
            value = (value >> 1) ^ (0x82F63B78 if value & 1 else 0)
    return value ^ 0xFFFFFFFF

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

def write_tree(tree, leaves, addresses):
    children = [(leaf[0][0], write_node(address, tree, 0, leaf))
                for address, leaf in zip(addresses, leaves)]
    assert len(children) == len(addresses) - 1 and len(children) <= 441
    return write_node(addresses[-1], tree, 1, children)

def reference(kind, length):
    return pack("<IB3xQ", (2 if kind == 4 else 1), (1 if kind == 4 else kind), 1) + (pack("<I", data_crc) * length if kind == 3 else b"")

def records(node_count):
    used = 20 + 4 * node_count
    runs = []
    free = []
    remaining = 4096 - UNITS * 4
    sizes = [4] * UNITS + [3] * (remaining // 3)
    if remaining % 3:
        sizes.append(remaining % 3)
    for size in sizes:
        free.append((used + 1, size))
        runs.append((used, 1))
        used += size + 1
    while used < TOTAL - 4:
        length = min(256, TOTAL - 4 - used)
        runs.append((used, length))
        used += length
    return runs, free

data_block = b"A" * BLOCK
data_crc = crc(data_block)
node_count = 16
while True:
    data_runs, free_runs = records(node_count)
    blocks = sum(length for _, length in data_runs)
    fs_records = [
        ((2, 1, 0), inode(0o40755, 2, size=2, parent=2, cookie=4)),
        ((17, 1, 0), inode(0o100644, 1)),
        ((18, 1, 0), inode(0o100644, 1, size=blocks * BLOCK, blocks=blocks)),
        ((2, 0x10, 1850141795194614755), pack("<QBB4s", 17, 1, 4, b"next")),
        ((2, 0x11, 2), pack("<QBB4s", 17, 1, 4, b"next")),
        ((2, 0x10, 12185459913159613724), pack("<QBB4s", 18, 1, 4, b"fill")),
        ((2, 0x11, 3), pack("<QBB4s", 18, 1, 4, b"fill")),
    ]
    offset = 0
    for address, length in data_runs:
        fs_records.append(((18, 0x20, offset * BLOCK),
                           pack("<QIIII", address, length, 0, length, 0)))
        offset += length
    fs_leaves = chunks(fs_records)
    fs_count = len(fs_leaves) + 1
    addresses = list(range(20, 20 + 4 * node_count, 4))
    space_records = [((addr, 0x80, size), reference(3, size)) for addr, size in data_runs]
    space_records += [((FREE, 0x81, addr), pack("<Q", size)) for addr, size in free_runs]
    space_records += [((addr, 0x80, 4), reference(4 if i == fs_count - 1 else (1 if i < fs_count else 2), 4))
                      for i, addr in enumerate(addresses)]
    space_records.append(((ROOT, 0x90, 1), bytes(65) + b"root"))
    space_records.append(((ROOT, 0x90, 2), bytes(65) + b"kept"))
    space_leaves = chunks(space_records)
    expected_nodes = fs_count + len(space_leaves) + 1
    if expected_nodes == node_count:
        break
    node_count = expected_nodes
fs_root = write_tree(1, fs_leaves, addresses[:fs_count])
root_record = (encode_ptr(fs_root) + pack("<QQQ", 19, 0, 1) + bytes(16) + bytes([4]) + b"root")
space_records[-2] = ((ROOT, 0x90, 1), root_record)
space_records[-1] = ((ROOT, 0x90, 2), encode_ptr(fs_root) + pack("<QQQ", 19, 1, 1) + bytes(16) + bytes([4]) + b"kept")
space_root = write_tree(2, chunks(space_records), addresses[fs_count:])
for address, length in data_runs:
    image[address * BLOCK:(address + length) * BLOCK] = data_block * length

free_blocks = sum(length for _, length in free_runs)
node_units = sum(length // 4 for _, length in free_runs)
assert (free_blocks, node_units) == (4096, UNITS)
for ring, start in enumerate((16, TOTAL - 4)):
    slot = GENERATION % 4
    raw = bytearray(BLOCK)
    pack_into("<8sII16sQBB2xII4x4Q", raw, 0, b"BREENFSS", 0, 1, UUID,
              GENERATION, ring, slot, BLOCK, NODE, TOTAL, 0, 0, 1)
    raw[88:112] = encode_ptr(space_root)
    pack_into("<QQQ", raw, 112, free_blocks, 4096, 3)
    pack_into("<I", raw, 8, crc(raw[12:]))
    image[(start + slot) * BLOCK:(start + slot + 1) * BLOCK] = raw
Path(sys.argv[1]).write_bytes(image)
print(f"generation={GENERATION} FREE={free_blocks} node_units={node_units} PENDING=0 DEAD=0 ORPHAN=0")
