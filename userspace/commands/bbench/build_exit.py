#!/usr/bin/env python3
"""Write the freestanding bbench-exit ELF without a compiler or runtime."""

import argparse
from pathlib import Path
import struct


def image(arch):
    if arch == "aarch64":
        machine = 183
        code = struct.pack("<III", 0xd2800000, 0xd2800ba8, 0xd4000001)
        # mov x0, #0; mov x8, #93 (exit); svc #0
    else:
        machine = 62  # x86-64
        code = bytes.fromhex("31 ff b8 3c 00 00 00 0f 05")
        # xor edi, edi; mov eax, 60 (exit); syscall
    header_size, phdr_size = 64, 56
    code_offset = header_size + phdr_size
    base = 0x40000000
    size = code_offset + len(code)
    # ELF64, little endian, System V, ET_EXEC. One read/execute PT_LOAD
    # maps the headers and the entry point. There is no interpreter or TLS.
    ident = b"\x7fELF\x02\x01\x01".ljust(16, b"\0")
    header = struct.pack("<16sHHIQQQIHHHHHH", ident, 2, machine, 1, base + code_offset,
                         header_size, 0, 0, header_size, phdr_size, 1, 0, 0, 0)
    load = struct.pack("<IIQQQQQQ", 1, 5, 0, base, base, size, size, 0x1000)
    return header + load + code


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=("aarch64", "x86_64"))
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.write_bytes(image(args.arch))
    args.output.chmod(0o755)
