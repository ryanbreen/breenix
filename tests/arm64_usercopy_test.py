"""Run the ARM64 user-copy assembly natively on an Apple Silicon host."""

from pathlib import Path
import platform
import re
import subprocess
import tempfile
import unittest


SOURCE = Path(__file__).resolve().parents[1] / "kernel/src/syscall/userptr.rs"
ACCESSES = {"load8": (1, 8), "load": (1, 1), "store8": (0, 8), "store": (0, 1)}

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

enum { WORD = 8, PAGE = 4096, SHORT = 64, MSS = 1460 };
struct counts { size_t words, bytes, crossing_words; };
typedef size_t copy_fn(void *, const void *, size_t, struct counts *, uintptr_t);
extern copy_fn breenix_uaccess_read, breenix_uaccess_write;
extern uintptr_t host_fixup(uintptr_t pc, uintptr_t address);

static void fault(int signal, siginfo_t *info, void *context) {
    ucontext_t *uc = context;
    uintptr_t pc = uc->uc_mcontext->__ss.__pc;
    uintptr_t address = (uintptr_t)info->si_addr;
    if (signal == SIGTRAP) {
        // The test inserts BRK immediately before the real user instruction.
        pc += 4;
        address = uc->uc_mcontext->__ss.__x[10];
    }
    uintptr_t resume = host_fixup(pc, address);
    if (!resume)
        _exit(100 + signal);
    uc->uc_mcontext->__ss.__pc = resume;
}

static struct counts copy(bool write, unsigned char *dst, unsigned char *src,
                          size_t len, size_t copied, uintptr_t first_bad) {
    size_t src_accessible = write || first_bad ? len : copied;
    size_t dst_accessible = !write || first_bad ? len : copied;
    for (size_t i = 0; i < src_accessible; ++i)
        src[i] = (unsigned char)(1 + i % 251);
    memset(dst, 0, dst_accessible);
    struct counts counts = {0};
    copy_fn *run = write ? breenix_uaccess_write : breenix_uaccess_read;
    size_t remaining = run(dst, src, len, &counts, first_bad);
    if (remaining != len - copied) {
        fprintf(stderr, "%s: src %% 8=%zu dst %% 8=%zu copied=%zu: got %zu bytes left, expected %zu\n",
                write ? "write" : "read", (uintptr_t)src % WORD, (uintptr_t)dst % WORD,
                copied, remaining, len - copied);
        abort();
    }
    assert(!memcmp(dst, src, copied));
    // Read-side copies must leave the kernel suffix untouched. For injected
    // writes the entire user buffer is accessible to the fixture as well.
    for (size_t i = copied; i < dst_accessible; ++i)
        assert(dst[i] == 0);
    assert(counts.crossing_words == 0);
    return counts;
}

static void check_faults(void) {
    // Inject the first bad byte independently of both pointers' alignments.
    // A real guard page couples the offset in a word to the relative alignment.
    _Alignas(PAGE) unsigned char src[SHORT + WORD], dst[SHORT + WORD];
    for (int write = 0; write <= 1; ++write)
        for (size_t s = 0; s < WORD; ++s)
            for (size_t d = 0; d < WORD; ++d)
                for (size_t off = 0; off < WORD; ++off) {
                    uintptr_t kernel = (uintptr_t)(write ? src + s : dst + d);
                    size_t copied = 16 + (-kernel % WORD) + off;
                    uintptr_t first_bad = (uintptr_t)(write ? dst + d : src + s) + copied;
                    copy(write, dst + d, src + s, SHORT, copied, first_bad);
                }

    // Drive every real boundary placement with inaccessible host memory.
    size_t host_page = (size_t)sysconf(_SC_PAGESIZE);
    assert(host_page % PAGE == 0);
    unsigned char *map = mmap(NULL, host_page * 2, PROT_READ | PROT_WRITE,
                              MAP_PRIVATE | MAP_ANON, -1, 0);
    assert(map != MAP_FAILED);
    unsigned char *end = map + host_page;
    assert(mprotect(end, host_page, PROT_NONE) == 0);
    for (size_t user = 0; user < WORD; ++user) {
        size_t prefix = 24 - user;
        for (size_t kernel = 0; kernel < WORD; ++kernel) {
            copy(false, dst + kernel, end - prefix, SHORT, prefix, 0);
            copy(true, end - prefix, src + kernel, SHORT, prefix, 0);
        }
    }
    assert(munmap(map, host_page * 2) == 0);
    puts("exact prefix and remainder: 1024 injected faults, 128 guard-page faults");
}

static void check_words(bool write) {
    _Alignas(PAGE) unsigned char user[2 * PAGE], kernel[PAGE];
    for (int crosses = 0; crosses <= 1; ++crosses) {
        unsigned char *u = user + (crosses ? PAGE - 510 : 2);
        unsigned char *k = kernel + 1;
        struct counts counts = copy(write, write ? u : k, write ? k : u, MSS, MSS, 0);
        size_t words = 181 - crosses;  // 7-byte head, and one bytewise word at a page edge.
        printf("%s %d-byte copy (%s): %zu words, %zu bytes\n", write ? "write" : "read", MSS,
               crosses ? "across a page" : "within a page", counts.words, counts.bytes);
        fflush(stdout);
        assert(counts.words == words && counts.bytes == MSS - WORD * words);
    }
}

int main(int argc, char **argv) {
    assert(argc == 2);
    struct sigaction action = { .sa_sigaction = fault, .sa_flags = SA_SIGINFO };
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGSEGV, &action, NULL) == 0);
    assert(sigaction(SIGBUS, &action, NULL) == 0);
    assert(sigaction(SIGTRAP, &action, NULL) == 0);
    if (!strcmp(argv[1], "faults"))
        check_faults();
    else {
        bool write = !strcmp(argv[1], "write");
        assert(write || !strcmp(argv[1], "read"));
        check_words(write);
    }
}
"""


def host_assembly(source):
    assembly = source.split('#[cfg(target_arch = "aarch64")]\ncore::arch::global_asm!(', 1)[1]
    assembly = assembly.split('r#"', 1)[1].split('"#', 1)[0]
    assembly = re.sub(r"\s*\.(?:pushsection|popsection)[^\n]*", "", assembly)
    for entry in ("read", "write"):
        label = f"breenix_uaccess_{entry}:"
        assembly = assembly.replace(label, f"{label}\n    mov x9, x3\n    mov x10, x4")
    for name, (reg, width) in ACCESSES.items():
        label = f"breenix_uaccess_{name}"
        slot = 0 if width == 8 else 8
        # Only scratch registers and NZCV are touched. Preserve flags and leave
        # the production symbol on the actual instruction for the Rust fixup.
        assembly = assembly.replace(f"{label}:", f"""
    mrs x12, nzcv
    .if {width} == 8
    and x13, x{reg}, #0xfff
    cmp x13, #4088
    cset x13, hi
    ldr x11, [x9, #16]
    add x11, x11, x13
    str x11, [x9, #16]
    .endif
    ldr x11, [x9, #{slot}]
    add x11, x11, #1
    str x11, [x9, #{slot}]
    cbz x10, Lprobe_{name}
    add x11, x{reg}, #{width - 1}
    cmp x11, x10
    b.hs Ltrap_{name}
Lprobe_{name}:
    msr nzcv, x12
    b {label}
Ltrap_{name}:
    msr nzcv, x12
    brk #0
{label}:""")
    return ".text\n.p2align 2\n" + re.sub(r"\bbreenix_uaccess_", "_breenix_uaccess_", assembly)


def host_fixup(source):
    fixup = source.split("pub fn uaccess_fixup(", 1)[1].split("\n}\n", 1)[0] + "\n}"
    symbols = sorted(set(re.findall(r"addr_of!\((\w+)\)", fixup)) - {"breenix_uaccess_insn", "breenix_uaccess_cmpxchg_insn"})
    declarations = "\n".join(f"    static {symbol}: u8;" for symbol in symbols)
    return f"""#![no_std]
mod memory {{
    pub mod layout {{ pub const USER_STACK_REGION_END: u64 = u64::MAX; }}
}}
extern "C" {{
{declarations}
}}
fn uaccess_fixup({fixup}
#[no_mangle]
pub extern "C" fn host_fixup(pc: u64, address: u64) -> u64 {{
    uaccess_fixup(pc, address).unwrap_or(0)
}}
"""


@unittest.skipUnless(platform.system() == "Darwin" and platform.machine() == "arm64",
                     "requires a native Apple Silicon host")
class Arm64UserCopy(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        build = SOURCE.parents[3] / "target"
        build.mkdir(exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=build)
        cls.addClassCleanup(scratch.cleanup)
        root = Path(scratch.name)
        source = SOURCE.read_text()
        (root / "copy.S").write_text(host_assembly(source))
        (root / "fixup.rs").write_text(host_fixup(source))
        (root / "host.c").write_text(HOST)
        subprocess.run(["rustc", "-Dwarnings", "-O", "-Cpanic=abort", "--crate-type=lib",
                        "--emit=obj", "fixup.rs"], cwd=root, check=True, timeout=30)
        subprocess.run(["clang", "-Wall", "-Wextra", "-Werror", "-O2", "host.c", "copy.S",
                        "fixup.o", "-o", "host"], cwd=root, check=True, timeout=30)
        cls.host = root / "host"

    def test_exact_remaining_count(self):
        subprocess.run([self.host, "faults"], check=True, timeout=10)

    def test_misaligned_tcp_payload_uses_words(self):
        for direction in ("read", "write"):
            with self.subTest(direction=direction):
                subprocess.run([self.host, direction], check=True, timeout=10)


if __name__ == "__main__":
    unittest.main()
