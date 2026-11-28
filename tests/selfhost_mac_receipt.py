"""Check the reference receipt against both Mac twin builds and their tool inputs."""

import hashlib
import json
import os
from pathlib import Path
import sys


def check_file(path, expected):
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    actual = {"size": path.stat().st_size, "sha256": digest}
    if actual != expected:
        sys.exit(f"{path}: expected {expected}, got {actual}")


def check_receipt(receipt_path, work, arch, outputs):
    receipt = json.loads(receipt_path.read_text())
    inputs = receipt["inputs"]
    check_file(work / "host-target/release/bld", inputs["host-bld"])
    for build in ("one", "two"):
        root = work / build
        check_file(root / "fixture/bin/rustc", inputs["mac-twin-rustc"])
        check_file(root / "fixture/bin/cargo", inputs["mac-cargo"])
        profile = root / f"run/target/{arch}-breenix/selfhost"
        for name in outputs:
            check_file(profile / name, receipt["outputs"][name])


if __name__ == "__main__":
    if len(sys.argv) == 1:
        names = ("BREENIX_SELFHOST_RECEIPT", "BREENIX_SELFHOST_WORK",
                 "BREENIX_SELFHOST_ARCH", "BREENIX_SELFHOST_OUTPUTS")
        if missing := [name for name in names if not os.environ.get(name)]:
            print("SKIP: missing " + ", ".join(missing), file=sys.stderr)
            sys.exit(77)
        receipt, work, arch, outputs = (os.environ[name] for name in names)
        check_receipt(Path(receipt), Path(work), arch, outputs.split())
    else:
        receipt_path, work = map(Path, sys.argv[1:3])
        check_receipt(receipt_path, work, sys.argv[3], sys.argv[4:])
