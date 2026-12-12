"""The page cache's two boot-lifetime threads start at boot (DEV-359(3)(a)).

The page daemon started at the first BreenFS mount and the readahead worker
at the first readahead window. A suite that mounts its own BreenFS scratch on
an ext2 root (d1, self-host) started them between its two memory readings:
`kernel_stacks` +32 pages in R240 boots 20261212T195723Z-metal and
20261212T195741Z-metal. `vfs::init_services`, which both architectures call
once the scheduler runs and before init starts, now starts both, before any
mount's own services, as `mount_root` allocates the path cache's sets.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]


def body(path, name):
    """The braces-balanced body of `fn name` in `path`, comments removed."""
    text = re.sub(r"//[^\n]*", "", (ROOT / path).read_text())
    match = re.search(rf"\bfn {name}\b[^{{]*\{{", text)
    if not match:
        raise AssertionError(f"{path} has no fn {name}")
    depth, start = 1, match.end()
    for index in range(start, len(text)):
        depth += {"{": 1, "}": -1}.get(text[index], 0)
        if depth == 0:
            return text[start:index]
    raise AssertionError(f"fn {name} in {path} does not close")


class CacheServicesBootTest(unittest.TestCase):
    def test_init_services_starts_both_cache_threads_before_the_mounts_services(self):
        init = body("kernel/src/fs/vfs/boot.rs", "init_services")
        start = init.find("file_map::start_cache_services()")
        self.assertNotEqual(start, -1, "init_services does not start the cache threads")
        self.assertLess(start, init.find("init_service()"))
        services = body("kernel/src/memory/file_map.rs", "start_cache_services")
        for call in ("start_page_daemon()", "start_readahead_worker()"):
            self.assertIn(call, services)

    def test_both_kernels_start_filesystem_services_after_the_scheduler(self):
        for path, scheduler in (("kernel/src/main_aarch64.rs", "init_scheduler();"),
                                ("kernel/src/main.rs", "task::scheduler::init_with_current(")):
            text = (ROOT / path).read_text()
            self.assertIn("kernel::fs::vfs::init_services()", text, path)
            self.assertIn(scheduler, text, path)
        aarch64 = (ROOT / "kernel/src/main_aarch64.rs").read_text()
        self.assertLess(aarch64.index("init_scheduler();"), aarch64.index("kernel::fs::vfs::init_services()"))


if __name__ == "__main__":
    unittest.main()
