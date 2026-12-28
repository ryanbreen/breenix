#!/usr/bin/env python3
"""Compare the encoding tables with what llvm-mc assembles.

Optional, and never the authority: the Intel, AMD, and Arm manuals decide.
Run it by hand, `cross_check.py LLVM_MC`, when a table gains rows.

Two differences are expected. Intel syntax in llvm-mc wants `ptr` after a
size word, so it is added. An instruction can have several encodings: legacy
prefixes come in any order (Intel SDM Vol. 2A 2.1.1), and for other
differences both encodings are disassembled and must read the same. Rows that
llvm-mc does not accept, such as branches to a label, are listed, not judged.
"""

import re
import subprocess
import sys

from run import (AARCH64_CORPUS, AARCH64_INTEGER_ENCODINGS, ASSEMBLER_CORPUS,
                 INTEGER_ENCODINGS, MEMORY_ENCODINGS)

SIZED = re.compile(r"\b(byte|word|dword|qword|tbyte|xmmword)\s+(?=\[|[cdefgs]s:)")

LEGACY_PREFIXES = bytes.fromhex("f0 f2 f3 2e 36 3e 26 64 65 66 67")


def llvm_mc(tool, arguments, text):
    return subprocess.run([tool, *arguments], input=text, capture_output=True, text=True, timeout=10)


def encode(tool, arguments, line):
    """The bytes of one instruction, or None when llvm-mc does not accept it."""
    result = llvm_mc(tool, [*arguments, "-show-encoding"], line + "\n")
    encoding = re.search(r"encoding: \[([^\]]*)\]", result.stdout)
    if result.returncode or not encoding or not re.fullmatch(r"0x\w\w(,0x\w\w)*", encoding[1]):
        return None
    return bytes(int(byte, 16) for byte in encoding[1].split(","))


def disassemble(tool, arguments, code):
    result = llvm_mc(tool, [*arguments, "-disassemble"], " ".join(f"{byte:#04x}" for byte in code))
    return None if result.stderr else result.stdout


def prefixes_sorted(code):
    """An x86 encoding with its legacy prefixes in one order."""
    count = next(index for index, byte in enumerate(code) if byte not in LEGACY_PREFIXES)
    return bytes(sorted(code[:count])) + code[count:]


def main():
    tool = sys.argv[1]
    x86 = ["-triple=x86_64", "-x86-asm-syntax=intel", "-output-asm-variant=1"]
    arm = ["-triple=aarch64", "-mattr=+all"]
    lines = [line for line in (ASSEMBLER_CORPUS / "encodings.s").read_text().splitlines()
             if not line.startswith(";")]
    codes = (ASSEMBLER_CORPUS / "encodings.hex").read_text().splitlines()
    rows = [(x86, line, bytes.fromhex(code))
            for line, code in (*INTEGER_ENCODINGS, *zip(lines, codes, strict=True))]
    rows += [(arm, line, code.to_bytes(4, "little"))
             for line, code, _ in (*AARCH64_INTEGER_ENCODINGS, *MEMORY_ENCODINGS)]

    same, equivalent, skipped, different = 0, [], [], []
    for arguments, line, expected in rows:
        actual = encode(tool, arguments, SIZED.sub(r"\1 ptr ", line) if arguments is x86 else line)
        if actual is None:
            skipped.append(line)
        elif actual == expected:
            same += 1
        else:
            meaning = disassemble(tool, arguments, expected)
            known = (meaning is not None and meaning == disassemble(tool, arguments, actual)
                     or arguments is x86 and prefixes_sorted(expected) == prefixes_sorted(actual))
            (equivalent if known else different).append(
                f"{line}: table {expected.hex(' ')}, llvm-mc {actual.hex(' ')}")
    for title, found in (("equivalent", equivalent), ("not accepted by llvm-mc", skipped),
                         ("DIFFERENT", different)):
        for line in found:
            print(f"{title}: {line}")
    print(f"{same} the same, {len(equivalent)} equivalent, {len(skipped)} skipped, "
          f"{len(different)} different")
    return bool(different)


if __name__ == "__main__":
    sys.exit(main())
