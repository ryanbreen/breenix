#!/usr/bin/env python3
"""Exercise the native BreenFS unmount entry in the production VFS fixture."""
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
CASE = "snapshot_mount::native_unmount_refuses_custody_and_keeps_the_mount_available"


def main():
    ops = (ROOT / "kernel/src/fs/vfs/mount_ops.rs").read_text()
    start = ops.index("fn unmount_one(")
    daemon = ops.index("if registry::is_user(id) {", start)
    detach = ops.index("crate::fs::ufs::detach(", start)
    done = ops.index("\n        }", detach)
    call = ops.index("crate::fs::breenfs::mount::unmount(&target, flags)", start)
    assert daemon < detach < done < call, "only a daemon's mount may go to the UFS detach"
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
