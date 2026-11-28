#!/usr/bin/env python3
"""Exercise the native BreenFS unmount entry in the production VFS fixture."""
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
CASE = "snapshot_mount::native_unmount_refuses_custody_and_keeps_the_mount_available"


def main():
    ufs = (ROOT / "kernel/src/fs/ufs/mod.rs").read_text()
    start = ufs.index("fn umount(")
    call = ufs.index("crate::fs::breenfs::mount::unmount(&target, flags)", start)
    fallback = ufs.index("detach::mounted(target, flags)", start)
    assert call < fallback, "native roots must dispatch before the UFS detach"
    result = subprocess.run(
        ["cargo", "test", "--manifest-path", "tools/vfs-host-tests/Cargo.toml", "--lib",
         "--", "--exact", CASE],
        cwd=ROOT, text=True, stdout=subprocess.PIPE,
    )
    print(result.stdout, end="")
    result.check_returncode()
    if f"test {CASE} ... ok" not in result.stdout:
        raise SystemExit(f"VFS host crate did not pass {CASE}")


if __name__ == "__main__":
    main()
