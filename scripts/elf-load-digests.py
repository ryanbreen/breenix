#!/usr/bin/env python3
"""Print the SHA-256 of each PT_LOAD segment's file contents in a 64-bit little-endian ELF.

Usage: elf-load-digests.py ELF [--mask-build-id BUILD_DIR] [--mask-section-table OTHER_ELF]

A segment's file contents are the p_filesz bytes at p_offset: what a loader copies into
memory. Section headers, symbol tables and other unloaded bytes are not hashed, so two
builds whose loaded bytes agree print the same digests even when their symbol tables do not.

--mask-build-id masks the ARM64 kernel's BREENIX_BUILD_ID stamp (kernel/build.rs stamps
it from the wall clock on every build): it reads the value from the newest
`cargo:rustc-env=BREENIX_BUILD_ID=` line under BUILD_DIR/kernel-*/output and replaces it
with '#' bytes of the same length before hashing. The kernel carries the stamp once, so
the stamp must occur exactly once in the loaded segments; zero or several occurrences are
an error, because masking a second copy would hide a difference the stamp does not
explain. Each segment's line counts its masked occurrences.

--mask-section-table masks the ELF header's e_shoff, e_shnum and e_shstrndx where a
segment maps them (the x86-64 kernel's first segment maps the header). e_shoff moves with
the length of the unloaded .strtab, but the x86-64 bootloader reads these three fields to
find the .bootloader-config section. So the mask holds only when the section the loader
resolves through them is the same in ELF and OTHER_ELF (ruling DEV-380): e_shnum and
e_shstrndx are equal, each file has exactly one section header named .bootloader-config
and it is not SHT_NULL (so no by-name lookup can resolve a different entry), and that
section has the same bytes, sh_size, sh_flags and sh_offset in both. Otherwise the script
fails and prints no digests.
"""
import argparse
import hashlib
import re
import struct
import sys
from pathlib import Path

PT_LOAD = 1
SHT_NULL = 0
SHT_NOBITS = 8
CONFIG_SECTION = b".bootloader-config"
BUILD_ID = re.compile(r"^cargo:rustc-env=BREENIX_BUILD_ID=([0-9a-f]+)$", re.M)
# (name, file offset, width) of the ELF64 header fields that describe the section table.
SECTION_TABLE_FIELDS = (("e_shoff", 0x28, 8), ("e_shnum", 0x3c, 2), ("e_shstrndx", 0x3e, 2))


class Mismatch(Exception):
    pass


def build_id(build_dir):
    outputs = sorted(Path(build_dir).glob("kernel-*/output"), key=lambda p: p.stat().st_mtime)
    for output in reversed(outputs):
        match = BUILD_ID.search(output.read_text(errors="replace"))
        if match:
            return match.group(1)
    raise SystemExit(f"no BREENIX_BUILD_ID line under {build_dir}/kernel-*/output")


def check_elf(data, path):
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise SystemExit(f"{path}: not a 64-bit little-endian ELF")


def segments(data):
    phoff, = struct.unpack_from("<Q", data, 0x20)
    phentsize, phnum = struct.unpack_from("<HH", data, 0x36)
    for index in range(phnum):
        p_type, p_flags, p_offset, p_vaddr, _, p_filesz, p_memsz, _ = struct.unpack_from(
            "<IIQQQQQQ", data, phoff + index * phentsize)
        if p_type == PT_LOAD:
            yield index, p_flags, p_offset, p_vaddr, p_filesz, p_memsz


def config_section(data, path):
    """(e_shnum, e_shstrndx, sh_flags, sh_offset, sh_size, bytes) of the one .bootloader-config."""
    shoff, = struct.unpack_from("<Q", data, 0x28)
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x3a)
    if shnum == 0 or shstrndx >= shnum or shoff + shentsize * shnum > len(data):
        raise Mismatch(f"{path}: no usable section header table "
                       f"(e_shoff {shoff:#x}, e_shnum {shnum}, e_shstrndx {shstrndx})")

    def header(index):
        return struct.unpack_from("<IIQQQQ", data, shoff + index * shentsize)

    _, _, _, _, names_offset, names_size = header(shstrndx)
    names = data[names_offset:names_offset + names_size]
    headers = [header(index) for index in range(shnum)]
    matches = [h for h in headers if names[h[0]:names.find(b"\0", h[0])] == CONFIG_SECTION]
    if len(matches) != 1 or matches[0][1] == SHT_NULL:
        raise Mismatch(f"{path}: {len(matches)} sections named {CONFIG_SECTION.decode()}"
                       f"{' (SHT_NULL)' if len(matches) == 1 else ''}; "
                       "the mask needs exactly one live one, so no lookup can pick another")
    _, sh_type, flags, _, offset, size = matches[0]
    body = b"" if sh_type == SHT_NOBITS else data[offset:offset + size]
    return shnum, shstrndx, flags, offset, size, body


def compare_section_tables(data, path, other, other_path):
    """Raise Mismatch unless both files resolve the same .bootloader-config (DEV-380 (b))."""
    mine = config_section(data, path)
    theirs = config_section(other, other_path)
    fields = ("e_shnum", "e_shstrndx", ".bootloader-config sh_flags",
              ".bootloader-config sh_offset", ".bootloader-config sh_size",
              ".bootloader-config bytes")
    for field, value, other_value in zip(fields, mine, theirs):
        if value != other_value:
            shown = (f"{len(value)} bytes, sha256 {hashlib.sha256(value).hexdigest()[:16]} vs "
                     f"{len(other_value)} bytes, sha256 {hashlib.sha256(other_value).hexdigest()[:16]}"
                     if isinstance(value, bytes) else f"{value:#x} vs {other_value:#x}")
            verb = "differ" if field.endswith(("bytes", "flags")) else "differs"
            raise Mismatch(f"{field} {verb}: {path} {shown} {other_path}")


def section_table_ranges(offset, filesz):
    """Absolute file ranges of the section-table fields that fall in [offset, offset+filesz)."""
    for _, start, width in SECTION_TABLE_FIELDS:
        low, high = max(start, offset), min(start + width, offset + filesz)
        if low < high:
            yield low - offset, high - offset


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("elf")
    parser.add_argument("--mask-build-id", metavar="BUILD_DIR")
    parser.add_argument("--mask-section-table", metavar="OTHER_ELF")
    args = parser.parse_args()
    stamp = build_id(args.mask_build_id).encode() if args.mask_build_id else None
    data = Path(args.elf).read_bytes()
    check_elf(data, args.elf)
    if args.mask_section_table:
        other = Path(args.mask_section_table).read_bytes()
        check_elf(other, args.mask_section_table)
        try:
            compare_section_tables(data, args.elf, other, args.mask_section_table)
        except Mismatch as error:
            print(f"{error}; --mask-section-table masks e_shoff only when the loader "
                  "resolves the same .bootloader-config in both files", file=sys.stderr)
            return 1
    lines = []
    found = 0
    for index, flags, offset, vaddr, filesz, memsz in segments(data):
        body = bytearray(data[offset:offset + filesz])
        header_bytes = 0
        if args.mask_section_table:
            for low, high in section_table_ranges(offset, filesz):
                body[low:high] = b"#" * (high - low)
                header_bytes += high - low
        body = bytes(body)
        hidden = body.count(stamp) if stamp else 0
        if hidden:
            body = body.replace(stamp, b"#" * len(stamp))
        found += hidden
        perms = "".join(c if flags & bit else "-" for c, bit in (("r", 4), ("w", 2), ("x", 1)))
        table = f" section table masked {header_bytes}" if args.mask_section_table else ""
        lines.append(f"phdr {index} {perms} vaddr {vaddr:#x} offset {offset:#x} filesz {filesz:#x} "
                     f"memsz {memsz:#x} masked {hidden}{table} "
                     f"sha256 {hashlib.sha256(body).hexdigest()}")
    if stamp and found != 1:
        print(f"build ID {stamp.decode()} occurs {found} times in the loaded segments; "
              "--mask-build-id masks exactly 1", file=sys.stderr)
        return 1
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
