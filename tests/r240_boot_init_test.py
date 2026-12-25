"""Keep disk-backed PID 1 loading out of x86 boot's non-parkable idle context."""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]


class BootInitTest(unittest.TestCase):
    def test_serial_input_observes_tty_selection_after_executor_start(self):
        source = (ROOT / "kernel/src/serial/command.rs").read_text()
        task = source.split("pub async fn serial_command_task()", 1)[1]
        task = task.split("\n}", 1)[0]
        receive = task.index("input.next().await")
        host_keys = task.index("if crate::input::host::armed()", receive)
        route = task.index("crate::tty::push_char_from", host_keys)
        self.assertIn("if TTY_INPUT.load(Ordering::Acquire)", task[host_keys:route],
                      "a byte arriving after the loader selects the TTY must reach it")

    def test_pid1_load_runs_in_a_thread_that_can_wait_for_the_commit_owner(self):
        source = (ROOT / "kernel/src/main.rs").read_text()
        source = re.sub(r"(?m)^\s*//.*$", "", source)
        boot = source.split("fn kernel_main_continue() -> ! {", 1)[1]
        boot = boot.split("fn idle_thread_fn()", 1)[0]
        # TID 1 is idle and holds two brakes until the boot tail. If a commit
        # worker owns slot 0 when the main thread reads, AHCI cannot admit it.
        self.assertNotIn("let mut image = read_x86_production_init()", boot,
                         "boot idle reads the image while the port can be owned")
        # E2.4x (DEV-48): the loader is the boot_storage kernel thread, pinned to
        # the boot CPU at the mounts; boot releases its program phase here.
        spawn = re.search(r"task::kthread::kthread_run_on_cpu\(\s*"
                          r"run_x86_boot_storage,\s*\"boot_storage\",\s*0,?\s*\)", source)
        self.assertIsNotNone(spawn, "submit the loader as a schedulable thread on the boot CPU")
        storage = source.split("fn run_x86_boot_storage() {", 1)[1].split("\n}", 1)[0]
        # The program phase runs at the thread's park::Braked level, so its
        # PID 1 read sleeps on the block wait (#3283 review).
        self.assertIn("braked(run_x86_boot_programs);", storage)
        programs = source.split("fn run_x86_boot_programs() {", 1)[1].split("\n}\n", 1)[0]
        self.assertIn("run_x86_production_init();", programs)
        handoff = re.search(r"release_x86_boot_storage\(\);", boot)
        self.assertIsNotNone(handoff, "boot releases the loader's program phase")
        self.assertLess(handoff.end(), boot.index("CHECKPOINT B: scheduler has_runnable_threads"))
        self.assertEqual(boot[handoff.end():].count("kernel::per_cpu::preemption_release();"), 2)
        loader = source.split("fn run_x86_production_init() {", 1)[1].split("\n}", 1)[0]
        self.assertIn("let mut image = read_x86_production_init();", loader)
        self.assertIn("image = read_default_x86_init();", loader)
        self.assertNotIn("preemption_hold()", loader)
        self.assertNotIn("without_interrupts", loader,
                         "process construction must allow concurrent frame allocation")


if __name__ == "__main__":
    unittest.main()
