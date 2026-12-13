#!/usr/bin/env python3
"""Print the SHA-256 of each PT_LOAD segment's file contents in a 64-bit little-endian ELF.

Usage: elf-load-digests.py ELF [--mask TEXT ...] [--mask-build-id BUILD_DIR]

A segment's file contents are the p_filesz bytes at p_offset: what a loader copies into
memory. Section headers, symbol tables and other unloaded bytes are not hashed, so two
builds whose loaded bytes agree print the same digests even when their symbol tables do not.

--mask TEXT replaces every occurrence of TEXT inside the segments with '#' bytes of the
same length before hashing. --mask-build-id masks the ARM64 kernel's BREENIX_BUILD_ID
stamp (kernel/build.rs stamps it from the wall clock on every build): it reads the value
from the newest `cargo:rustc-env=BREENIX_BUILD_ID=` line under BUILD_DIR/kernel-*/output.
A mask that matches nothing is an error, and each segment's line counts its masked
occurrences, so the output shows exactly what was hidden.
"""
import argparse
import hashlib
import re
import struct
import sys
from pathlib import Path

PT_LOAD = 1
BUILD_ID = re.compile(r"^cargo:rustc-env=BREENIX_BUILD_ID=([0-9a-f]+)$", re.M)


def build_id(build_dir):
    outputs = sorted(Path(build_dir).glob("kernel-*/output"), key=lambda p: p.stat().st_mtime)
    for output in reversed(outputs):
        match = BUILD_ID.search(output.read_text(errors="replace"))
        if match:
            return match.group(1)
    raise SystemExit(f"no BREENIX_BUILD_ID line under {build_dir}/kernel-*/output")


def segments(data):
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise SystemExit("not a 64-bit little-endian ELF")
    phoff, = struct.unpack_from("<Q", data, 0x20)
    phentsize, phnum = struct.unpack_from("<HH", data, 0x36)
    for index in range(phnum):
        p_type, p_flags, p_offset, p_vaddr, _, p_filesz, p_memsz, _ = struct.unpack_from(
            "<IIQQQQQQ", data, phoff + index * phentsize)
        if p_type == PT_LOAD:
            yield index, p_flags, p_offset, p_vaddr, p_filesz, p_memsz


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("elf")
    parser.add_argument("--mask", action="append", default=[])
    parser.add_argument("--mask-build-id", metavar="BUILD_DIR")
    args = parser.parse_args()
    masks = [m.encode() for m in args.mask]
    if args.mask_build_id:
        masks.append(build_id(args.mask_build_id).encode())
    data = Path(args.elf).read_bytes()
    found = dict.fromkeys(masks, 0)
    for index, flags, offset, vaddr, filesz, memsz in segments(data):
        body = data[offset:offset + filesz]
        hidden = 0
        for mask in masks:
            count = body.count(mask)
            found[mask] += count
            hidden += count
            body = body.replace(mask, b"#" * len(mask))
        perms = "".join(c if flags & bit else "-" for c, bit in (("r", 4), ("w", 2), ("x", 1)))
        print(f"phdr {index} {perms} vaddr {vaddr:#x} offset {offset:#x} filesz {filesz:#x} "
              f"memsz {memsz:#x} masked {hidden} sha256 {hashlib.sha256(body).hexdigest()}")
    missing = [m.decode() for m, count in found.items() if count == 0]
    if missing:
        print(f"mask matched no segment: {', '.join(missing)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
