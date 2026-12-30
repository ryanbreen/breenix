#!/usr/bin/env python3
"""Disks of ext3 and ext4 that a Linux was in the middle of writing, and what it
reads from each of them itself. Run as root on a Linux with loop devices, e2fsprogs,
and btrfs:

    journals.py FOLDER [NAME...]

A disk is a file of a btrfs, which copies it whole between two writes: the copy is what
a loss of power leaves. FOLDER gets, for each copy, NAME.img and NAME.tar, the tree
that Linux shows after its own replay, with NAME.txt, what e2fsck says after that.
`linux_journals` in ../src reads them.
"""
import os
import random
import shutil
import subprocess
import sys

MAGIC = bytes.fromhex("c03b3998")
KINDS = {
    "ext3-1k": (["-t", "ext3", "-b", "1024", "-J", "size=1"], "commit=1"),
    "ext3-4k": (["-t", "ext3", "-b", "4096", "-J", "size=4"], "commit=1"),
    "ext4-sum": (["-t", "ext4", "-b", "1024", "-J", "size=1", "-O", "^metadata_csum"], "commit=1,journal_checksum"),
    "ext3-data": (["-t", "ext3", "-b", "1024", "-J", "size=2"], "commit=1,data=journal"),
    "ext4-1k": (["-t", "ext4", "-b", "1024", "-J", "size=1"], "commit=1"),
    "ext4-4k": (["-t", "ext4", "-b", "4096", "-J", "size=4"], "commit=1"),
    "ext4-32": (["-t", "ext4", "-b", "1024", "-J", "size=1", "-O", "^metadata_csum,^64bit"], "commit=1"),
    "ext4-64": (["-t", "ext4", "-b", "1024", "-J", "size=1", "-O", "^metadata_csum"], "commit=1"),
    "ext4-data": (["-t", "ext4", "-b", "4096", "-J", "size=4"], "commit=1,data=journal"),
    "ext4-list": (["-t", "ext4", "-b", "1024", "-J", "size=1", "-O", "^orphan_file"], "commit=1"),
    "ext4-map": (["-t", "ext4", "-b", "1024", "-J", "size=1", "-O", "^extent,^64bit,^orphan_file"], "commit=1"),
}


def run(*args, codes=(0,)):
    done = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if done.returncode not in codes:
        sys.exit(f"{args}: {done.returncode}: {done.stdout}")
    return done.stdout


class Work:
    """A mix of what programs do to files, the same one for each seed."""

    def __init__(self, top, seed):
        self.top, self.random, self.files, self.open, self.number = top, random.Random(seed), [], [], 0

    def content(self):
        size = self.random.choice([0, 10, 300, 1000, 5000, 20_000, 70_000])
        start = MAGIC if self.random.random() < 0.3 else b""
        return (start + self.random.randbytes(1024 - len(start))) * (size // 1024) + self.random.randbytes(size % 1024)

    def step(self):
        pick = self.random.random()
        self.number += 1
        name = f"{self.top}/d{self.random.randrange(6)}/{'n' * self.random.randrange(1, 60)} {self.number}"
        if pick < 0.45 or len(self.files) < 5:
            os.makedirs(os.path.dirname(name), exist_ok=True)
            with open(name, "wb") as file:
                file.write(self.content())
                if self.random.random() < 0.2:
                    os.fsync(file.fileno())
            self.files.append(name)
        elif pick < 0.55:
            old = self.files.pop(self.random.randrange(len(self.files)))
            os.rename(old, name) if os.path.isdir(os.path.dirname(name)) else os.unlink(old)
            if os.path.exists(name):
                self.files.append(name)
        elif pick < 0.65:
            os.truncate(self.random.choice(self.files), self.random.randrange(30_000))
        elif pick < 0.75:
            with open(self.random.choice(self.files), "ab") as file:
                file.write(self.content())
        elif pick < 0.80:
            # Without a name, and still in use.
            name = self.files.pop(self.random.randrange(len(self.files)))
            self.open.append(open(name, "r+b"))
            os.unlink(name)
            if len(self.open) > 6:
                self.open.pop(0).close()
        elif pick < 0.82:
            # The blocks of folders become those of files, which takes them back.
            folder = f"{self.top}/d{self.random.randrange(6)}"
            shutil.rmtree(folder, ignore_errors=True)
            self.files = [name for name in self.files if not name.startswith(folder + "/")]
        else:
            os.unlink(self.files.pop(self.random.randrange(len(self.files))))

    def end(self):
        for file in self.open:
            file.close()


def mounted(image, where, options, kind):
    os.makedirs(where, exist_ok=True)
    run("mount", "-t", kind, "-o", f"loop,{options}", image, where)


def main(out, names):
    os.makedirs(out, exist_ok=True)
    pool, disk, seen = f"{out}/pool", f"{out}/disk", f"{out}/seen"
    with open(f"{out}/pool.img", "wb") as file:
        file.truncate(4 << 30)
    run("mkfs.btrfs", "-q", "-f", f"{out}/pool.img")
    mounted(f"{out}/pool.img", pool, "noatime", "btrfs")
    for number, name in enumerate(names):
        options, how = KINDS[name]
        image, kind = f"{pool}/{name}", options[1]
        run("mke2fs", "-q", "-F", *options, "-N", "2048", image, "24M")
        mounted(image, disk, how, kind)
        work, copies = Work(disk, number), []
        when = random.Random(number + 100)
        for step in range(1500):
            work.step()
            if step > 60 and when.random() < 0.008:
                copy = f"{name}-{len(copies)}"
                run("cp", "--reflink=always", image, f"{pool}/{copy}.img")
                copies.append(copy)
        work.end()
        run("umount", disk)
        for copy in copies:
            shutil.copy(f"{pool}/{copy}.img", f"{out}/{copy}.img")
            replayed = f"{pool}/{copy}.replayed"
            shutil.copy(f"{pool}/{copy}.img", replayed)
            mounted(replayed, seen, "noatime", kind)
            run("tar", "-C", seen, "--exclude=./lost+found", "-cf", f"{out}/{copy}.tar", ".")
            run("umount", seen)
            with open(f"{out}/{copy}.txt", "w") as file:
                file.write(run("dumpe2fs", "-h", f"{out}/{copy}.img"))
                file.write(run("e2fsck", "-fn", replayed, codes=(0, 4)))
        print(name, len(copies), flush=True)
    run("umount", pool)


main(sys.argv[1], sys.argv[2:] or list(KINDS))
