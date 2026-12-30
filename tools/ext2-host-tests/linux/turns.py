#!/usr/bin/env python3
"""A Linux reads and changes the disks of ext4 that this driver wrote. Run as root on
a Linux with loop devices and e2fsprogs:

    turns.py FOLDER [SEED]

FOLDER has NAME.img and NAME.tar for each disk, what is to be on it
(`what_is_written_is_clean_and_equal` in ../src makes them). Linux has to show just
that. Then it changes the tree, with attributes that files share and folders that get
an index, and FOLDER has the disk and its tree after that. `linux_turns` in ../src
takes the next turn, and this the one after it.
"""
import glob
import os
import random
import shutil
import stat
import struct
import subprocess
import sys


def run(*args, codes=(0,)):
    done = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
    if done.returncode not in codes:
        sys.exit(f"{args}: {done.returncode}: {done.stdout}")
    return done.stdout


def tree(top):
    """Everything below `top`: kind, mode, links, and content."""
    found = {}
    for path, folders, files in os.walk(top):
        for name in folders + files:
            full = os.path.join(path, name)
            info = os.lstat(full)
            what = [stat.S_IFMT(info.st_mode)]
            if stat.S_ISLNK(info.st_mode):
                what.append(os.readlink(full))
            else:
                what.append(stat.S_IMODE(info.st_mode))
            if stat.S_ISREG(info.st_mode):
                with open(full, "rb") as file:
                    what += [info.st_nlink, file.read()]
            found[os.path.relpath(full, top)] = what
    found.pop("lost+found", None)
    return found


def acl(entries):
    return struct.pack("<I", 2) + b"".join(struct.pack("<HHI", *entry) for entry in entries)


NOBODY = 0xffffffff
# The owner, user 1000, the group, the mask, and all others.
SHARED = acl([(1, 6, NOBODY), (2, 6, 1000), (4, 4, NOBODY), (16, 6, NOBODY), (32, 4, NOBODY)])


def change(top, seed):
    chance = random.Random(seed)
    files, folders = [], [top]
    for path, below, names in os.walk(top):
        folders += [os.path.join(path, name) for name in below if name != "lost+found"]
        files += [os.path.join(path, name) for name in names]
    files = [path for path in sorted(files) if not os.path.islink(path)]
    folders = sorted(path for path in folders if len(path) < 400)
    many = f"{top}/many {seed}"
    os.mkdir(many)
    for number in range(700):
        with open(f"{many}/the name of a file, and its number is {number}", "w") as file:
            file.write("x" * (number % 7))
    for number in range(0, 700, 3):
        os.unlink(f"{many}/the name of a file, and its number is {number}")
    for number in range(90):
        os.mkdir(f"{many}/folder {number}")
    for path in chance.sample(files, len(files) // 5):
        pick = chance.random()
        if pick < 0.3:
            os.unlink(path)
        elif pick < 0.6:
            with open(path, "ab") as file:
                file.write(chance.randbytes(chance.randrange(20_000)))
        elif pick < 0.8:
            os.truncate(path, chance.randrange(30_000))
        else:
            os.rename(path, f"{chance.choice(folders)}/renamed {seed} {chance.randrange(1 << 30)}")
    for number in range(20):
        path = f"{chance.choice(folders)}/shared {seed} {number}"
        with open(path, "w") as file:
            file.write("attributes")
        os.setxattr(path, "system.posix_acl_access", SHARED)
        os.setxattr(path, "user.long", b"v" * 300)


def main():
    folder, seed = sys.argv[1], int((sys.argv + ["1"])[2])
    top, expected = "/tmp/turns-disk", "/tmp/turns-tree"
    os.makedirs(top, exist_ok=True)
    for image in sorted(glob.glob(f"{glob.escape(folder)}/*.img")):
        name = image[:-4]
        shutil.rmtree(expected, ignore_errors=True)
        os.makedirs(expected)
        run("tar", "-xpf", f"{name}.tar", "-C", expected)
        run("dmesg", "-C")
        run("mount", "-o", "loop", image, top)
        ours, theirs = tree(top), tree(expected)
        # The mode of a link differs between systems.
        wrong = [path for path in ours.keys() | theirs.keys() if ours.get(path) != theirs.get(path)]
        if wrong:
            sys.exit(f"{name}: {len(wrong)} differ: {wrong[:5]}")
        change(top, seed)
        run("tar", "-cf", f"{name}.tar", "--exclude=./lost+found", "-C", top, ".")
        run("umount", top)
        said = [line for line in run("dmesg").splitlines() if "EXT4-fs" in line and ("rror" in line or "arning" in line)]
        if said:
            sys.exit(f"{name}: {said[:5]}")
        checked = run("e2fsck", "-fn", image, codes=(0, 4))
        # e2fsck does not like 64 bits without extents.
        wrong = [line for line in checked.splitlines() if line.strip() and not line.startswith(("Pass", "e2fsck"))][:-1]
        wrong = [line for line in wrong if "64bit filesystem needs extents" not in line and "still has errors" not in line]
        if wrong:
            sys.exit(f"{name}: {checked}")
        print(f"{os.path.basename(name)}: {len(ours)} equal")


main()
