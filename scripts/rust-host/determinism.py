"""Run the opt-in Mac twin tests with the inputs supplied by port-check."""

import os
from pathlib import Path
import subprocess
import tempfile


def main():
    with tempfile.TemporaryDirectory() as directory:
        binary = Path(directory) / "determinism"
        subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "--test",
                        "tests/determinism.rs", "-o", binary], check=True)
        failed = False
        for arch, case in (("X86_64", "two_directories_same_bytes"),
                           ("AARCH64", "two_directories_same_bytes_aarch64")):
            env = dict(os.environ,
                       BREENIX_MAC_RUSTC=os.environ[f"BREENIX_K5_MAC_RUSTC_{arch}"],
                       BREENIX_MAC_CARGO=os.environ[f"BREENIX_K7_MAC_CARGO_{arch}"])
            result = subprocess.run([binary, "--ignored", "--exact", case, "--test-threads", "1"],
                                    env=env)
            if result.returncode:
                failed = True
        return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
