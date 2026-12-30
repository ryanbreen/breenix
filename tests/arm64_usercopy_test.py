"""Run the ARM64 user-copy assembly natively on an Apple Silicon host.

The copy routines are lifted from kernel/src/syscall/userptr.rs and linked with
the file's own fault-fixup and wrapper code. Every unprivileged user access is
preceded by a probe that counts it and, when the fixture names a first bad
address, raises a trap that the harness turns into the kernel's fault path
(`uaccess_fixup`). Guard pages exercise the same path with real faults.

The FEAT_MOPS copies run on QEMU's `-cpu max` user-mode emulator inside an
arm64 Linux container, because this host's CPU does not report FEAT_MOPS.
"""

from pathlib import Path
import platform
import re
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "kernel/src/syscall/userptr.rs"
LAYOUT = ROOT / "kernel/src/memory/layout.rs"
ARM_CONSTANTS = ROOT / "kernel/src/arch_impl/aarch64/constants.rs"
STACK_GROWTH = ROOT / "kernel/src/memory/stack_growth.rs"
USER_ACCESS = re.compile(
    r"^(\s*)(ldtrb|ldtr|sttrb|sttr)\s+([wx])(\d+),\s*\[(x\d+)(?:,\s*#(\d+))?\]\s*$")
GLOBAL_LABEL = re.compile(r"^breenix_uaccess_\w+:\s*$")
# Instructions per 4 KiB copy at an unaligned user and kernel pointer. The word
# loop this bound replaces spends about six instructions per eight bytes.
COST_BOUND = 1536
# Instructions per 100-byte copy at the same pointers (a stat buffer or a TCP
# segment's tail). The word loop spends about 125; a byte-at-a-time head that
# aligns the user pointer before one block spends about 145.
SMALL_COST_BOUND = 96

HOST = r"""
#include <assert.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#ifdef __APPLE__
#include <libproc.h>
#include <sys/resource.h>
#else
#include <ucontext.h>
#endif

enum { WORD = 8, PAGE = 4096, MSS = 1460, GUARD = 32, FILL = 0xa5 };
// Probes add to the counts; an access that reaches first_bad traps.
struct counts { size_t words, bytes, crossing_words; uintptr_t first_bad; };
struct counts host_counts;
// When set, the first trap moves first_bad here: another thread's mprotect
// that revokes the buffer between a fault and the copy's retry of it.
uintptr_t revoke_to;
typedef size_t copy_fn(void *, const void *, size_t);
extern copy_fn breenix_uaccess_read, breenix_uaccess_write;
#ifdef HAVE_MOPS
extern copy_fn breenix_uaccess_read_mops, breenix_uaccess_write_mops;
extern copy_fn breenix_uaccess_read_mops_resume, breenix_uaccess_write_mops_resume;
#endif
extern uintptr_t host_fixup(uintptr_t pc, uintptr_t address);
#ifdef HAVE_WRAPPERS
extern uint64_t host_read_user_bytes(void *dst, uint64_t src, size_t len);
extern size_t host_write_user_prefix(uint64_t dst, const void *src, size_t len);
#endif

static void fault(int signal, siginfo_t *info, void *context) {
    ucontext_t *uc = context;
#ifdef __APPLE__
    uint64_t *pc = &uc->uc_mcontext->__ss.__pc;
#else
    uint64_t *pc = (uint64_t *)&uc->uc_mcontext.pc;
#endif
    uintptr_t at = *pc, address = (uintptr_t)info->si_addr;
    if (signal == SIGTRAP) {
        // The probe's BRK sits immediately before the real user instruction.
        at += 4;
        address = host_counts.first_bad;
    }
    uintptr_t resume = host_fixup(at, address);
    if (!resume)
        _exit(100 + signal);
    if (signal == SIGTRAP && revoke_to) {
        host_counts.first_bad = revoke_to;
        revoke_to = 0;
    }
    *pc = resume;
}

static unsigned char pattern(size_t i) { return (unsigned char)(1 + i % 251); }

static void fail(const char *what, const char *name, size_t len, uintptr_t user,
                 uintptr_t kernel, size_t expected, size_t got) {
    fprintf(stderr, "%s: %s len=%zu user%%16=%zu kernel%%16=%zu: expected %zu, got %zu\n",
            name, what, len, (size_t)(user % 16), (size_t)(kernel % 16), expected, got);
    exit(1);
}

// One copy of len bytes in which the first `copied` succeed. The source is
// filled with the pattern; the destination with FILL, and GUARD bytes either
// side of it too when the fixture can reach them (all but a user buffer that
// ends at an inaccessible page). After the copy the destination holds the
// source's first `copied` bytes and FILL everywhere else.
static void copy_case(const char *name, copy_fn *run, bool write, unsigned char *user,
                      unsigned char *kernel, size_t len, size_t copied, size_t user_room) {
    unsigned char *dst = write ? user : kernel, *src = write ? kernel : user;
    size_t dst_room = write ? user_room : len;
    size_t src_room = write ? len : user_room;
    bool guarded = dst_room == len;
    for (size_t i = 0; i < src_room; ++i)
        src[i] = pattern(i + len);
    if (guarded)
        memset(dst - GUARD, FILL, len + 2 * GUARD);
    else
        memset(dst, FILL, dst_room);
    size_t left = run(dst, src, len);
    host_counts.first_bad = 0;
    if (left != len - copied)
        fail("bytes not copied", name, len, (uintptr_t)user, (uintptr_t)kernel, len - copied, left);
    for (size_t i = 0; i < copied; ++i)
        if (dst[i] != src[i])
            fail("copied byte", name, len, (uintptr_t)user, (uintptr_t)kernel, i, ~(size_t)0);
    for (size_t i = copied; i < dst_room; ++i)
        if (dst[i] != FILL)
            fail("byte past the copy written", name, len, (uintptr_t)user, (uintptr_t)kernel, i, i);
    if (guarded)
        for (size_t i = 0; i < GUARD; ++i)
            if (dst[-1 - (long)i] != FILL || dst[len + i] != FILL)
                fail("guard byte written", name, len, (uintptr_t)user, (uintptr_t)kernel, i, i);
}

static unsigned char *map_pages(size_t pages, size_t inaccessible_from) {
    size_t host_page = (size_t)sysconf(_SC_PAGESIZE);
    assert(host_page % PAGE == 0);
    unsigned char *map = mmap(NULL, host_page * pages, PROT_READ | PROT_WRITE,
                              MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(map != MAP_FAILED);
    if (inaccessible_from < pages)
        assert(mprotect(map + host_page * inaccessible_from,
                        host_page * (pages - inaccessible_from), PROT_NONE) == 0);
    return map;
}

static _Alignas(PAGE) unsigned char kernel_buf[3 * PAGE];

// (1) Every length 0..130 at every user and kernel alignment 0..15, within a
// page and across a 4 KiB boundary, is byte-exact and writes nothing else.
static void check_exact(const char *name, copy_fn *read, copy_fn *write) {
    unsigned char *map = map_pages(3, 3);
    unsigned char *places[2] = {map + 64, map + PAGE - 72};
    size_t cases = 0;
    for (int w = 0; w <= 1; ++w)
        for (int place = 0; place < 2; ++place)
            for (size_t len = 0; len <= 130; ++len)
                for (size_t ua = 0; ua < 16; ++ua)
                    for (size_t ka = 0; ka < 16; ++ka, ++cases) {
                        unsigned char *user = places[place] + ua;
                        unsigned char *kernel = kernel_buf + 64 + ka;
                        copy_case(name, w ? write : read, w, user, kernel, len, len, len);
                    }
    assert(host_counts.crossing_words == 0);
    printf("%s: %zu exact copies\n", name, cases);
}

// (2) A fault at a chosen offset returns exactly the bytes not copied, with the
// bytes before it copied and nothing after it written.
static void check_injected_faults(void) {
    static const size_t lens[] = {64, 65, 71, 127, 128, 130, 200};
    static const size_t kas[] = {0, 1, 5, 8, 13};
    unsigned char *map = map_pages(2, 2);
    size_t cases = 0;
    for (int w = 0; w <= 1; ++w)
        for (size_t l = 0; l < sizeof lens / sizeof *lens; ++l)
            for (size_t ua = 0; ua < 16; ++ua)
                for (size_t k = 0; k < sizeof kas / sizeof *kas; ++k)
                    for (size_t off = 0; off < lens[l]; ++off, ++cases) {
                        unsigned char *user = map + 64 + ua;
                        unsigned char *kernel = kernel_buf + 64 + kas[k];
                        host_counts.first_bad = (uintptr_t)user + off;
                        copy_case("injected", w ? breenix_uaccess_write : breenix_uaccess_read,
                                  w, user, kernel, lens[l], off, lens[l]);
                    }
    printf("injected faults: %zu exact remainders\n", cases);
}

// (2) A fault after which the whole user buffer turns inaccessible before the
// copy retries any of it still returns exactly the bytes not copied: the
// destination holds the source for exactly the bytes reported copied, none
// past the first fault, and nothing after them is written. The destination
// starts zeroed, which the source pattern (1..251) never holds.
static void check_revoked_faults(void) {
    static const size_t lens[] = {64, 65, 71, 127, 128, 130, 200};
    static const size_t kas[] = {0, 1, 5};
    unsigned char *map = map_pages(2, 2);
    // Within a page, and from just before a 4 KiB boundary across it.
    unsigned char *places[2] = {map + 64, map + PAGE - 72};
    size_t cases = 0;
    for (int w = 0; w <= 1; ++w)
        for (int place = 0; place < 2; ++place)
            for (size_t l = 0; l < sizeof lens / sizeof *lens; ++l)
                for (size_t ua = 0; ua < 16; ++ua)
                    for (size_t k = 0; k < sizeof kas / sizeof *kas; ++k)
                        for (size_t off = 0; off < lens[l]; ++off, ++cases) {
                            size_t len = lens[l];
                            unsigned char *user = places[place] + ua;
                            unsigned char *kernel = kernel_buf + 64 + kas[k];
                            unsigned char *dst = w ? user : kernel, *src = w ? kernel : user;
                            for (size_t i = 0; i < len; ++i)
                                src[i] = pattern(i + len);
                            memset(dst - GUARD, 0, len + 2 * GUARD);
                            host_counts.first_bad = (uintptr_t)user + off;
                            revoke_to = (uintptr_t)user;
                            size_t left = (w ? breenix_uaccess_write : breenix_uaccess_read)(dst, src, len);
                            host_counts.first_bad = 0;
                            revoke_to = 0;
                            if (left > len || len - left > off)
                                fail("bytes not copied (past the fault)", "revoked", len,
                                     (uintptr_t)user, (uintptr_t)kernel, len - off, left);
                            size_t copied = len - left;
                            for (size_t i = 0; i < copied; ++i)
                                if (dst[i] != src[i])
                                    fail("copied byte", "revoked", len, (uintptr_t)user,
                                         (uintptr_t)kernel, i, ~(size_t)0);
                            for (size_t i = copied; i < len; ++i)
                                if (dst[i] != 0)
                                    fail("byte past the reported count written", "revoked", len,
                                         (uintptr_t)user, (uintptr_t)kernel, copied, i);
                            for (size_t i = 0; i < GUARD; ++i)
                                if (dst[-1 - (long)i] != 0 || dst[len + i] != 0)
                                    fail("guard byte written", "revoked", len, (uintptr_t)user,
                                         (uintptr_t)kernel, i, i);
                        }
    printf("revoked after a fault: %zu exact remainders\n", cases);
}

// (2) The same with a real inaccessible page after the user buffer.
static void check_guard_faults(const char *name, copy_fn *read, copy_fn *write) {
    size_t host_page = (size_t)sysconf(_SC_PAGESIZE);
    unsigned char *map = map_pages(2, 1);
    unsigned char *end = map + host_page;
    size_t cases = 0;
    for (int w = 0; w <= 1; ++w)
        for (size_t prefix = 0; prefix <= 200; ++prefix)
            for (size_t ka = 0; ka < 16; ka += 5, ++cases) {
                size_t len = prefix + 64 + prefix % 7;
                copy_case(name, w ? write : read, w, end - prefix, kernel_buf + 64 + ka,
                          len, prefix, prefix);
            }
    printf("%s: %zu guard-page faults\n", name, cases);
}

static void check_words(void) {
    _Alignas(PAGE) static unsigned char user[2 * PAGE];
    for (int w = 0; w <= 1; ++w)
        for (int crosses = 0; crosses <= 1; ++crosses) {
            unsigned char *u = user + (crosses ? PAGE - 510 : 66);
            unsigned char *k = kernel_buf + 65;
            struct counts before = host_counts;
            copy_case("words", w ? breenix_uaccess_write : breenix_uaccess_read, w, u, k,
                      MSS, MSS, MSS);
            size_t words = host_counts.words - before.words;
            size_t bytes = host_counts.bytes - before.bytes;
            printf("%s %d-byte copy (%s): %zu words, %zu bytes\n", w ? "write" : "read", MSS,
                   crosses ? "across a page" : "within a page", words, bytes);
            // One word (8 bytes, of which the first 6 are new) aligns the
            // user pointer; 176 block words; the last 46 bytes are one
            // 8-word block ending at the copy's end. No byte accesses, and
            // no word is split at the page edge.
            assert(words == 185 && bytes == 0);
        }
    assert(host_counts.crossing_words == 0);
}

#ifdef HAVE_MOPS
// A copy that resumes from FEAT_MOPS registers in either algorithm's form
// (a fault, or a move to a CPU using the other algorithm) finishes exactly.
static void check_resume(bool probed) {
    enum { N = 200 };
    static const size_t done[] = {0, 1, 63, 64, 100, 199};
    unsigned char *map = map_pages(1, 1);
    size_t cases = 0;
    for (int w = 0; w <= 1; ++w)
        for (int option_a = 0; option_a <= 1; ++option_a)
            for (size_t d = 0; d < sizeof done / sizeof *done; ++d)
                for (int faulting = 0; faulting <= probed; ++faulting, ++cases) {
                    unsigned char *user = map + 64 + 3, *kernel = kernel_buf + 64 + 5;
                    unsigned char *dst = w ? user : kernel, *src = w ? kernel : user;
                    for (size_t i = 0; i < N; ++i)
                        src[i] = pattern(i + d);
                    memset(dst, FILL, N);
                    size_t k = done[d];
                    memcpy(dst, src, k);
                    size_t bad = faulting && k < 150 ? 150 : N;
                    host_counts.first_bad = bad < N ? (uintptr_t)user + bad : 0;
                    copy_fn *resume = w ? breenix_uaccess_write_mops_resume
                                        : breenix_uaccess_read_mops_resume;
                    size_t left = option_a
                        ? resume(dst + N, src + N, (size_t)0 - (N - k))
                        : resume(dst + k, src + k, N - k);
                    host_counts.first_bad = 0;
                    if (left != N - bad)
                        fail("resumed remainder", option_a ? "option A" : "option B", N,
                             (uintptr_t)user, (uintptr_t)kernel, N - bad, left);
                    assert(!memcmp(dst, src, bad));
                    for (size_t i = bad; i < N; ++i)
                        assert(dst[i] == FILL);
                }
    printf("MOPS resume: %zu exact resumptions\n", cases);
}
#endif

#ifdef __APPLE__
static uint64_t instructions(void) {
    struct rusage_info_v4 info;
    assert(proc_pid_rusage(getpid(), RUSAGE_INFO_V4, (rusage_info_t *)&info) == 0);
    return info.ri_instructions;
}

// (4) Instructions retired per 4 KiB copy, user and kernel pointers unaligned.
static void check_cost(size_t len, long bound) {
    enum { RUNS = 4000 };
    unsigned char *map = map_pages(3, 3);
    for (int w = 0; w <= 1; ++w) {
        copy_fn *run = w ? breenix_uaccess_write : breenix_uaccess_read;
        unsigned char *user = map + 3, *kernel = kernel_buf + 5;
        unsigned char *dst = w ? user : kernel, *src = w ? kernel : user;
        uint64_t best = UINT64_MAX;
        for (int round = 0; round < 5; ++round) {
            uint64_t start = instructions();
            for (int i = 0; i < RUNS; ++i) {
                assert(run(dst, src, len) == 0);
                __asm__ volatile("" ::: "memory");
            }
            uint64_t spent = (instructions() - start) / RUNS;
            best = spent < best ? spent : best;
        }
        printf("%s: %llu instructions per %zu-byte copy (bound %ld)\n", w ? "write" : "read",
               (unsigned long long)best, len, bound);
        fflush(stdout);
        assert((long)best <= bound);
    }
}
#endif

#ifdef HAVE_WRAPPERS
// (3) A range the user address check refuses is never accessed: no probe
// runs, and neither the kernel buffer nor a mapped page beside the refused
// range changes.
static void check_range(void) {
    static unsigned char secret[256], victim[256], src[256], dst[256];
    memset(secret, 0x5a, sizeof secret);
    memset(victim, 0x3c, sizeof victim);
    for (size_t i = 0; i < sizeof src; ++i)
        src[i] = pattern(i);
    const uint64_t mmap_end = 0x7FFFFA000000ull, user_base = 0x700000000000ull;
    unsigned char *edge = mmap((void *)(mmap_end - 0x8000), 0x8000, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANON | MAP_FIXED, -1, 0);
    unsigned char *mapped = mmap((void *)user_base, 0x8000, PROT_READ | PROT_WRITE,
                                 MAP_PRIVATE | MAP_ANON | MAP_FIXED, -1, 0);
    assert(edge != MAP_FAILED && mapped != MAP_FAILED);
    memset(edge, FILL, 0x8000);
    struct counts before = host_counts;

    memset(dst, FILL, sizeof dst);
    assert(host_read_user_bytes(dst, (uint64_t)secret, sizeof secret) == 14);
    assert(host_write_user_prefix((uint64_t)victim, src, sizeof src) == 0);
    assert(host_read_user_bytes(dst, mmap_end - 32, 64) == 14);
    assert(host_write_user_prefix(mmap_end - 32, src, 64) == 0);
    for (size_t i = 0; i < sizeof dst; ++i)
        assert(dst[i] == FILL && victim[i] == 0x3c);
    for (size_t i = 0; i < 0x8000; ++i)
        assert(edge[i] == FILL);
    assert(host_counts.words == before.words && host_counts.bytes == before.bytes);

    // The same calls on a legitimate user range do copy.
    assert(host_write_user_prefix(user_base + 3, src, sizeof src) == sizeof src);
    assert(host_read_user_bytes(dst, user_base + 3, sizeof dst) == 0);
    assert(!memcmp(dst, src, sizeof src) && !memcmp(mapped + 3, src, sizeof src));
    assert(host_counts.words > before.words);
    puts("refused ranges: no access, kernel and edge bytes unchanged");
}
#endif

int main(int argc, char **argv) {
    assert(argc == 2);
    struct sigaction action = { .sa_sigaction = fault, .sa_flags = SA_SIGINFO };
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGSEGV, &action, NULL) == 0);
    assert(sigaction(SIGBUS, &action, NULL) == 0);
    assert(sigaction(SIGTRAP, &action, NULL) == 0);
    const char *mode = argv[1];
    if (!strcmp(mode, "exact"))
        check_exact("word path", breenix_uaccess_read, breenix_uaccess_write);
    else if (!strcmp(mode, "faults")) {
        check_injected_faults();
        check_guard_faults("word path", breenix_uaccess_read, breenix_uaccess_write);
    } else if (!strcmp(mode, "revoked"))
        check_revoked_faults();
    else if (!strcmp(mode, "words"))
        check_words();
#ifdef HAVE_MOPS
    else if (!strcmp(mode, "resume"))
        check_resume(true);
    else if (!strcmp(mode, "mops")) {
        check_exact("FEAT_MOPS", breenix_uaccess_read_mops, breenix_uaccess_write_mops);
        check_guard_faults("FEAT_MOPS", breenix_uaccess_read_mops, breenix_uaccess_write_mops);
        check_resume(false);
    }
#endif
#ifdef __APPLE__
    else if (!strcmp(mode, "cost"))
        check_cost(PAGE, COST_BOUND);
    else if (!strcmp(mode, "small-cost"))
        check_cost(100, SMALL_COST_BOUND);
#endif
#ifdef HAVE_WRAPPERS
    else if (!strcmp(mode, "range"))
        check_range();
#endif
    else {
        fprintf(stderr, "mode %s is not built: this source has no such path\n", mode);
        return 2;
    }
    return 0;
}
"""


def copy_assembly(source):
    assembly = source.split('#[cfg(target_arch = "aarch64")]\ncore::arch::global_asm!(', 1)[1]
    assembly = assembly.split('r#"', 1)[1].split('"#', 1)[0]
    return re.sub(r"\s*\.(?:pushsection|popsection)[^\n]*", "", assembly)


def probe(indent, base, offset, width, counts_page, counts_off):
    slot = 0 if width == 8 else 8
    lines = [
        "mrs x13, nzcv",
        f"adrp x14, {counts_page}",
        f"add x14, x14, {counts_off}",
        f"ldr x11, [x14, #{slot}]",
        "add x11, x11, #1",
        f"str x11, [x14, #{slot}]",
    ]
    if width == 8:
        lines += [
            f"add x12, {base}, #{offset}",
            "and x12, x12, #0xfff",
            "cmp x12, #4088",
            "cset x12, hi",
            "ldr x11, [x14, #16]",
            "add x11, x11, x12",
            "str x11, [x14, #16]",
        ]
    lines += [
        "ldr x15, [x14, #24]",
        "cbz x15, 72f",
        f"add x12, {base}, #{offset + width - 1}",
        "cmp x12, x15",
        "b.hs 71f",
        "72:",
        "msr nzcv, x13",
        "b 73f",
        "71:",
        "msr nzcv, x13",
        "brk #0",
        "73:",
    ]
    return [indent + line if not line.endswith(":") else line for line in lines]


def host_assembly(source, darwin, probes):
    """The copy routines with a probe before every user access in them.

    Probes use only x11-x15, which the routines leave alone. A global label on
    a user access moves past its probe so that it still names the access.
    """
    assembly = copy_assembly(source)
    if darwin:
        counts_page, counts_off = "_host_counts@PAGE", "_host_counts@PAGEOFF"
    else:
        counts_page, counts_off = "host_counts", ":lo12:host_counts"
    out, labels, in_copies = [], [], False
    for line in assembly.splitlines():
        if line.startswith("breenix_uaccess_read:"):
            in_copies = True
        if line.startswith("breenix_uaccess_cmpxchg:"):
            in_copies = False
        if in_copies and GLOBAL_LABEL.match(line):
            labels.append(line)
            continue
        access = USER_ACCESS.match(line) if in_copies and probes else None
        if access:
            indent, op, kind, _, base, offset = access.groups()
            width = 1 if op.endswith("b") else (8 if kind == "x" else 4)
            out += probe(indent, base, int(offset or 0), width, counts_page, counts_off)
        out += labels + [line]
        labels = []
    out += labels
    text = "\n".join(out)
    if darwin:
        text = re.sub(r"\bbreenix_uaccess_", "_breenix_uaccess_", text)
    return ".text\n.p2align 2\n" + text + "\n"


def item(source, start):
    """The text of the item that begins with `start`, through its closing brace."""
    head, body = source.split(start, 1)
    attributes = []
    for line in reversed(head.rstrip("\n").split("\n")):
        if line.startswith("#["):
            attributes.insert(0, line)
        else:
            break
    return "\n".join(attributes + [start + body.split("\n}\n", 1)[0] + "\n}"])


def constants(source, names):
    """Each named constant's definitions, with any cfg attribute before them."""
    lines, out = source.split("\n"), []
    for i, line in enumerate(lines):
        match = re.match(r"(?:pub )?const (\w+): ", line)
        if match and match.group(1) in names:
            cfg = lines[i - 1] if lines[i - 1].startswith("#[cfg(") else ""
            out += [cfg, re.sub(r"^const ", "pub const ", line)]
    return "\n".join(out)


def host_rust(source):
    """userptr.rs's fixup and copy wrappers, over layout.rs's user range check."""
    names = sorted(set(re.findall(r"addr_of!\((\w+)\)", source)) - {
        "breenix_uaccess_insn", "breenix_uaccess_cmpxchg_insn"})
    declarations = "\n".join(f"    static {name}: u8;" for name in names)
    functions = [item(source, "pub fn uaccess_fixup(")]
    has_mops = "pub fn uaccess_mops_resume(" in source
    copies = "breenix_uaccess_read, breenix_uaccess_write"
    if has_mops:
        functions.append(item(source, "pub fn uaccess_mops_resume("))
        for start in ("static UACCESS_MOPS", "const MOPS_SEEN", "const MOPS_ABSENT", "const WIDE_COPY"):
            line = next(l for l in source.split("\n") if l.startswith(start))
            functions.append(line)
        functions.append(item(source, "fn use_mops("))
        copies += ", breenix_uaccess_read_mops, breenix_uaccess_write_mops"
    for start in ("pub fn read_user_bytes(", "pub fn write_user_bytes(", "pub fn write_user_prefix("):
        functions.append(item(source, start))
    fns = "\n".join(f"    fn {name}(dst: *mut u8, src: *const u8, len: usize) -> usize;"
                    for name in copies.split(", "))
    layout = LAYOUT.read_text()
    arm = ARM_CONSTANTS.read_text()
    return f"""#![no_std]
#![allow(dead_code)]
use core::panic::PanicInfo;
#[panic_handler]
fn panic(_: &PanicInfo) -> ! {{ loop {{}} }}
mod memory {{
    pub mod file_map {{ pub fn store_unwaited(_: u64, _: &[u8]) -> usize {{ 0 }} }}
    pub mod layout {{
        mod aarch64_const {{
{constants(arm, {"USERSPACE_BASE", "USER_STACK_REGION_START", "USER_STACK_REGION_END"})}
        }}
{constants(STACK_GROWTH.read_text(), {"MAX_USER_STACK_SIZE"})}
{constants(layout, {"USERSPACE_BASE", "USER_LOWEST_ADDRESS", "USERSPACE_CODE_DATA_END", "MMAP_REGION_START",
                    "MMAP_REGION_END", "USER_STACK_REGION_START", "USER_STACK_REGION_END",
                    "USER_STACK_GROWTH_BOTTOM", "USER_STACK_ADDRESS_END"})}
{item(layout, "pub const fn is_valid_user_range(")}
{item(layout, "const fn is_valid_user_stack_range(")}
    }}
}}
extern "C" {{
{declarations}
{fns}
}}
{chr(10).join(functions)}
#[no_mangle]
pub extern "C" fn host_fixup(pc: u64, address: u64) -> u64 {{
    uaccess_fixup(pc, address).unwrap_or(0)
}}
#[no_mangle]
pub extern "C" fn host_read_user_bytes(dst: *mut u8, src: u64, len: usize) -> u64 {{
    match read_user_bytes(dst, src, len) {{ Ok(()) => 0, Err(errno) => errno }}
}}
#[no_mangle]
pub extern "C" fn host_write_user_prefix(dst: u64, src: *const u8, len: usize) -> usize {{
    write_user_prefix(dst, src, len)
}}
""", has_mops


def has_pan_access(assembly):
    """Whether the routines' instructions read or write PSTATE.PAN (by name or encoding)."""
    code = re.sub(r"//[^\n]*", "", assembly)
    return bool(re.search(r"\bpan\b|s3_0_c4_c2_3|0xd50040[0-9a-f]f", code, re.IGNORECASE))


@unittest.skipUnless(platform.system() == "Darwin" and platform.machine() == "arm64",
                     "requires a native Apple Silicon host")
class Arm64UserCopy(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        build = ROOT / "target"
        build.mkdir(exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=build)
        cls.addClassCleanup(scratch.cleanup)
        cls.root = root = Path(scratch.name)
        source = SOURCE.read_text()
        rust, cls.has_mops = host_rust(source)
        (root / "probed.S").write_text(host_assembly(source, darwin=True, probes=True))
        (root / "plain.S").write_text(host_assembly(source, darwin=True, probes=False))
        (root / "linux.S").write_text(host_assembly(source, darwin=False, probes=False))
        (root / "fixup.rs").write_text(rust)
        (root / "host.c").write_text(HOST)
        defines = ["-DHAVE_WRAPPERS", f"-DCOST_BOUND={COST_BOUND}", f"-DSMALL_COST_BOUND={SMALL_COST_BOUND}"]
        if cls.has_mops:
            defines.append("-DHAVE_MOPS")
        cls.defines = defines
        subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-O", "-Cpanic=abort", "--crate-type=lib",
                        "--emit=obj", "-o", "fixup.o", "fixup.rs"], cwd=root, check=True, timeout=60)
        for name, asm in (("probed", "probed.S"), ("plain", "plain.S")):
            subprocess.run(["clang", "-Wall", "-Wextra", "-Werror", "-O2", *defines, "host.c", asm,
                            "fixup.o", "-o", name], cwd=root, check=True, timeout=60)

    def run_host(self, binary, mode):
        subprocess.run([self.root / binary, mode], check=True, timeout=120)

    def test_every_length_and_alignment_is_exact(self):
        self.run_host("probed", "exact")

    def test_fault_returns_exact_remainder(self):
        self.run_host("probed", "faults")

    def test_fault_then_revocation_reports_exact_count(self):
        # A retry that faults earlier than the first fault (the buffer was
        # revoked in between) must not report fewer bytes than were written.
        self.run_host("probed", "revoked")

    def test_routines_never_touch_pan(self):
        # The user side stays unprivileged on each path, so no copy instruction
        # changes PSTATE.PAN and each exit, a fault's included, leaves the
        # caller's.
        self.assertFalse(has_pan_access(copy_assembly(SOURCE.read_text())))

    def test_exchange_never_retries_itself(self):
        # User stores to the reserved granule can fail the exclusive store for
        # as long as they go on, so only a caller that can be stopped retries.
        assembly = copy_assembly(SOURCE.read_text())
        routine = assembly.split("\nbreenix_uaccess_cmpxchg:", 1)[1].split("\nbreenix_uaccess_load32:", 1)[0]
        branches = re.findall(r"^\s*(?:b|b\.\w+|c?bn?z\b.*,|tbn?z\b.*,)\s+(\w+)$", routine, re.M)
        self.assertEqual(branches, ["10f"])

    def test_refused_range_is_never_accessed(self):
        self.run_host("probed", "range")

    def test_misaligned_tcp_payload_uses_words(self):
        self.run_host("probed", "words")

    def test_page_copy_cost(self):
        self.run_host("plain", "cost")

    def test_small_copy_cost(self):
        self.run_host("plain", "small-cost")

    def test_mops_resume_from_either_algorithm(self):
        self.assertTrue(self.has_mops, "userptr.rs has no FEAT_MOPS copy path")
        self.run_host("probed", "resume")

    @unittest.skipUnless(shutil.which("docker"), "needs docker for QEMU's -cpu max")
    def test_mops_copies_on_qemu_max(self):
        self.assertTrue(self.has_mops, "userptr.rs has no FEAT_MOPS copy path")
        subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-O", "-Cpanic=abort", "--crate-type=lib",
                        "--target=aarch64-unknown-linux-musl", "--emit=obj",
                        "-o", "fixup-linux.o", "fixup.rs"], cwd=self.root, check=True, timeout=60)
        script = (
            "apk add -q clang gcc lld musl-dev qemu-aarch64 >/dev/null && "
            f"clang -Wall -Wextra -Werror -O2 -static -fuse-ld=lld {' '.join(self.defines)} "
            "-o host host.c linux.S fixup-linux.o && "
            "qemu-aarch64 -cpu max ./host mops"
        )
        subprocess.run(["docker", "run", "--rm", "--platform", "linux/arm64",
                        "-v", f"{self.root}:/w", "-w", "/w", "alpine:latest", "sh", "-c", script],
                       check=True, timeout=600)


if __name__ == "__main__":
    unittest.main()
