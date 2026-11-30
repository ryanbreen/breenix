#!/usr/bin/env python3
"""Check the ARM64 hosted libc against K5 and inspect its allocator."""

import argparse
import json
from pathlib import Path
import re
import subprocess


def tool(tools, name, *args):
    return subprocess.check_output([tools / name, *args], text=True)


def exports(tools, path):
    elf, = json.loads(tool(tools, 'llvm-readobj', '--elf-output-style=JSON',
                           '--dyn-syms', path))
    summary = elf['FileSummary']
    if (summary['Format'], summary['LoadName']) != ('elf64-littleaarch64', 'libc.so'):
        raise ValueError(f'{path}: expected an AArch64 libc.so')
    # readobj includes the @VERSION or @@VERSION suffix in the symbol name.
    symbols = [entry['Symbol'] for entry in elf['DynamicSymbols']]
    result = {
        symbol['Name']['Name'] for symbol in symbols
        if symbol['Section']['Value'] != 0 and symbol['Binding']['Value'] in (1, 2)
        and (symbol['Other']['Value'] & 3) in (0, 3)
    }
    if not result:
        raise ValueError(f'{path}: no dynamic exports')
    return result


def check_allocator(tools, path):
    symbols = tool(tools, 'llvm-nm', '--format=posix', '--defined-only', path)
    functions = [
        name for line in symbols.splitlines()
        for name, kind, *_ in [line.split()]
        if kind in ('T', 't') and (
            name in ('malloc', 'calloc', 'realloc', 'free', 'posix_memalign', 'aligned_alloc')
            or name.startswith(('_ZN1c6stdlib11alloc_cache', '_ZN1c6stdlib6malloc'))
            or 'malloc_thread_id' in name
        )
    ]
    if 'malloc' not in functions or not any('alloc_cache' in name for name in functions):
        raise ValueError(f'{path}: missing malloc or allocation-cache text symbols')
    disassembly = tool(tools, 'llvm-objdump', '-d', '--no-show-raw-insn',
                       '--disassemble-symbols=' + ','.join(functions), path)
    for function in re.split(r'(?m)^\w+ <', disassembly)[1:]:
        name, instructions = function.split('>:', 1)
        # AArch64 getpid is syscall 172. Check the inlined selector and calls
        # to the exported wrapper or the libbreenix wrapper.
        selector = re.search(r'\bmov\s+[wx]8,\s*#(?:0xac|172)\b', instructions)
        syscall = re.search(r'\bsvc\s+#', instructions)
        wrapper = re.search(r'\b(?:b|bl)\s+[^\n]*<[^>]*getpid', instructions)
        if (selector and syscall) or wrapper:
            raise ValueError(f'{path}: {name} issues getpid in the allocator')
    if not re.search(r'(?m)^\w+ <malloc>:', disassembly):
        raise ValueError(f'{path}: could not disassemble malloc')


def check(tools, pinned, candidate):
    reference = exports(tools, pinned)
    missing = reference - exports(tools, candidate)
    if missing:
        raise ValueError(f'{candidate}: missing K5 libc exports: {", ".join(sorted(missing))}')
    check_allocator(tools, candidate)
    return len(reference)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tools', type=Path)
    parser.add_argument('pinned', type=Path)
    parser.add_argument('candidate', type=Path)
    args = parser.parse_args()
    try:
        count = check(args.tools, args.pinned, args.candidate)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'{error}\n')
    print(f'{args.candidate}: retains {count} K5 exports and allocator has no getpid')
