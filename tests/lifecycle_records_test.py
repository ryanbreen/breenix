"""F4: fork, exec and exit write no synchronous serial or console record.

A record written on a lifecycle path holds the caller on the UART, a trapped
register access per byte under a hypervisor and a 115200-baud byte time on
hardware, and an Info record is also drawn on the screen console. The plan
(docs/plans/speed-gap-plan-20261130.md, M4) measured that as about 1.1 ms of
each child's 1.6 ms in fork-exec on ARM64 QEMU.

This check reads the lifecycle functions and refuses every synchronous writer
in them: `log::info!` (drawn on the console as well), `serial_println!`,
`serial_print!`, `diag_println!`, a raw `serial_line::Line` and a direct
`emit_asid_census()`. Failure paths may still log at warn or error. The
records tests and gates read stay, through `serial_line`'s lifecycle entry
points, whose behaviour `serial_lifecycle_test.py` runs on the host: the exit
line in the kernel log (`/proc/kmsg`, `suite_console`), the ASID census on
serial (the strict and production-profile gates).
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]

SYNCHRONOUS = (
    "log::info!",
    "serial_println!",
    "serial_print!",
    "diag_println!",
    "serial_line::Line::new()",
    "emit_asid_census()",
)


def code_only(source):
    """`source` with comments blanked; string and character literals kept."""
    out, i, n = [], 0, len(source)
    while i < n:
        c = source[i]
        if source.startswith("//", i):
            end = source.find("\n", i)
            i = n if end < 0 else end
            continue
        if source.startswith("/*", i):
            end = source.find("*/", i + 2)
            i = n if end < 0 else end + 2
            continue
        if c == '"':
            j = i + 1
            while j < n and source[j] != '"':
                j += 2 if source[j] == "\\" else 1
            out.append(source[i:j + 1])
            i = j + 1
            continue
        out.append(c)
        i += 1
    return "".join(out)


def body(source, signature, after=None):
    """The body of the function declared by `signature`, the first one after
    `after` when that is given."""
    start = source.index(after) if after else 0
    start = source.index(signature, start)
    at = source.index("{", start)
    depth, end = 1, at + 1
    while depth:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
    return source[start:end]


def lifecycle_bodies():
    entry = code_only((ROOT / "kernel/src/arch_impl/aarch64/syscall_entry.rs").read_text())
    manager = code_only((ROOT / "kernel/src/process/manager.rs").read_text())
    delivery = code_only((ROOT / "kernel/src/signal/delivery.rs").read_text())
    handlers = code_only((ROOT / "kernel/src/syscall/handlers.rs").read_text())
    return {
        "sys_fork_aarch64": body(entry, "fn sys_fork_aarch64("),
        "sys_exec_aarch64": body(entry, "fn sys_exec_aarch64("),
        "sys_exit_aarch64": body(entry, "fn sys_exit_aarch64("),
        "exec_process_with_argv (aarch64)": body(
            manager, "fn exec_process_with_argv(", after='#[cfg(target_arch = "aarch64")]\n    pub(crate) fn exec_process_with_argv('),
        "notify_parent_of_termination_deferred": body(delivery, "fn notify_parent_of_termination_deferred("),
        "sys_execv_with_frame (x86-64)": body(handlers, "fn sys_execv_with_frame("),
    }


class LifecycleRecords(unittest.TestCase):
    def test_lifecycle_paths_write_no_synchronous_record(self):
        found = []
        for name, text in lifecycle_bodies().items():
            for writer in SYNCHRONOUS:
                if writer in text:
                    found.append(f"{name}: {writer}")
        self.assertEqual(found, [], "synchronous serial or console records on a lifecycle path")

    def test_records_tests_and_gates_read_are_kept(self):
        bodies = lifecycle_bodies()
        exit_body = bodies["sys_exit_aarch64"]
        # suite_console reads `[syscall] exit(0) pid=N ` from /proc/kmsg.
        self.assertRegex(exit_body, r'serial_line::lifecycle_diagnostic\(format_args!\(\s*"\[syscall\] exit\(\{\}\) pid=\{\} name=\{\}')
        # The strict and production-profile gates read the census on serial.
        self.assertIn("ttbr0::asid_census_due()", exit_body)
        # Fork's breadcrumbs stay available at the debug log level.
        self.assertIn("serial_line::breadcrumb(b'F')", bodies["sys_fork_aarch64"])
        # One census format, shared by the synchronous and the due census.
        ttbr0 = code_only((ROOT / "kernel/src/arch_impl/aarch64/ttbr0.rs").read_text())
        self.assertEqual(len(re.findall(r'"\[TTBR0_ASID_CENSUS:', ttbr0)), 1)


if __name__ == "__main__":
    unittest.main()
