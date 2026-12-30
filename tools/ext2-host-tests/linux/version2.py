#!/usr/bin/env python3
"""How wide the tags are in a journal with checksums of version 2. Run as root on a
Linux with loop devices and e2fsprogs:

    version2.py FOLDER

No Linux writes such a journal today, and each replays one. debugfs makes a disk with
four blocks in one, and a copy of it gets the same tags at the width of the published
description of the layout: 8 bytes, or 12 with 64 bits. Each disk is mounted, and what
is in the four blocks then tells what this kernel takes for a journal of version 2.
FOLDER gets, for each disk, NAME.img, and NAME.after, what the kernel made of it.
"""
import os
import struct
import subprocess
import sys

MAGIC = 0xC03B3998
SIZE = 1024


def run(*args, codes=(0,), say=None):
    done = subprocess.run(args, input=say, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if done.returncode not in codes:
        sys.exit(f"{args}: {done.returncode}: {done.stdout}")
    return done.stdout


def crc32c(crc, data):
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = crc >> 1 ^ (0x82F63B78 if crc & 1 else 0)
    return crc


def contents(number):
    # One of them begins as a block of a journal does.
    start = struct.pack(">I", MAGIC) if number == 2 else b"new "
    return (start + f"block {number} ".encode() * 200)[:SIZE]


def narrower(disk, wide, narrow):
    """The descriptor in `disk` with tags of `narrow` bytes instead of `wide`."""
    at = next(at for at in range(0, len(disk), SIZE) if disk[at:at + 8] == struct.pack(">II", MAGIC, 1))
    block = bytes(disk[at:at + SIZE])
    print("  descriptor, block", at // SIZE, block[:80].hex(" ", 4))
    print("  features", next(disk[start + 36:start + 48].hex(" ", 4) for start in range(0, len(disk), SIZE) if disk[start:start + 8] == struct.pack(">II", MAGIC, 4)))
    uuid = next(disk[start + 48:start + 64] for start in range(0, len(disk), SIZE) if disk[start:start + 8] == struct.pack(">II", MAGIC, 4))
    new, place, last = bytearray(block[:12]), 12, False
    while not last:
        flags = struct.unpack(">H", block[place + 6:place + 8])[0]
        new += block[place:place + narrow]
        place += wide
        if not flags & 2:
            new += block[place:place + 16]
            place += 16
        last = bool(flags & 8)
    new += bytes(SIZE - len(new))
    new[-4:] = struct.pack(">I", crc32c(crc32c(0xFFFFFFFF, uuid), new))
    old = block[:-4] + bytes(4)
    assert struct.pack(">I", crc32c(crc32c(0xFFFFFFFF, uuid), old)) == block[-4:], "the checksum is another one"
    disk[at:at + SIZE] = new


def main(out):
    os.makedirs(f"{out}/mnt", exist_ok=True)
    for name, features, wide in [("sum-64", "metadata_csum", 14), ("sum-32", "metadata_csum,^64bit", 10)]:
        image, data = f"{out}/{name}.img", f"{out}/data"
        if os.path.exists(image):
            os.unlink(image)
        run("mke2fs", "-q", "-F", "-t", "ext4", "-b", str(SIZE), "-J", "size=1", "-O", features, image, "8M")
        with open(data, "wb") as file:
            for number in range(4):
                file.write(contents(number))
        # Blocks that nothing uses, near the end.
        blocks = [7000, 7001, 7002, 7003]
        run("debugfs", "-w", image, say=f"jo -c -v 2\njw -b {','.join(map(str, blocks))} {data}\njc\n")
        with open(image, "rb") as file:
            wide_disk = file.read()
        narrow_disk = bytearray(wide_disk)
        print(name)
        narrower(narrow_disk, wide, wide - 2)
        for width, disk in [(wide, wide_disk), (wide - 2, narrow_disk)]:
            path = f"{out}/{name}-{width}.img"
            with open(path, "wb") as file:
                file.write(disk)
            after = f"{out}/{name}-{width}.after"
            with open(after, "wb") as file:
                file.write(disk)
            done = subprocess.run(["mount", "-t", "ext4", "-o", "loop", after, f"{out}/mnt"], capture_output=True, text=True)
            if done.returncode == 0:
                run("umount", f"{out}/mnt")
            with open(after, "rb") as file:
                now = file.read()
            right = [now[block * SIZE:][:SIZE] == contents(number) for number, block in enumerate(blocks)]
            print(f"  tags of {width} bytes: mount says {done.returncode} {done.stderr.strip()!r}, blocks {right}")


main(sys.argv[1])
