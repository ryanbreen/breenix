#!/usr/bin/env python3
"""Compare the X2 libc declarations with Breenix's headers for one hosted sysroot."""
import argparse
from pathlib import Path
import re
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
LIBC = ROOT / 'libs/libbreenix-libc/include'
NAMES = '''FIONREAD LOCK_SH LOCK_EX LOCK_NB LOCK_UN ST_RDONLY ST_NOSUID
POSIX_FADV_NORMAL POSIX_FADV_RANDOM POSIX_FADV_SEQUENTIAL POSIX_FADV_WILLNEED
POSIX_FADV_DONTNEED POSIX_FADV_NOREUSE GETENTROPY_MAX _SC_ARG_MAX
O_NDELAY O_CLOEXEC O_NONBLOCK PATH_MAX
SIGEV_SIGNAL SIGEV_NONE SIGEV_THREAD SIGEV_THREAD_ID SIG_BLOCK SIG_UNBLOCK SIG_SETMASK'''.split()
LAYOUTS = {
    'fsid_t': ['__val'],
    'stat': '''st_dev st_ino st_nlink st_mode st_uid st_gid st_rdev st_size st_blksize
               st_blocks st_atime st_atime_nsec st_mtime st_mtime_nsec
               st_ctime st_ctime_nsec'''.split(),
    'statfs': '''f_type f_bsize f_blocks f_bfree f_bavail f_files f_ffree f_fsid
                 f_namelen f_frsize f_flags f_spare'''.split(),
    'iovec': ['iov_base', 'iov_len'],
    'timespec': ['tv_sec', 'tv_nsec'],
    'sigval': ['sival_int', 'sival_ptr'],
    'sigevent': ['sigev_value', 'sigev_signo', 'sigev_notify', '__notify'],
    'sigevent_notify': ['thread', 'thread_id', '__storage'],
    'sigevent_thread': ['function', 'attributes'],
}
C_TYPES = {
    'fsid_t': 'fsid_t',
    'sigval': 'union sigval',
    'sigevent_notify': '__typeof__(((struct sigevent *)0)->__notify)',
    'sigevent_thread': '__typeof__(((struct sigevent *)0)->__notify.thread)',
}
C_STAT_NAMES = {f'st_{kind}time_nsec': f'st_{kind}tim.tv_nsec' for kind in 'amc'}
RUSAGE_FIELDS = '''ru_utime.tv_sec ru_utime.tv_usec ru_stime.tv_sec ru_stime.tv_usec
                   ru_maxrss ru_ixrss ru_idrss ru_isrss ru_minflt ru_majflt ru_nswap
                   ru_inblock ru_oublock ru_msgsnd ru_msgrcv ru_nsignals ru_nvcsw
                   ru_nivcsw'''.split()
SIGNATURES = {
    'dup3': ('int', 'int, int, int'),
    'faccessat': ('int', 'int, const char *, int, int'),
    'flock': ('int', 'int, int'),
    'fstatfs': ('int', 'int, struct statfs *'),
    'statfs': ('int', 'const char *, struct statfs *'),
    'getentropy': ('int', 'void *, size_t'),
    'ioctl': ('int', 'int, unsigned long, ...'),
    'mkfifoat': ('int', 'int, const char *, mode_t'),
    'mknodat': ('int', 'int, const char *, mode_t, dev_t'),
    'msync': ('int', 'void *, size_t, int'),
    'pipe2': ('int', 'int *, int'),
    'posix_fadvise': ('int', 'int, off_t, off_t, int'),
    'posix_fallocate': ('int', 'int, off_t, off_t'),
    'preadv': ('ssize_t', 'int, const struct iovec *, int, off_t'),
    'pthread_atfork': ('int', 'void (*)(void), void (*)(void), void (*)(void)'),
    'pwritev': ('ssize_t', 'int, const struct iovec *, int, off_t'),
    'seekdir': ('void', 'DIR *, long'),
    'sync': ('void', 'void'),
    'utimensat': ('int', 'int, const char *, const struct timespec *, int'),
}
RUST_TYPES = {
    'int': 'c_int', 'int *': '*mut libc::c_int', 'unsigned long': 'c_ulong', 'long': 'c_long',
    'const char *': '*const libc::c_char', 'void *': '*mut libc::c_void',
    'struct statfs *': '*mut libc::statfs', 'DIR *': '*mut libc::DIR',
    'const struct iovec *': '*const libc::iovec',
    'const struct timespec *': '*const libc::timespec',
    'void (*)(void)': 'Option<unsafe extern "C" fn()>',
}


def rust_type(name):
    mapped = RUST_TYPES.get(name, name)
    return mapped if mapped.startswith(('*', 'Option<')) else f'libc::{mapped}'


def check(arch, deps, rustc, clang):
    clines = ['#define _GNU_SOURCE 1']
    for header in ('stddef.h', 'limits.h', 'errno.h', 'fcntl.h', 'dirent.h', 'pthread.h',
                   'signal.h', 'unistd.h', 'sys/file.h',
                   'sys/ioctl.h', 'sys/mman.h', 'sys/resource.h', 'sys/stat.h', 'sys/statfs.h',
                   'sys/statvfs.h', 'sys/uio.h',
                   'sys/sysmacros.h'):
        clines.append(f'#include <{header}>')
    rlines = ['#![no_std]', '#![feature(rustc_private)]', 'extern crate libc;']
    for name, (result, args) in SIGNATURES.items():
        clines.append(f'_Static_assert(__builtin_types_compatible_p(__typeof__(&{name}), '
                      f'{result} (*)({args})), "{name}");')
        rust_args = ', '.join(arg if arg == '...' else rust_type(arg)
                              for arg in args.split(', ') if arg != 'void')
        rust_result = '' if result == 'void' else f' -> {rust_type(result)}'
        rlines.append(f'const _: unsafe extern "C" fn({rust_args}){rust_result} = libc::{name};')

    errno = (LIBC / 'errno.h').read_text()
    signal = (LIBC / 'signal.h').read_text()
    constants = NAMES + re.findall(r'(?m)^#define (E[A-Z0-9]+) [0-9]+$', errno)
    constants += re.findall(r'(?m)^#define (SIG[A-Z0-9]+) (?:[1-9]|[12][0-9]|3[01])$', signal)
    cvalues = list(dict.fromkeys(constants))
    rvalues = [f'libc::{name} as u64' for name in cvalues]
    for name, members in LAYOUTS.items():
        ctype = C_TYPES.get(name, f'struct {name}')
        rtype = f'libc::{name}'
        cvalues += [f'sizeof({ctype})', f'_Alignof({ctype})']
        rvalues += [f'core::mem::{operation}::<{rtype}>() as u64'
                    for operation in ('size_of', 'align_of')]
        cmembers = [C_STAT_NAMES.get(member, member) if name == 'stat' else member
                    for member in members]
        cvalues += [f'offsetof({ctype}, {member})' for member in cmembers]
        rvalues += [f'core::mem::offset_of!({rtype}, {member}) as u64' for member in members]
    # The kernel's getrusage wire record is an array of signed 64-bit words:
    # the two timevals first, then the fourteen remaining long fields.
    cvalues += ['sizeof(struct rusage)', '_Alignof(struct rusage)']
    rvalues += [f'core::mem::{operation}::<[i64; 18]>() as u64'
                for operation in ('size_of', 'align_of')]
    cvalues += [f'offsetof(struct rusage, {member})' for member in RUSAGE_FIELDS]
    rvalues += [f'({index} * core::mem::size_of::<i64>()) as u64'
                for index, _ in enumerate(RUSAGE_FIELDS)]
    for pair in ((0, 0), (0xfff, 0xfffff), (0x1042, 0x1abcd7)):
        for expr in ('makedev({}, {})', 'major(makedev({}, {}))', 'minor(makedev({}, {}))'):
            value = expr.format(*pair)
            cvalues.append(value)
            rvalues.append(re.sub(r'(major|minor|makedev)\(', r'libc::\1(', value) + ' as u64')
    clines.append('const unsigned long long ABI[] = {' + ', '.join(cvalues) + '};')
    rlines.append(f'#[no_mangle] pub static ABI: [u64; {len(rvalues)}] = [' +
                  ', '.join(rvalues) + '];')

    def compile_ir(command, file, lines):
        file.write_text('\n'.join(lines) + '\n')
        # Keep rustup in the checkout so the compile uses the hosted rlibs' toolchain.
        ir = subprocess.check_output([*command, str(file), '-o', '-'], cwd=ROOT,
                                     text=True, timeout=15)
        return next(line for line in ir.splitlines() if line.startswith('@ABI = '))

    with tempfile.TemporaryDirectory(prefix='breenix-x2-libc-abi-') as temp:
        work = Path(temp)
        rust = compile_ir([rustc, '--target', ROOT / f'{arch}-breenix-hosted.json', '--edition=2021',
                           '--crate-type=lib', '--emit=llvm-ir', '-Dwarnings', '-L', f'all={deps}',
                           '--extern', 'libc'], work / 'abi.rs', rlines)
        c = compile_ir([clang, f'--target={arch}-unknown-none', '-std=c17', '-Werror', '-nostdinc',
                        '-isystem', LIBC, '-isystem', ROOT / 'toolchain/include', '-S', '-emit-llvm'],
                       work / 'abi.c', clines)
        expected = [int(item) for item in re.findall(r'i64 (\d+)', c)]
        assert len(expected) == len(cvalues), c
        # rustc lowers this named byte array to an LLVM c-string, clang to i64s.
        encoded = re.search(r'c"([^"]*)"', rust)[1]
        def byte(token):
            if len(token) == 3:
                return int(token[1:], 16)
            return ord(token[-1])

        tokens = re.findall(r'\\[0-9A-Fa-f]{2}|\\\\|[^\\]', encoded)
        assert ''.join(tokens) == encoded, rust
        raw = bytes(map(byte, tokens))
        actual = [int.from_bytes(raw[i:i + 8], 'little') for i in range(0, len(raw), 8)]
        assert len(actual) == len(expected), rust
        for name, got, want in zip(cvalues, actual, expected):
            assert got == want, f'{arch}: {name}: Rust={got}, C={want}'
    print(f'X2 libc ABI ({arch}): PASS')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('arch', choices=('x86_64', 'aarch64'))
    parser.add_argument('deps', type=Path, help='hosted std release/deps with its libc rlib')
    parser.add_argument('--rustc', default='rustc')
    parser.add_argument('--clang', default='clang')
    args = parser.parse_args()
    check(args.arch, args.deps.resolve(), args.rustc, args.clang)
