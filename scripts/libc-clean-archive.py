#!/usr/bin/env python3
"""Remove compiler_builtins' libc math code, preserving compiler runtime helpers.

Run after EACH libc.a build, before any Rust or C link. Object members mix compiler
helpers and math, so deleting entire members would delete required ABI helpers.
Instead remove the math function/data sections and their symbols, then audit all
remaining symbols (including undefined references). Never read or translate their
implementation; this tool uses object metadata only.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import tempfile

MEMORY = {'memcpy', 'memmove', 'memset', 'memcmp', 'bcmp', 'strlen'}


def symbols(nm, path):
    result = subprocess.check_output([str(nm), '--format=posix', str(path)], text=True,
                                     stderr=subprocess.DEVNULL)
    return [(f[0], f[1]) for line in result.splitlines() if len(f := line.split()) >= 2]


def foreign(name):
    return 'libm_math' in name or 'compiler_builtins4math' in name or 'compiler_builtins..math..' in name


def clean(archive, tool_dir, shared_libc=None):
    # ELF gABI §5.4: weak hidden duplicates hide Breenix's strong definitions.
    # Keep the existing x86-64 hosted ABI, where bcmp is local to the DSO.
    shared_memory_exports = MEMORY - {'bcmp'} if shared_libc == 'x86_64' else MEMORY
    before = hashlib.sha256(archive.read_bytes()).digest()
    timestamps = archive.stat()
    record = archive.with_suffix('.a.cleaned.json')
    previous = json.loads(record.read_text()) if record.exists() else None
    nm, ar, objcopy = [tool_dir / name for name in ('llvm-nm', 'llvm-ar', 'llvm-objcopy')]
    # rustc's llvm-tools ship llvm-readobj without the llvm-readelf name; its GNU style is readelf.
    readelf = [str(tool_dir / 'llvm-readelf')] if (tool_dir / 'llvm-readelf').exists() else \
        [str(tool_dir / 'llvm-readobj'), '--elf-output-style=GNU']
    members = [member for member in subprocess.check_output([str(ar), 't', str(archive)], text=True).splitlines()
               if member.startswith('compiler_builtins')]
    with tempfile.TemporaryDirectory(prefix='breenix-libc-clean-') as tmp:
        directory = Path(tmp)
        if members:
            subprocess.run([str(ar), 'x', '--output', tmp, str(archive), *members], check=True)

        def strip(member):
            """Clean one member, and return how many symbols it lost and how many are now local."""
            obj = directory / member
            syms = symbols(nm, obj)
            names = {name for name, kind in syms if foreign(name) or (kind in 'Ww' and (
                (not name.startswith('_') and name not in MEMORY)
                or (shared_libc and name in shared_memory_exports)))}
            if not names:
                return 0, 0
            # Embedded bitcode (.llvmbc, .llvmcmd) is the member's whole module, math included.
            command = [str(objcopy), '--strip-debug', '--wildcard',
                       '--remove-section=*libm_math*', '--remove-section=*compiler_builtins4math*',
                       '--remove-section=*compiler_builtins..math..*',
                       '--remove-section=.llvmbc', '--remove-section=.llvmcmd']
            metadata = subprocess.check_output(readelf + ['-SW', '-sW', str(obj)], text=True)
            sections = dict(re.findall(r'^\s*\[\s*(\d+)\]\s+(\S+)', metadata, re.MULTILINE))
            # The hosted sysroot's builtin objects can carry FDEs for these
            # memory routines. Give their weak definitions local binding so
            # they cannot shadow libc's exports, while retaining their
            # sections and the relocations that describe their frames.
            keep = names & shared_memory_exports if shared_libc and '.eh_frame' in sections.values() else set()
            names -= keep
            command.extend('--localize-symbol=' + name for name in sorted(keep))
            for line in metadata.splitlines():
                fields = line.split()
                if len(fields) == 8 and fields[-1] in names and fields[-2] in sections:
                    command.append('--remove-section=' + sections[fields[-2]])
            subprocess.run(command + [str(obj)], check=True)
            # ELF may keep an unreferenced undefined symbol after its caller's
            # section is removed. Strip it; objcopy fails if a relocation still
            # uses it, so this cannot disguise a live dependency.
            dangling = [name for name, kind in symbols(nm, obj)
                        if kind == 'U' and (foreign(name) or
                            (shared_libc and name in names & shared_memory_exports))]
            if dangling:
                subprocess.run([str(objcopy)] + ['--strip-symbol=' + name for name in dangling] + [str(obj)], check=True)
            remaining = {name for name, kind in symbols(nm, obj) if kind != 'U' and (foreign(name) or name in names)}
            if remaining:
                raise SystemExit('libc-clean-archive: unresolved foreign math symbols: ' + ', '.join(sorted(remaining)))
            return len(names), len(keep)

        with ThreadPoolExecutor(4) as pool:
            counts = list(pool.map(strip, members))
        stripped = [str(directory / member) for member, count in zip(members, counts) if any(count)]
        if stripped:
            subprocess.run([str(ar), 'r', str(archive), *stripped], check=True)
        subprocess.run([str(ar), 's', str(archive)], check=True)
    removed, localized = (sum(column) for column in zip((0, 0), *counts))
    # Cargo can republish its original staticlib even on a fresh build. Remember
    # the *cleaned* bytes across invocations, not just the bytes before this call,
    # so republishing then cleaning identical libc preserves dependent link freshness.
    after = hashlib.sha256(archive.read_bytes()).digest()
    if previous and previous['sha256'] == after.hex():
        os.utime(archive, ns=(timestamps.st_atime_ns, previous['mtime_ns']))
    elif after == before:
        os.utime(archive, ns=(timestamps.st_atime_ns, timestamps.st_mtime_ns))
    temporary = record.with_suffix('.tmp')
    temporary.write_text(json.dumps({'sha256': after.hex(), 'mtime_ns': archive.stat().st_mtime_ns}) + '\n')
    temporary.replace(record)
    print(f'  libc-clean-archive: removed {removed} symbols, localized {localized} memory symbols')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--tool-dir', type=Path, required=True)
    parser.add_argument('--shared-libc', nargs='?', const='x86_64', choices=('x86_64', 'aarch64'),
                        help='remove weak hidden builtins shadowing libc.so exports')
    args = parser.parse_args()
    clean(args.archive.resolve(), args.tool_dir.resolve(), args.shared_libc)


if __name__ == '__main__':
    main()
