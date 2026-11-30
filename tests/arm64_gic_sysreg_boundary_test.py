#!/usr/bin/env python3
"""Check that ARM64 GIC CPU-interface system registers stay in the GIC driver."""

from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[1]
DRIVER = ROOT / "kernel/src/arch_impl/aarch64/gic.rs"

# Arm IHI 0069E table 9-21, plus the GICv3 NMI acknowledge register. Accept
# both register spellings in the scan so using an encoding cannot hide a read.
REGISTER = (
    r"(?:ic[cv]_\w+_el1|s3_0_(?:c4_c6_0|c12_(?:c8_[0-7]|c9_[0-35]|"
    r"c11_[135-7]|c12_[0-7])))"
)
ACCESS = re.compile(rf"\b(?:mrs\s+[^,\n\"]+,\s*|msr\s+)({REGISTER})\b", re.I)


def main():
    violations = []
    for source in sorted((ROOT / "kernel/src").rglob("*")):
        if source == DRIVER or source.suffix.lower() not in {".rs", ".s", ".asm", ".c", ".h"}:
            continue
        contents = source.read_text(encoding="utf-8")
        for access in ACCESS.finditer(contents):
            line = contents.count("\n", 0, access.start()) + 1
            violations.append(f"{source.relative_to(ROOT)}:{line}: {access[1]}")

    if violations:
        raise SystemExit("GIC CPU-interface access outside the driver:\n" + "\n".join(violations))
    print("ARM64 GIC CPU-interface register boundary passed")


if __name__ == "__main__":
    main()
