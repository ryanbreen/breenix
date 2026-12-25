#!/usr/bin/env python3
"""Run the x86-64 choice between SYSRET and IRETQ on the host.

The instructions are taken from kernel/src/syscall/entry.asm and assembled as
they are, with a jump in place of `o64 sysret`. Each case starts from a return
that SYSRET can make and turns over one bit of what the user's registers or the
frame hold. The answer is compared with what the SYSRET page of Intel's SDM,
volume 2, says that it loads. Either way the user's registers must be whole.
"""

from pathlib import Path
import platform
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
ENTRY = (ROOT / "kernel/src/syscall/entry.asm").read_text(encoding="utf-8")

FIRST = "    ; Two instructions can leave, and SYSRET is the cheaper one."
LAST = ".return_with_iretq:"

HARNESS_ASM = r"""
default rel
section .data
kernel_rsp: dq 0
result: dq 0
section .text
global _choose, choose
; choose(rdi: RIP, CS, RFLAGS, RSP, and SS, rsi: RAX, RCX, RDX, R11, and RSP)
; -> 1 for SYSRET. The second block gets the registers as the block leaves them.
_choose:
choose:
    push rbx
    push rbp
    mov [result], rsi
    push qword [rdi + 32]
    push qword [rdi + 24]
    push qword [rdi + 16]
    push qword [rdi + 8]
    push qword [rdi]
    mov [kernel_rsp], rsp
    mov rax, [rsi]
    mov rcx, [rsi + 8]
    mov rdx, [rsi + 16]
    mov r11, [rsi + 24]
__BLOCK__
.return_with_iretq:
    mov ebx, 0
    jmp .left
.sysret:
    mov ebx, 1
.left:
    mov rsi, [result]
    mov [rsi], rax
    mov [rsi + 8], rcx
    mov [rsi + 16], rdx
    mov [rsi + 24], r11
    sub rsp, [kernel_rsp]          ; 0 when the frame is still at the top
    mov [rsi + 32], rsp
    mov rsp, [kernel_rsp]
    mov eax, ebx
    add rsp, 40
    pop rbp
    pop rbx
    ret
"""

HARNESS_RS = r"""
extern "C" { fn choose(frame: *const [u64; 5], registers: *mut [u64; 5]) -> u64; }

const RIP: u64 = 0x0000_4000_1234_5678;
const RFLAGS: u64 = 0x246;
const RSP: u64 = 0x0000_7fff_0000_1000;

/// What the frame describes is what SYSRET would load. A single step (TF) is
/// left to IRETQ.
fn may_use_sysret(frame: &[u64; 5], rcx: u64, r11: u64) -> bool {
    let [rip, cs, rflags, _, ss] = *frame;
    rcx == rip && rip < 1 << 47 && (r11 & 0x3C_7FD7) | 2 == rflags && rflags & 0x100 == 0 && cs == 0x33 && ss == 0x2B
}

fn check(frame: [u64; 5], rcx: u64, r11: u64) -> bool {
    let before = [0x1111_2222_3333_4444, rcx, 0x5555_6666_7777_8888, r11, 0];
    let mut after = before;
    // SAFETY: the block uses its own stack and the registers that it is given.
    let sysret = unsafe { choose(&frame, &mut after) } == 1;
    assert_eq!(sysret, may_use_sysret(&frame, rcx, r11), "frame {frame:x?} rcx {rcx:#x} r11 {r11:#x}");
    assert_eq!(after[..4], before[..4], "a register of the user's changed");
    if !sysret {
        assert_eq!(after[4], 0, "the frame is not at the top of the stack");
    }
    sysret
}

fn main() {
    let good = [RIP, 0x33, RFLAGS, RSP, 0x2B];
    assert!(check(good, RIP, RFLAGS));
    let mut taken = 0;
    for bit in (0..64).map(|bit| 1u64 << bit) {
        for word in 0..5 {
            let mut frame = good;
            frame[word] ^= bit;
            // SYSRET loads the frame's RSP, which the block has done by then, and
            // a real stack is not needed: interrupts are off in the kernel, and
            // here no signal is on its way.
            taken += u32::from(check(frame, RIP, RFLAGS));
        }
        check(good, RIP ^ bit, RFLAGS);
        check(good, RIP, RFLAGS ^ bit);
        // The registers and the frame agree on a value that may be a bad one.
        check([RIP ^ bit, 0x33, RFLAGS, RSP, 0x2B], RIP ^ bit, RFLAGS);
        check([RIP, 0x33, RFLAGS ^ bit, RSP, 0x2B], RIP, RFLAGS ^ bit);
    }
    assert_eq!(taken, 64, "only the frame's RSP may differ");
    println!("x86-64 SYSRET and IRETQ choice passed");
}
"""


def main():
    start = ENTRY.index(FIRST)
    block = ENTRY[start:ENTRY.index(LAST, start)]
    assert block.count("o64 sysret") == 1 and block.count("jnz .return_with_iretq") == 1
    block = block.replace("o64 sysret", "jmp .sysret")
    mac = platform.system() == "Darwin"
    target = "x86_64-apple-darwin" if mac else "x86_64-unknown-linux-gnu"
    with tempfile.TemporaryDirectory(prefix="syscall-exit-") as directory:
        work = Path(directory)
        (work / "block.asm").write_text(HARNESS_ASM.replace("__BLOCK__", block), encoding="utf-8")
        (work / "check.rs").write_text(HARNESS_RS, encoding="utf-8")
        subprocess.run(["nasm", "-f", "macho64" if mac else "elf64", "block.asm", "-o", "block.o"], cwd=work, check=True)
        subprocess.run(["rustc", "--edition=2021", "--target", target, "check.rs", "-C", "link-arg=block.o",
                        "-o", "check"], cwd=work, check=True)
        subprocess.run([str(work / "check")], check=True, timeout=60)


if __name__ == "__main__":
    main()
