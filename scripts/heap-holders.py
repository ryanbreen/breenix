#!/usr/bin/env python3
"""Name who holds the kernel heap blocks that a suite left (docs/suites/README.md, "Memory record").

  heap-holders.py SERIAL-LOG KERNEL

The kernel's ELF is the one that the boot ran. Each line has the pages, the blocks, and the functions
that asked for them, the nearest first and without the allocator's own.
"""
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent / 'profile'))
from bprof_report import Elf, Symbolizer, find_symbolizer  # noqa: E402

ALLOCATOR = re.compile(r'(^|[ <:])(alloc::|core::|kernel::memory::(heap|kmem|large|heap_holders|checkpoint|frame_allocator)\b'
                       r'|__rust_|__rustc|_RNv.*___rust)')


def plain(name):
    """A symbol's name without its hash and its escapes."""
    name = re.sub(r'::h[0-9a-f]{16}\b.*', '', name)
    for escape, text in (('$LT$', '<'), ('$GT$', '>'), ('$RF$', '&'), ('$C$', ','), ('$u20$', ' '),
                         ('$u7b$', '{'), ('$u7d$', '}'), ('..', '::')):
        name = name.replace(escape, text)
    return name.lstrip('_')


def text_start(path):
    """`__kernel_text_start`, which is no function, from the ELF's symbols."""
    import struct
    data = Path(path).read_bytes()
    shoff, shentsize, shnum = struct.unpack_from('<Q', data, 40)[0], *struct.unpack_from('<HH', data, 58)
    sections = [struct.unpack_from('<IIQQQQIIQQ', data, shoff + index * shentsize) for index in range(shnum)]
    for section in (s for s in sections if s[1] == 2):
        strings = sections[section[6]]
        name = data.index(b'\0__kernel_text_start\0', strings[4]) + 1 - strings[4]
        for at in range(section[4], section[4] + section[5], 24):
            if struct.unpack_from('<I', data, at)[0] == name:
                return struct.unpack_from('<Q', data, at + 8)[0]
    raise SystemExit(f'{path} has no __kernel_text_start')


def main(log, kernel):
    base, symbols = text_start(kernel), Symbolizer(find_symbolizer())
    rows = re.findall(r'SUITE_MEMORY_DETAIL (\S+) new holder epoch=\d+ bytes=(\d+) blocks=(\d+) callers=(\S*)',
                      Path(log).read_text(errors='replace'))
    # The call is before the address that it returns to.
    calls = {caller: base + int(caller, 16) - 4 for row in rows for caller in row[3].split(',') if caller}
    symbols.resolve(kernel, calls.values())
    for suite, size, blocks, callers in sorted(rows, key=lambda row: (row[0], -int(row[1]))):
        names = [plain(symbols.name(kernel, calls[caller])) for caller in callers.split(',') if caller]
        print(f'{suite}: {int(size) / 4096:.1f} pages in {blocks}: '
              + ' < '.join(dict.fromkeys(name for name in names if not ALLOCATOR.search(name))))


if __name__ == '__main__':
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    main(*sys.argv[1:])
