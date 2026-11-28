"""Both ext2 removal syscalls must avoid allocation-pressure reclaim."""
import re
import unittest
from pathlib import Path

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


def function(path, signature):
    body = item((ROOT / path).read_text(), signature)
    return re.sub(r"\s+", "", re.sub(r"//[^\n]*", "", body))


class RemovalPressure(unittest.TestCase):
    def test_unlink_and_rmdir_use_a_nonallocating_guard(self):
        # Since the VFS cutover both operations reach the same backend method.
        syscalls = "kernel/src/syscall/fs.rs"
        for operation, directory in (("unlink", "false"), ("rmdir", "true")):
            with self.subTest(operation=operation):
                body = function(syscalls, f"fn sys_{operation}_from(")
                self.assertIn(f"remove_entry(&resolved,{directory},&cred)", body)
                self.assertNotIn("write_mount(", body)
        dispatch = function(syscalls, "fn remove_entry(")
        self.assertIn("fs.remove(parent.ino,resolved.final_name(),Remove{directory,", dispatch)

        remove = function("kernel/src/fs/ext2/adapter.rs", "    fn remove(&self,")
        self.assertNotIn("write_mount(", remove)
        self.assertEqual(remove.count("sync_mount_guard("), 1)
        guard = remove.index("sync_mount_guard(self.mount).map_err(errno)?")
        wait = remove.index("guard.wait_for_entry_data(&parent,name).map_err(errno)?")
        self.assertLess(guard, wait)
        for mutation in ("fs.remove_directory_in(dir,name)", "fs.unlink_in_dir(dir,name)"):
            self.assertLess(wait, remove.index(mutation))

    def test_synchronization_guard_checks_mount_and_propagates_shrink_wait(self):
        # The same route works for the root and /home because it resolves the
        # caller's pin to a slot and verifies that pin under the write guard.
        ext2 = "kernel/src/fs/ext2/mod.rs"
        routed = function(ext2, "pub(super) fn sync_mount_guard(")
        self.assertIn("fs_sync_guard(slot_for(pin)?)?", routed)
        self.assertIn("pin.verify(guard.as_ref().ok_or(", routed)
        self.assertIn("?)?;", routed)
        self.assertIn("Ok(guard)", routed)
        guard = function(ext2, "fn fs_sync_guard(")
        self.assertEqual(guard.split("{", 1)[1], "fs_write_raw(slot)?.wait_for_shrink_writer()}")


if __name__ == "__main__":
    unittest.main()
