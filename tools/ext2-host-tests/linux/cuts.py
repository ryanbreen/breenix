#!/usr/bin/env python3
"""What a loss of power left of the disks that this driver writes by their journal, as
a Linux finds it. Run as root on a Linux with loop devices and e2fsprogs:

    cuts.py FOLDER [COUNT]

`EXT4_POWER=FOLDER cargo test journaled` in ../src makes for each disk NAME.made, as it
was, and NAME.writes, each sector that was written and each flush. For COUNT losses of
power, after any sector, and with any of those since the last flush, Linux mounts the
disk, and e2fsck then finds nothing. Its tree is that of a copy that e2fsck replayed,
which the tests compare with what there was.
"""
import glob
import os
import random
import struct
import subprocess
import sys

FLUSH = (1 << 64) - 1


def run(*args, codes=(0,)):
    done = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
    if done.returncode not in codes:
        raise RuntimeError(f"{args}: {done.returncode}: {done.stdout}")
    return done.stdout


def tree(image, top):
    """Everything on the disk: its mode, links, and content."""
    run("mount", "-o", "loop", image, top)
    found = {}
    for path, folders, files in os.walk(top):
        for name in folders + files:
            full = os.path.join(path, name)
            info = os.lstat(full)
            what = (info.st_mode, info.st_nlink, info.st_size)
            if os.path.islink(full):
                what += (os.readlink(full),)
            elif os.path.isfile(full):
                with open(full, "rb") as file:
                    what += (file.read(),)
            found[os.path.relpath(full, top)] = what
    run("umount", top)
    return found


def main():
    folder, count = sys.argv[1], int((sys.argv + ["200"])[2])
    top, image, other = "/tmp/cuts-disk", "/tmp/cuts.img", "/tmp/cuts-other.img"
    os.makedirs(top, exist_ok=True)
    for name in sorted(glob.glob(f"{glob.escape(folder)}/*.made")):
        with open(name, "rb") as file:
            made = file.read()
        with open(name[:-5] + ".writes", "rb") as file:
            log = file.read()
        writes, flushed, at = [], [0], 0
        while at < len(log):
            place = struct.unpack("<Q", log[at:at + 8])[0]
            if place == FLUSH:
                flushed.append(len(writes))
                at += 8
            else:
                writes.append((place, log[at + 8:at + 520]))
                at += 520
        chance, paths = random.Random(name), 0
        for number in range(count):
            end = chance.randrange(len(writes) + 1)
            certain = max(flush for flush in flushed if flush <= end)
            share = chance.choice([0.1, 0.3, 0.5, 0.8, 1])
            disk = bytearray(made)
            for index, (place, sector) in enumerate(writes[:end]):
                if index < certain or chance.random() < share:
                    disk[place:place + 512] = sector
            for path in (image, other):
                with open(path, "wb") as file:
                    file.write(disk)
            try:
                run("dmesg", "-C")
                ours = tree(image, top)
                said = [line for line in run("dmesg").splitlines() if "EXT4-fs" in line and ("rror" in line or "arning" in line)]
                if said:
                    raise RuntimeError(said[:5])
                run("e2fsck", "-fn", image)
                run("e2fsck", "-p", other, codes=(0, 1))
                if tree(other, top) != ours:
                    raise RuntimeError("Linux and e2fsck have different trees")
            except RuntimeError as error:
                os.replace(image, name[:-5] + ".failed")
                sys.exit(f"{name}, sectors up to {end}, {certain} of them for certain, share {share}: {error}")
            paths += len(ours)
        print(f"{os.path.basename(name)[:-5]}: {count} losses of power, {paths} paths", flush=True)


main()
