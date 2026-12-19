"""Run the Linux read-side checks for images with variable layouts.

Build the debug binaries and release bcapture first. Supply the private
BCAPTURE_LINUX_IMAGE digest and a fresh scratch directory as the argument.
Each fixture is at most 10 MiB before encoding, within bu-case's file cap.
"""
import json
from pathlib import Path
import subprocess
import sys


ROOT = Path(__file__).resolve().parent
CAPTURE = ROOT.parent / "tools/bcapture/target/release/bcapture"


def check(root, checker, flag, probes):
    suite = root / checker
    fixtures = suite / "fixtures"
    fixtures.mkdir(parents=True)
    cases = []
    for name, mib, program, args, data in probes:
        image = suite / "disk"
        with image.open("wb") as f:
            f.truncate(mib << 20)
        subprocess.run([ROOT / "target/debug" / program, *args, image],
                       check=True, input=data)
        fixture = dict(entries=[dict(path="disk", kind="file", hex=image.read_bytes().hex())])
        (fixtures / f"{name}.json").write_text(json.dumps(fixture))
        cases.append(dict(id=name, argv=[flag, "disk"], source="gnu", fixture=name))
        image.unlink()
    manifest = dict(format=1, program=checker, binary=checker, cases=cases)
    (suite / "manifest.json").write_text(json.dumps(manifest))
    subprocess.run([CAPTURE, "--linux", suite], check=True)
    for case in cases:
        golden = suite / "golden" / case["id"]
        if golden.with_suffix(".status").read_text().strip() != "0":
            raise RuntimeError(f"checker rejected {golden}")
        output = golden.with_suffix(".out").read_bytes()
        if checker == "sfdisk" and (b"start=" not in output or b"2048" not in output):
            raise RuntimeError(f"missing partition in {golden}")
        print(f"{checker} {case['id']} passed")


if __name__ == "__main__":
    scratch = Path(sys.argv[1])
    check(scratch, "fsck-fat", "-n", [
        (f"fat{bits}", size, "mkfs-fat", ["-F", str(bits), "-s", "1", "-n", "STORE"], b"")
        for bits, size in [(12, 1), (16, 4), (32, 8)]])
    check(scratch, "e2fsck", "-fn", [
        (f"block{size}", 10, "mke2fs", ["-b", str(size), "-L", "STORE"], b"")
        for size in [1024, 2048, 4096]])
    check(scratch, "sfdisk", "-d", [
        (label, 4, "sfdisk", ["-q"], f"label: {label}\n2048,2048,L\n".encode())
        for label in ["dos", "gpt"]])
