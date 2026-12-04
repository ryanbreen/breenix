"""Build the sparse 8 GiB shared-root fixture from ledger line 819."""
from struct import pack, pack_into
import sys

BLOCK = 4096
NODE = 4 * BLOCK
TOTAL = 2097152
UUID = bytes(range(16))
GENERATION = 2
ROOT = 0xFFFFFFFFFFFFFF10
FREE = 0xFFFFFFFFFFFFFF20
nodes = {}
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
    pack_into("<4I6Q", result, 0, mode, links, 0, 0,
              size, blocks, parent, 0, cookie, 1)
    return result

def encode_ptr(pointer):
    return pack("<QQIB3x", *pointer)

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
    nodes[address] = raw
    return (address, GENERATION, checksum, level)

def node_total(leaves):
    total = leaves
    while leaves > 1:
        leaves = (leaves + 440) // 441
        total += leaves
    return total

def write_tree(tree, leaves, addresses):
    addresses = iter(addresses)
    children = [(leaf[0][0], write_node(next(addresses), tree, 0, leaf)) for leaf in leaves]
    level = 0
    while len(children) > 1:
        level += 1
        children = [(group[0][0], write_node(next(addresses), tree, level, group))
                    for i in range(0, len(children), 441) if (group := children[i:i+441])]
    assert next(addresses, None) is None
    return children[0][1]


def write_image(space, free_blocks):
    with open(sys.argv[1], "wb") as f:
        f.truncate(TOTAL*BLOCK)
        for addr, data in nodes.items():
            f.seek(addr*BLOCK)
            f.write(data)
        for ring, start in enumerate([16,TOTAL-4]):
            raw = bytearray(BLOCK)
            pack_into("<8sII16sQBB2xII4x4Q",raw,0,b"BREENFSS",0,1,UUID,GENERATION,ring,2,BLOCK,NODE,TOTAL,0,0,1)
            raw[88:112] = encode_ptr(space)
            pack_into("<QQQ",raw,112,free_blocks,10485,3)
            pack_into("<I",raw,8,crc(raw[12:]))
            f.seek((start+2)*BLOCK)
            f.write(raw)


if "--shared-leaf" in sys.argv[2:]:
    # Ledger line 824: a SPACE leaf is the only allocation released.
    fs = write_node(20, 1, 0, [((2, 1, 0), inode(0o40755, 2, parent=2, cookie=2))])
    free_blocks = TOTAL - 4 - 28

    def root(flags, name):
        return encode_ptr(fs) + pack("<QQQ", 16, flags, 1) + bytes(16) + bytes([len(name)]) + name

    space = write_node(24, 2, 0, [
        ((20, 0x80, 4), pack("<IB3xQ", 2, 1, 1)),
        ((24, 0x80, 4), pack("<IB3xQ", 1, 2, 1)),
        ((ROOT, 0x90, 1), root(0, b"root")),
        ((ROOT, 0x90, 2), root(1, b"dense")),
        ((FREE, 0x81, 28), pack("<Q", free_blocks)),
    ])
    write_image(space, free_blocks)
    sys.exit(0)


# The default ROOT and the snapshot share the full internal FS root. Child
# REF keys are spread across the full fan-out of the level-one SPACE tree.
children = []
leaves = []
first_slack = 11 * 256 + 74
first_payload = 1024 + first_slack
gap = 2004 + first_payload
take = lambda index: 2000 + index * 1028 + (first_slack + 1 if index else 0)
zero_checksum = crc(bytes(BLOCK))
internal = lambda addr: ((addr,0x80,4), pack("<IB3xQ",1,1,1))
data_ref = lambda addr,length,crc: ((addr,0x80,length),pack("<IB3xQ",1,3,1)+pack("<I",crc)*length)
extent = lambda logical,physical,length: ((18,0x20,logical*BLOCK),pack("<QIIII",physical,length,0,length,0))
directory = pack("<QBB4s",18,1,4,b"fill")
directory_items = [
    ((2,1,0), inode(0o40755,2,size=1,parent=2,cookie=3)),
    ((2,0x10,12185459913159613724),directory),
    ((2,0x11,2),directory),
]
size = (441*1024+first_slack+1)*BLOCK
blocks = 441*1024+first_slack
for i in range(441):
    addr = take(i)
    refs = [internal(addr)]
    lengths = [256]*4 if i else [256]*15 + [74]
    logical = 1024*i + (first_slack + 1 if i else 0)
    physical = addr + 4
    entries = [] if i else directory_items + [((18,1,0),inode(0o100644,1,size=size,blocks=blocks))]
    for length in lengths:
        entries.append(extent(logical,physical,length))
        refs.append(data_ref(physical,length,zero_checksum))
        logical += length
        physical += length
    children.append((entries[0][0],write_node(addr,1,0,entries)))
    leaves.append(refs)
dense_ptr = write_node(28,1,1,children)
root_ptr = dense_ptr
root_ref = ((28,0x80,4),pack("<IB3xQ",2,1,1))
base_leaves = [[root_ref] + leaves[0],
               leaves[1]+leaves[2], leaves[3]+leaves[4], leaves[5]+leaves[6]] + leaves[7:]
space_start = 800000
used = [(0,20),(28,4),(take(0),gap-take(0)),(take(1),440*1028),
        (space_start,4*512),(TOTAL-4,4)]
free = [(left+length,right-(left+length)) for (left,length),(right,_) in zip(used,used[1:]) if left+length<right]
roots = [
    ((ROOT,0x90,1),encode_ptr(root_ptr)+pack("<QQQ",19,0,1)+bytes(16)+bytes([4])+b"root"),
    ((ROOT,0x90,2),encode_ptr(dense_ptr)+pack("<QQQ",19,1,1)+bytes(16)+bytes([5])+b"dense"),
]
extra = 512
while True:
    space_refs = [((a,0x80,4),pack("<IB3xQ",1,2,1)) for a in range(space_start,space_start+extra*4,4)]
    revised = [(s,l) if s != space_start+512*4 else (space_start+extra*4,l+4*(512-extra)) for s,l in free]
    records = roots + [((FREE,0x81,start),pack("<Q",length)) for start,length in revised]
    tail = space_refs + records
    leaves = base_leaves + [tail[:170],tail[170:340],tail[340:]]
    capacity = node_total(len(leaves))
    if capacity == extra:
        free_blocks = sum(l for _,l in revised)
        break
    extra = capacity
space_ptr = write_tree(2,leaves,range(space_start,space_start+4*capacity,4))
assert len(leaves) == 441 and space_ptr[3] == 1, (len(leaves), space_ptr)
assert (gap,1) in revised
print(f"write offset={first_payload*BLOCK} logical={first_payload} physical={gap}")
write_image(space_ptr, free_blocks)
print(f"FREE={free_blocks} SPACE nodes={capacity} SPACE level={space_ptr[3]}")
