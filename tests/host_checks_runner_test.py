"""Behaviour of scripts/host-checks.py: discovery, diagnostics, scheduling, reruns and the report."""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
from unittest.mock import patch
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# The driver asks scripts/breenix-cc for its tool directory; mocks of
# subprocess.run hand that one call to the real run.
REAL_RUN = subprocess.run
RUNNER = ROOT / "scripts/host-checks.py"


def load_runner():
    spec = importlib.util.spec_from_file_location("host_checks", RUNNER)
    module = importlib.util.module_from_spec(spec)
    sys.modules["host_checks"] = module
    spec.loader.exec_module(module)
    return module


hc = load_runner()


class HostSafetyTests(unittest.TestCase):
    def test_root_tests_and_members_go_through_the_guard(self):
        checks, _ = hc.discover(ROOT)
        commands = {c.id: c.argv for c in checks}
        for check in ("rust-root-units:libsmb", "rust-root-units:smbfs",
                      "rust-root-tests:ui_captures", "rust-root-tests:bfontpicker_save"):
            self.assertEqual(commands[check][:3], ["python3", "scripts/host_safety.py", "test"])

    def test_only_examples_and_tests_include_dev_edges(self):
        safety = self.safety
        for action, args, dev in [
            ("run", ["--example", "demo"], True), ("run", ["--example=demo"], True),
            ("test", ["--lib"], True), ("run", ["--bin", "main", "--", "--example"], False)
        ]:
            with (patch.object(sys, "platform", "darwin"),
                  patch.object(safety, "native_target", return_value="aarch64-apple-darwin"),
                  patch.object(safety, "linked", return_value=False) as tree,
                  patch.object(os, "execvp", side_effect=SystemExit)):
                with self.assertRaises(SystemExit):
                    safety.cargo(action, ["-p", "fixture", *args])
                tree.assert_called_once_with("aarch64-apple-darwin", ["-p", "fixture"], tests=dev)

    def test_root_test_requires_matching_compiler_evidence(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(os, "execv") as execute:
            exe = Path(temp) / "fixture-abc"
            artifact = json.dumps({"reason": "compiler-artifact", "target": {"kind": ["test"]},
                                   "profile": {"test": True}, "executable": str(exe)})
            args = ("aarch64-apple-darwin", ["-p", "breenix", "--test", "fixture"], ["--", "--exact", "x"])
            info = exe.with_suffix(".d")
            with patch.object(subprocess, "check_output", return_value=artifact.encode()):
                info.write_text(f"{exe}: tests/fixture.rs\n")
                with self.assertRaises(ValueError):
                    self.safety.root_test(*args)
                info.write_text(f"{exe}: /deps/libstd-a.rlib /deps/liblibbreenix-b.rlib\n")
                self.safety.root_test(*args)
                execute.assert_not_called()
                info.write_text(f"{exe}: /deps/libstd-a.rlib\n")
                exe.write_text(
                    '#!/bin/sh\n'
                    'test "$CARGO_MANIFEST_DIR" = "$PWD" && test "$CARGO_PKG_NAME" = breenix\n'
                )
                exe.chmod(0o755)
                execute.side_effect = lambda path, argv: subprocess.run(argv, executable=path, cwd=ROOT, check=True)
                with patch.dict(os.environ, CARGO_MANIFEST_DIR="other", CARGO_PKG_NAME="other"):
                    self.safety.root_test(*args)
                execute.assert_called_once_with(exe, [str(exe), "--exact", "x"])

    def test_portable_closures(self):
        for target in ("aarch64-apple-darwin", "x86_64-unknown-freebsd"):
            for name in ("bu-sys", "cat", "cp", "sort"):
                self.assertFalse(self.safety.linked(target, [
                    "--manifest-path", str(ROOT / "userland/Cargo.toml"), "-p", name
                ], tests=True), (name, target))

    def test_core_closures(self):
        self.safety.main("check-core")

    def test_linux_only_edge_refused(self):
        def linux_only(target, selection, *, tests):
            self.assertTrue(tests)
            for name in ("bu-sys", "cat", "cp", "sort"):
                self.assertIn(name, selection)
            return target == "aarch64-unknown-linux-musl"

        with patch.object(self.safety, "linked", side_effect=linux_only):
            with self.assertRaisesRegex(ValueError, "aarch64-unknown-linux-musl.*libbreenix"):
                self.safety.main("check-core")

    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location("host_safety", ROOT / "scripts/host_safety.py")
        cls.safety = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.safety)

    def test_inventory_keeps_package_selection_and_test_flags(self):
        checks, _ = hc.discover(ROOT)
        by_id = {c.id: c for c in checks}
        for name in ("clear", "cat", "top"):
            check = by_id[f"rust-userland:{name}"]
            self.assertEqual(check.cwd, "userland")
            self.assertEqual(check.argv, ["python3", "../scripts/host_safety.py", "test", "-p", name])
        library = by_id["rust-crates:libs/libbreenix"]
        self.assertEqual(library.argv, [
            "python3", "scripts/host_safety.py", "test", "--manifest-path",
            "libs/libbreenix/Cargo.toml", "--features", "std", "--", "--show-output"])
        self.assertEqual(library.env["BREENIX_PREMERGE"], "1")

    def test_a_test_that_reads_wonderland_tools_runs_in_the_wonderland_group(self):
        # DEV-615(3): coverage_table_is_current reads tools/breplay, which only Wonderland has.
        checks, _ = hc.discover(ROOT)
        by_id = {c.id: c for c in checks}
        self.assertEqual(by_id["rust-userland:battery"].argv, [
            "python3", "../scripts/host_safety.py", "test", "-p", "battery",
            "--", "--exact", "--skip", "coverage_table_is_current"])
        moved = by_id["wonderland:battery-coverage"]
        self.assertEqual(moved.argv, ["python3", "scripts/wonderland-tree.py", "run", "battery-coverage"])
        self.assertEqual(moved.cwd, ".")

    def test_target_closure_and_cargo_failure(self):
        safety = self.safety
        manifest = ["--manifest-path", str(ROOT / "userland/Cargo.toml")]
        for target in ("aarch64-apple-darwin", "x86_64-unknown-freebsd"):
            self.assertFalse(safety.linked(target, [*manifest, "-p", "clear"]))
            self.assertTrue(safety.linked(target, [*manifest, "-p", "btest"]))
        with patch.object(subprocess, "check_output", side_effect=subprocess.CalledProcessError(1, "cargo")):
            with self.assertRaises(subprocess.CalledProcessError):
                safety.linked(target, [*manifest, "-p", "clear"])

    def test_cross_build_cannot_fall_through_to_native_execution(self):
        safety = self.safety
        pin = "sha256:" + "a" * 64
        args = ["--manifest-path", "libs/libbreenix/Cargo.toml", "--features", "std", "--", "--show-output"]
        with (patch.object(sys, "platform", "darwin"), patch.dict(os.environ),
              patch.object(safety, "native_target", return_value="aarch64-apple-darwin"),
              patch.object(safety, "linux_image", return_value=(pin, "aarch64-unknown-linux-musl")),
              patch.object(subprocess, "check_output", return_value=b"libbreenix v0.1.0\n"),
              patch.object(subprocess, "run") as build, patch.object(os, "execvp") as execute):
            build.side_effect = subprocess.CalledProcessError(101, "cargo")
            with self.assertRaises(subprocess.CalledProcessError):
                safety.cargo("test", args)
            execute.assert_not_called()
            build.side_effect = None
            safety.cargo("test", args)
            self.assertTrue(build.call_args.kwargs["check"])
            self.assertIn("--no-run", build.call_args.args[0])
            argv = execute.call_args.args[1]
            self.assertEqual(argv[-len(args):], args)
            self.assertIn("aarch64-unknown-linux-musl", argv)
            self.assertIn(pin, argv[argv.index("--config") + 1])
            safety.linux_runner(pin, ROOT / "target/test", "--show-output")
            docker = execute.call_args.args[1]
            self.assertEqual(docker[:2], ["docker", "run"])
            for flag in ("--network=none", "--read-only", "--pull=never", pin, "--show-output"):
                self.assertIn(flag, docker)


class PythonKindTests(unittest.TestCase):
    def kind(self, source):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "case.py"
            path.write_text(textwrap.dedent(source))
            return hc.python_kind(path)

    def test_entry_point_wins(self):
        self.assertEqual(self.kind("import unittest\nclass T(unittest.TestCase): pass\nif __name__ == '__main__':\n    unittest.main()\n"), "main")

    def test_test_case_without_entry_point_runs_under_unittest(self):
        self.assertEqual(self.kind("import unittest\nclass T(unittest.TestCase):\n    def test_x(self): pass\n"), "unittest")

    def test_bare_test_functions_run_under_pytest(self):
        self.assertEqual(self.kind("def test_x():\n    assert True\n"), "pytest")

    def test_top_level_code_is_a_script(self):
        self.assertEqual(self.kind("assert 1 + 1 == 2\n"), "script")

    def test_command_for_each_kind(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "tests").mkdir()
            (root / "tests/a.py").write_text("def test_x():\n    pass\n")
            check = hc.python_check(root, "python-tests", root / "tests/a.py")
            self.assertEqual(check.argv, ["python3", "-m", "pytest", "-q", "tests/a.py"])
            self.assertEqual(check.id, "python-tests:tests/a.py")

    def test_a_check_that_runs_miri_is_exclusive(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "tests").mkdir()
            (root / "tests/m.py").write_text(
                "import subprocess\nsubprocess.run([\"cargo\", \"miri\", \"test\", \"x\"], check=True)\n")
            (root / "tests/p.py").write_text("import subprocess\nsubprocess.run([\"cargo\", \"test\"], check=True)\n")
            self.assertTrue(hc.python_check(root, "python-tests", root / "tests/m.py").exclusive)
            self.assertFalse(hc.python_check(root, "python-tests", root / "tests/p.py").exclusive)
        rustiness = hc.python_check(ROOT, "python-tests", ROOT / "tests/rustiness_regressions_test.py")
        self.assertTrue(rustiness.exclusive)

    def test_breenfs_stack_check_serializes_arm64_kernel_builds(self):
        stack = hc.python_check(ROOT, "python-tests", ROOT / "tests/arm64_breenfs_boot_stack_test.py")
        self.assertEqual(stack.lock, "cargo:kernel-arm64")

    def test_python_checks_share_their_cargo_target_lock(self):
        for crate, names in {
            "tools/vfs-host-tests": ("breenfs_unmount_host", "persistent_namespace_host"),
            "tools/ext2-host-tests": ("ext2_mount_data_io_test", "ext2_create_io_test"),
            "tools/gpu-host-tests": ("gpu_native_fence_test", "gt710_bar_flush_test"),
            "tools/ui-host-tests": ("ui_capture_test", "guskit_layout_test"),
            "tools/breenfs": ("metal_persistent_test", "suite_verdict_test"),
            "root": ("console_reply_lock_test",),
        }.items():
            for name in names:
                with self.subTest(name=name):
                    check = hc.python_check(ROOT, "python-tests", ROOT / "tests" / f"{name}.py")
                    self.assertIn(f"cargo:{crate}", check.locks)
        frames = hc.python_check(ROOT, "python-tests", ROOT / "tests/ui_stored_frames_test.py")
        self.assertCountEqual(frames.locks, ["cargo:tools/ui-host-tests", "cargo:tools/gfx-refgen"])

    def test_timed_port_checks_run_exclusively(self):
        for name in ("boot_interactive_qmp_test.py", "cxx_runtime_test.py"):
            with self.subTest(name=name):
                check = hc.python_check(ROOT, "python-tests", ROOT / "tests" / name)
                self.assertTrue(check.exclusive)


class DiagnosticTests(unittest.TestCase):
    def test_rust_error_before_cargo_summary(self):
        log = "   Compiling x\nerror[E0425]: cannot find function `f` in this scope\n --> a.rs:1\nerror: could not compile `x`\n"
        self.assertEqual(hc.first_diagnostic(log), "error[E0425]: cannot find function `f` in this scope")

    def test_panic_carries_its_message(self):
        log = "running 1 test\nthread 'a::b' panicked at src/a.rs:9:5:\nassertion `left == right` failed\n"
        self.assertEqual(hc.first_diagnostic(log), "panicked at src/a.rs:9:5: assertion `left == right` failed")

    def test_python_exception(self):
        log = "Traceback (most recent call last):\n  File \"x.py\", line 3\nAssertionError: 1 != 0\n"
        self.assertEqual(hc.first_diagnostic(log), "AssertionError: 1 != 0")

    def test_failed_test_name_and_signal_beat_cargo_summary(self):
        log = ("test a::ok ... ok\ntest a::stroke ... FAILED\nerror: test failed, to rerun pass `--test g`\n\n"
               "Caused by:\n  process didn't exit successfully: `target/debug/deps/g-1` (signal: 12, SIGSYS: bad system call)\n")
        self.assertEqual(hc.first_diagnostic(log), "test a::stroke ... FAILED (signal: 12, SIGSYS: bad system call)")

    def test_failed_cases_from_cargo_unittest_and_pytest(self):
        log = ("test a::one ... ok\ntest a::two ... FAILED\ntest b::three ... FAILED\n"
               "FAIL: test_x (pkg.mod.Case.test_x)\nERROR: test_y (pkg.mod.Case.test_y)\n"
               "FAILED tests/t.py::test_z - AssertionError\ntest a::two ... FAILED\n")
        self.assertEqual(hc.failed_cases(log), ["a::two", "b::three", "pkg.mod.Case.test_x", "pkg.mod.Case.test_y",
                                                "tests/t.py::test_z"])

    def test_falls_back_to_last_line(self):
        self.assertEqual(hc.first_diagnostic("$ cmd\nsomething odd\n"), "something odd")

    def test_cargo_stage(self):
        check = hc.Check(id="g:x", group="g", argv=["cargo", "test"])
        self.assertEqual(hc.failure_stage(check, "error[E0432]: unresolved import\n"), "build")
        self.assertEqual(hc.failure_stage(check, "test result: FAILED. 1 passed; 1 failed\n"), "test")
        self.assertEqual(hc.failure_stage(hc.Check(id="g:y", group="g", argv=["python3"]), "error[E1]: x"), "")
        panic = "thread 'a' panicked at t.rs:1:1:\nboom\nerror: test failed, to rerun pass `--test t`\n"
        self.assertEqual(hc.failure_stage(check, panic), "test")
        wrapped = hc.Check(id="g:x", group="g", argv=["python3", "scripts/host_safety.py", "test"])
        self.assertEqual(hc.failure_stage(wrapped, panic + "error: 1 target failed:\n"), "test")

    def test_report_rederives_the_diagnostic_from_the_log(self):
        with tempfile.TemporaryDirectory() as directory:
            check = hc.Check(id="g:x", group="python-tests", argv=["cargo", "test"])
            log, data = hc.record_paths(directory, check)
            log.parent.mkdir(parents=True)
            log.write_text("$ cargo test\nthread 'a' panicked at t.rs:1:1:\nboom\nerror: test failed, to rerun\n")
            data.write_text(json.dumps({"id": "g:x", "status": "fail", "exit": 101, "stage": "build", "diagnostic": "stale"}))
            record = hc.load_records(directory, [check])["g:x"]
        self.assertEqual((record["stage"], record["diagnostic"]), ("test", "panicked at t.rs:1:1: boom"))

    def test_kernel_warnings_ignore_cargo_notes(self):
        log = "warning: unused import: `x`\nwarning: build failed, waiting for other jobs to finish...\nwarning: unused import: `x`\n"
        self.assertEqual(hc.warnings_in(log), ["warning: unused import: `x`"])


class SchedulingTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.results = self.root / "results"
        (self.root / "sleep.py").write_text("import sys, time\ntime.sleep(float(sys.argv[1]))\nsys.exit(int(sys.argv[2]))\n")

    def tearDown(self):
        self.temp.cleanup()

    def sleeper(self, name, seconds=0.4, code=0, lock=None, after=(), timeout=60, exclusive=False):
        return hc.Check(id=f"g:{name}", group="g", argv=[sys.executable, "sleep.py", str(seconds), str(code)],
                        lock=lock, after=list(after), timeout=timeout, exclusive=exclusive)

    def test_an_exclusive_check_runs_alone(self):
        # The exclusive check comes first in discovery order and a later check depends on it:
        # it overlaps no other check, and its dependent still runs.
        checks = [self.sleeper("alone", seconds=0.3, exclusive=True), self.sleeper("a"), self.sleeper("b"),
                  self.sleeper("c", lock="x"), self.sleeper("d", lock="x"), self.sleeper("after", after=["g:alone"])]
        records = hc.run_checks(checks, self.root, self.results, jobs=4)
        alone = records["g:alone"]
        for record in records.values():
            if record["id"] != "g:alone":
                self.assertTrue(record["ended"] <= alone["started"] or alone["ended"] <= record["started"],
                                f"{record['id']} overlaps the exclusive check")
        self.assertGreaterEqual(records["g:after"]["started"], alone["ended"])
        self.assertEqual({r["status"] for r in records.values()}, {"pass"})

    def test_a_shared_lock_never_overlaps_and_jobs_bound_concurrency(self):
        checks = [self.sleeper("a", lock="x"), self.sleeper("b", lock="x"), self.sleeper("c"), self.sleeper("d"), self.sleeper("e")]
        records = hc.run_checks(checks, self.root, self.results, jobs=2)
        a, b = records["g:a"], records["g:b"]
        self.assertTrue(a["ended"] <= b["started"] or b["ended"] <= a["started"])
        spans = [(r["started"], r["ended"]) for r in records.values()]
        for start, _ in spans:
            self.assertLessEqual(sum(1 for s, e in spans if s <= start < e), 2)

    def test_the_longest_serial_chain_starts_first(self):
        checks = [self.sleeper("free", seconds=0.1), self.sleeper("chain1", seconds=0.1, lock="x"),
                  self.sleeper("chain2", seconds=0.1, lock="x")]
        records = hc.run_checks(checks, self.root, self.results, jobs=1)
        order = [r["id"] for r in sorted(records.values(), key=lambda r: r["started"])]
        self.assertEqual(order[0], "g:chain1")

    def test_dependency_runs_first_and_status_is_recorded(self):
        checks = [self.sleeper("late", after=["g:early"]), self.sleeper("early", code=3)]
        records = hc.run_checks(checks, self.root, self.results, jobs=4)
        self.assertGreaterEqual(records["g:late"]["started"], records["g:early"]["ended"])
        self.assertEqual(records["g:early"]["status"], "fail")
        self.assertEqual(records["g:early"]["exit"], 3)
        log, data = hc.record_paths(self.results, checks[1])
        self.assertTrue(log.read_text().startswith("$ "))
        self.assertEqual(json.loads(data.read_text())["status"], "fail")

    def test_timeout_stops_the_whole_process_group(self):
        (self.root / "spawn.py").write_text(textwrap.dedent("""
            import subprocess, sys, time
            child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])
            open('child.pid', 'w').write(str(child.pid))
            time.sleep(60)
        """))
        check = hc.Check(id="g:hang", group="g", argv=[sys.executable, "spawn.py"], timeout=2)
        record = hc.run_checks([check], self.root, self.results, jobs=1)["g:hang"]
        self.assertEqual(record["status"], "timeout")
        pid = int((self.root / "child.pid").read_text())
        deadline = time.time() + 10
        while time.time() < deadline:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            time.sleep(0.1)
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_guard_refuses_boots_and_remote_hosts(self):
        checks = [hc.Check(id="g:qemu", group="g", argv=["qemu-system-aarch64", "-M", "virt"]),
                  hc.Check(id="g:ssh", group="g", argv=["ssh", "example.invalid", "true"])]
        records = hc.run_checks(checks, self.root, self.results, jobs=2)
        self.assertEqual({r["exit"] for r in records.values()}, {97})
        guard = (self.results / "guard.log").read_text()
        self.assertIn("g:qemu\tqemu-system-aarch64\t-M virt", guard)
        self.assertIn("g:ssh\tssh\texample.invalid true", guard)

    def test_a_declared_qemu_image_check_alone_passes_the_guard(self):
        # A stand-in QEMU on the original PATH: the allowed check reaches it, others are refused.
        tools = self.root / "tools"
        tools.mkdir()
        fake = tools / "qemu-system-aarch64"
        fake.write_text("#!/bin/sh\necho ran-qemu \"$@\"\n")
        fake.chmod(0o755)
        image = ['qemu-system-aarch64', '-M', 'virt,virtualization=on', '-accel', 'tcg',
                 '-cpu', 'max', '-m', '128M', '-nodefaults', '-no-user-config', '-nic', 'none',
                 '-display', 'none', '-serial', 'null', '-monitor', 'none',
                 '-semihosting-config', 'enable=on,target=native', '-kernel', 'image.elf']
        probe = [sys.executable, "-c", f"import subprocess, sys; sys.exit(subprocess.call({image!r}))"]
        checks = [hc.Check(id="q:image", group="qemu-images", argv=probe, guard_allow=("qemu-system-aarch64",)),
                  hc.Check(id="g:other", group="g", argv=probe),
                  hc.Check(id="q:disk", group="qemu-images", argv=[sys.executable, "-c",
                           f"import subprocess, sys; sys.exit(subprocess.call({image + ['-drive', 'file=fixture.img']!r}))"],
                           guard_allow=("qemu-system-aarch64",)),
                  hc.Check(id="q:descendant", group="qemu-images", argv=[sys.executable, "-c",
                           f"import subprocess, sys; sys.exit(subprocess.call({probe!r}))"],
                           guard_allow=("qemu-system-aarch64",)),
                  hc.Check(id="q:x86", group="qemu-images", argv=[sys.executable, "-c",
                           "import subprocess; subprocess.run(['qemu-system-x86_64'], check=True)"],
                           guard_allow=("qemu-system-aarch64",))]
        with patch.dict(os.environ, PATH=f"{tools}:{os.environ['PATH']}"):
            records = hc.run_checks(checks, self.root, self.results, jobs=1)
        self.assertEqual(records["q:image"]["status"], "pass")
        self.assertIn("ran-qemu -M virt", hc.record_paths(self.results, checks[0])[0].read_text())
        self.assertEqual(records["g:other"]["status"], "fail")
        self.assertEqual(records["q:x86"]["status"], "fail")
        guard = (self.results / "guard.log").read_text()
        self.assertIn("g:other\tqemu-system-aarch64\t-M virt", guard)
        self.assertEqual(records["q:disk"]["exit"], 97)
        self.assertEqual(records["q:descendant"]["exit"], 97)
        self.assertIn("q:x86\tqemu-system-x86_64", guard)
        self.assertNotIn("q:image", guard)

    def test_a_full_run_reports_only_its_own_checks(self):
        hc.record_environment(self.results, {"head": "first"}, selective=False, ids=["g:old"])
        hc.run_checks([self.sleeper("old", seconds=0, code=1)], self.root, self.results, jobs=1)
        hc.record_environment(self.results, {"head": "second"}, selective=True, ids=["g:old"])
        hc.record_environment(self.results, {"head": "second"}, selective=False, ids=["g:new"])
        hc.run_checks([self.sleeper("new", seconds=0)], self.root, self.results, jobs=1)
        self.assertEqual(set(hc.load_records(self.results)), {"g:new"})
        self.assertFalse((self.results / "reruns.jsonl").exists())


class SelectionAndReportTests(unittest.TestCase):
    def checks(self):
        return [hc.Check(id="a:one", group="python-tests", argv=["x"]),
                hc.Check(id="a:two", group="python-tests", argv=["x"], after=["b:prep"]),
                hc.Check(id="b:prep", group="inputs", argv=["x"]),
                hc.Check(id="k:boot_tests", group="kernel-arm64", argv=["cargo"], note="gate.sh")]

    def records(self, directory):
        records = {"a:one": "pass", "a:two": "fail", "b:prep": "pass", "k:boot_tests": "fail"}
        for check in self.checks():
            log, data = hc.record_paths(directory, check)
            data.parent.mkdir(parents=True, exist_ok=True)
            status = records[check.id]
            data.write_text(json.dumps({"id": check.id, "status": status, "exit": 0 if status == "pass" else 101,
                                        "diagnostic": "error[E0425]: boom" if status != "pass" else "",
                                        "stage": "build", "warnings": ["warning: unused"], "seconds": 1}))

    def test_group_check_failed_and_dependency_selection(self):
        checks = self.checks()
        self.assertEqual([c.id for c in hc.select(checks, groups=["inputs"])], ["b:prep"])
        self.assertEqual([c.id for c in hc.select(checks, ids=["a:two"], with_deps=True)], ["a:two", "b:prep"])
        image = hc.Check(id="q:image", group="qemu-images", argv=["x"])
        self.assertNotIn("q:image", [c.id for c in hc.select(checks + [image])])
        self.assertEqual([c.id for c in hc.select(checks + [image], groups=["qemu-images"])], ["q:image"])
        self.assertEqual([c.id for c in hc.select(checks + [image], ids=["q:image"])], ["q:image"])
        with tempfile.TemporaryDirectory() as directory:
            self.records(directory)
            self.assertEqual([c.id for c in hc.select(checks, failed_only=True, results=directory)], ["a:two", "k:boot_tests"])

    def test_report_counts_failures_and_profiles(self):
        with tempfile.TemporaryDirectory() as directory:
            self.records(directory)
            report = hc.build_report(self.checks(), [("python-tests", "tests/x.py", "helper")],
                                     hc.load_records(directory), {"head": "abc"})
        self.assertIn("| python-tests | 2 | 1 | 1 | 0 | 0 | 0 | 1 |", report)
        # Quoted tool output sits in a fenced block, which claim-lint does not read as claims.
        self.assertIn("```text\ntwo  exit 101  build\n    error[E0425]: boom\n```", report)
        self.assertIn("| `boot_tests` | 101 | 1 | 1 | gate.sh |", report)
        self.assertIn("| python-tests | `tests/x.py` | helper |", report)

    def test_pollution_is_what_the_run_added_outside_target(self):
        before = [" M kept.lock", "?? old.txt"]
        after = [" M kept.lock", "?? old.txt", "?? libs/x/Cargo.lock", " M libs/y/Cargo.lock", "?? target/z"]
        self.assertEqual(hc.new_pollution(before, after), ["?? libs/x/Cargo.lock", " M libs/y/Cargo.lock"])

    def test_a_rerun_keeps_the_full_run_environment(self):
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory)
            hc.record_environment(results, {"head": "full", "jobs": 10}, selective=False, ids=["a", "b"])
            hc.record_environment(results, {"head": "later", "jobs": 1}, selective=True, ids=["b"])
            self.assertEqual(json.loads((results / "environment.json").read_text())["head"], "full")
            reruns = [json.loads(line) for line in (results / "reruns.jsonl").read_text().splitlines()]
            self.assertEqual([(r["head"], r["checks"]) for r in reruns], [("later", ["b"])])
            report = hc.build_report([], [], {}, {"head": "full"}, reruns=reruns)
        self.assertIn("`later`", report)

    def test_a_record_whose_check_left_the_tree_still_counts(self):
        checks = [hc.Check(id="python-tests:a", group="python-tests", argv=["x"])]
        records = {"python-tests:a": {"id": "python-tests:a", "group": "python-tests", "status": "pass"},
                   "python-tests:gone": {"id": "python-tests:gone", "group": "python-tests", "status": "pass", "counted": True}}
        report = hc.build_report(checks, [], records, {"head": "h"})
        self.assertIn("| python-tests | 2 | 2 | 0 | 0 | 0 | 0 | 0 |", report)
        self.assertIn("`python-tests:gone`", report)

    def test_splice_replaces_only_the_generated_section(self):
        document = "intro\n\n" + hc.BEGIN + "\nold\n" + hc.END + "\nafter\n"
        once = hc.splice(document, "new\n")
        self.assertEqual(once, "intro\n\n" + hc.BEGIN + "\n\nnew\n\n" + hc.END + "\nafter\n")
        self.assertEqual(hc.splice(once, "new\n"), once)


class TrackedFilesTests(unittest.TestCase):
    def test_discovery_ignores_untracked_trees(self):
        import subprocess
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            for name in ("tools/kept/Cargo.toml", "tools/scratch/Cargo.toml"):
                (root / name).parent.mkdir(parents=True)
                (root / name).write_text("[package]\nname='x'\n")
            subprocess.run(["git", "-C", str(root), "add", "tools/kept/Cargo.toml"], check=True)
            found = [p.relative_to(root).as_posix() for p in hc._walk(root, "tools", "Cargo.toml")]
        self.assertEqual(found, ["tools/kept/Cargo.toml"])


class CrateFeatureTests(unittest.TestCase):
    def test_tests_required_features_are_enabled(self):
        with tempfile.TemporaryDirectory() as directory:
            crate = Path(directory)
            (crate / "Cargo.toml").write_text(
                "[package]\nname='x'\n[features]\nstd=[]\nextra=[]\n"
                "[[test]]\nname='a'\npath='a.rs'\nrequired-features=['std']\n"
                "[[test]]\nname='b'\npath='b.rs'\nrequired-features=['std','extra']\n")
            self.assertEqual(hc.test_features(crate), ["extra", "std"])
            (crate / "Cargo.toml").write_text("[package]\nname='x'\n")
            self.assertEqual(hc.test_features(crate), [])


class Arm64InputTests(unittest.TestCase):
    def test_program_build_uses_the_archive_staged_by_the_driver(self):
        path = ROOT / "toolchain/tests/host-check.py"
        spec = importlib.util.spec_from_file_location("host_input_driver", path)
        driver = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(driver)

        with tempfile.TemporaryDirectory() as directory:
            programs = Path(directory)
            archive = programs / "isolated-libc" / "libc.a"

            cargo_archives = []

            def run(command, **kwargs):
                if Path(command[0]).name == "cargo":
                    cargo_archives.append(kwargs["env"].get("BREENIX_LIBC_ARCHIVE"))
                return driver.subprocess.CompletedProcess(command, 0)

            with (
                patch.object(driver, "existing"),
                patch.object(driver, "build_libc", return_value=archive),
                patch.object(driver, "llvm_tools", return_value=(programs / "clang", programs / "ld.lld")),
                patch.object(driver.subprocess, "run", side_effect=run),
                patch.object(driver.shutil, "copyfile"),
                patch.object(Path, "replace"),
                patch.dict(os.environ, {"BREENIX_LIBC_ARCHIVE": str(programs / "other-libc.a")}),
            ):
                driver.arm64_test_programs(programs)

            self.assertEqual(cargo_archives, [str(archive)])

    def test_the_checkout_libc_is_built_and_cleaned_under_the_userspace_lock(self):
        # boot-interactive.sh hands build-toolchain.sh the checkout's own libc.a, which
        # it copies under build.sh's lock; the driver's writes there must hold it too.
        import fcntl
        path = ROOT / "toolchain/tests/host-check.py"
        spec = importlib.util.spec_from_file_location("host_input_driver_lock", path)
        driver = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(driver)

        with tempfile.TemporaryDirectory() as directory:
            lock = Path(directory) / "userspace-build.lock"
            held = []

            def run(command, **kwargs):
                if Path(str(command[0])).name == "breenix-cc":
                    return REAL_RUN(command, **kwargs)
                probe = os.open(lock, os.O_RDWR | os.O_CREAT, 0o600)
                try:
                    fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    held.append((Path(str(command[0])).name, False))
                except BlockingIOError:
                    held.append((Path(str(command[0])).name, True))
                finally:
                    os.close(probe)
                return driver.subprocess.CompletedProcess(command, 0)

            env = {k: v for k, v in os.environ.items() if k != "BREENIX_USERSPACE_BUILD_LOCK"}
            env["BREENIX_CC_CLANG"] = "/bin/sh"
            with (
                patch.object(driver, "USERSPACE_BUILD_LOCK", lock),
                patch.object(driver, "llvm_tools", return_value=(Path(directory) / "clang", None)),
                patch.object(driver.subprocess, "run", side_effect=run),
                patch.dict(os.environ, env, clear=True),
            ):
                driver.build_libc("aarch64-breenix")
                driver.build_libc("aarch64-breenix", target_dir=Path(directory) / "private")

        python = Path(sys.executable).name
        self.assertEqual(held, [("cargo", True), (python, True), ("cargo", False)])

    def test_a_lock_inherited_through_a_symlinked_checkout_is_not_taken_again(self):
        # build-lock.py exports the path as given; the driver resolves its checkout.
        # A second flock on the same file from this process would wait on itself.
        import fcntl
        path = ROOT / "toolchain/tests/host-check.py"
        spec = importlib.util.spec_from_file_location("host_input_driver_alias", path)
        driver = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(driver)

        with tempfile.TemporaryDirectory() as directory:
            real = Path(directory) / "repo"
            (real / "target").mkdir(parents=True)
            alias = Path(directory) / "alias"
            alias.symlink_to(real)
            lock = real / "target/userspace-build.lock"
            holder = os.open(alias / "target/userspace-build.lock", os.O_RDWR | os.O_CREAT, 0o600)
            fcntl.flock(holder, fcntl.LOCK_EX | fcntl.LOCK_NB)
            real_flock = fcntl.flock
            commands = []

            def run(command, **kwargs):
                if Path(str(command[0])).name == "breenix-cc":
                    return REAL_RUN(command, **kwargs)
                commands.append(Path(str(command[0])).name)
                return driver.subprocess.CompletedProcess(command, 0)

            try:
                with (
                    patch.object(driver, "USERSPACE_BUILD_LOCK", lock),
                    patch.object(driver, "llvm_tools",
                                 return_value=(Path(directory) / "clang", Path(directory) / "ld.lld")),
                    patch.object(driver.subprocess, "run", side_effect=run),
                    # A wait here is the deadlock: fail instead of blocking.
                    patch.object(driver.fcntl, "flock",
                                 side_effect=lambda fd, op: real_flock(fd, op | fcntl.LOCK_NB)),
                    patch.dict(os.environ, {"BREENIX_CC_CLANG": "/bin/sh",
                                            "BREENIX_USERSPACE_BUILD_LOCK":
                                            str(alias / "target/userspace-build.lock")}),
                ):
                    driver.build_libc("aarch64-breenix")
            finally:
                os.close(holder)

        self.assertEqual(commands, ["cargo", Path(sys.executable).name])

    def test_the_checkout_libc_is_cleaned_with_build_sh_tools_not_llvm_clang(self):
        # LLVM_CLANG may name a Clang with no llvm-ar beside it (Apple's /usr/bin/clang);
        # build.sh cleans this archive with breenix-cc's tool directory.
        path = ROOT / "toolchain/tests/host-check.py"
        spec = importlib.util.spec_from_file_location("host_input_driver_tools", path)
        driver = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(driver)

        with tempfile.TemporaryDirectory() as directory:
            tools = Path(directory) / "llvm/bin"
            tools.mkdir(parents=True)
            shim = tools / "clang"
            shim.write_text("#!/bin/sh\n[ \"$1\" = -print-resource-dir ] && echo /nonexistent\n")
            shim.chmod(0o755)
            cleaned = []

            def run(command, **kwargs):
                if Path(str(command[0])).name == "breenix-cc":
                    return REAL_RUN(command, **kwargs)
                if Path(str(command[0])).name != "cargo":
                    cleaned.append(Path(command[command.index("--tool-dir") + 1]))
                return driver.subprocess.CompletedProcess(command, 0)

            with (
                patch.object(driver, "USERSPACE_BUILD_LOCK", Path(directory) / "u.lock"),
                patch.object(driver, "llvm_tools",
                             return_value=(Path("/usr/bin/clang"), Path(directory) / "ld.lld")),
                patch.object(driver.subprocess, "run", side_effect=run),
                patch.dict(os.environ, {"BREENIX_CC_CLANG": str(shim),
                                        "LLVM_CLANG": "/usr/bin/clang"}),
            ):
                os.environ.pop("BREENIX_USERSPACE_BUILD_LOCK", None)
                driver.build_libc("aarch64-breenix")

        self.assertEqual(cleaned, [tools])


class CoverageTests(unittest.TestCase):
    def test_toolchain_checks_receive_staged_reference_inputs(self):
        checks, _ = hc.discover(hc.ROOT)
        checks = {check.id: check for check in checks}
        consumers = {
            **{f"python-toolchain:toolchain/tests/bcc/{name}.py": ("reference-clang",)
               for name in ("c17_corpus", "x87", "varargs")},
            "python-toolchain:toolchain/tests/bcc/interop.py": ("rust-interop",),
            **{f"rust-toolchain:{name}": ("reference-clang",) for name in ("bas", "bcc", "bmake")},
            "rust-toolchain:bld": ("k6", "linker-parity"),
        }
        for check_id, stages in consumers.items():
            with self.subTest(check=check_id):
                check = checks[check_id]
                self.assertIn("port-check", check.argv)
                self.assertTrue(set(stages).issubset(check.argv))
                self.assertTrue({hc.port_stage_id(s) for s in stages}.issubset(check.after))
        self.assertTrue(checks["rust-toolchain:bmake"].exclusive)

    def test_python_group_verifies_staging_without_running_its_builds(self):
        checks, _ = hc.discover(hc.ROOT)
        group = {check.id: check for check in hc.select(checks, groups=["python-tests"])}
        for check in group.values():
            self.assertNotIn("port-stage", check.argv)
        self.assertIn("port-verify", group["python-tests:stage-fork"].argv)
        for name in ("selfhost_mac_receipt", "e6_runtime_test", "toolchain_suite_linker_test"):
            self.assertIn("port-check", group[f"python-tests:tests/{name}.py"].argv)

    def test_python_group_stages_x2_architectures_independently(self):
        checks, _ = hc.discover(hc.ROOT)
        group = {check.id: check for check in hc.select(checks, groups=["python-tests"])}
        x86 = "python-tests:stage-x2-x86_64"
        arm = "python-tests:stage-x2-aarch64"
        self.assertTrue({x86, arm}.issubset(group))
        self.assertNotIn(x86, group[arm].after)
        self.assertNotIn(arm, group[x86].after)
        self.assertTrue({x86, arm}.issubset(group["python-tests:tests/rustc_port_test.py"].after))

    def test_python_group_stages_the_k6_capture_before_consumers(self):
        checks, _ = hc.discover(hc.ROOT)
        group = {check.id: check for check in hc.select(checks, groups=["python-tests"])}
        stage = "python-tests:stage-k6"
        self.assertIn(stage, set(group))
        for name in ("k6_link_record_test", "rust_link_image_stage_test", "rust_link_suite_test"):
            self.assertIn(stage, group[f"python-tests:tests/{name}.py"].after)

    def test_a_feature_a_script_builds_needs_a_profile(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "kernel").mkdir()
            (root / "kernel/Cargo.toml").write_text("[package]\nname='kernel'\n[features]\nzz_named_probe = []\nzz_quiet_probe = []\n")
            (root / "scripts").mkdir()
            (root / "scripts/gate.sh").write_text("cargo build --features boot_tests,zz_named_probe\n")
            self.assertEqual(hc.uncovered_features(root), ["zz_named_probe"])

    def test_every_scripted_kernel_feature_has_a_profile(self):
        self.assertEqual(hc.uncovered_features(ROOT), [])

    def test_discovery_reaches_every_group(self):
        checks, exclusions = hc.discover(ROOT)
        groups = {c.group for c in checks}
        self.assertEqual(groups, set(hc.GROUPS))
        ids = {c.id for c in checks}
        self.assertEqual(len(ids), len(checks))
        for expected in ("kernel-arm64:boot_tests,capture_selftest", "kernel-x86:xhci_fault_inject",
                         "kernel-arm64:boot_tests,percpu_stack_custody_oracle", "kernel-x86:disable_x86_prod_init",
                         "kernel-x86:kthread_stress_test", "kernel-x86:vmnet", "kernel-arm64:gpu_fault_acceptance",
                         "rust-crates:tests/serial_rx_host", "rust-toolchain:bcc", "rust-userland:sshd",
                         "python-scripts:scripts/test_claim_lint.py", "python-sdk:sdk/tests/image_test.py"):
            self.assertIn(expected, ids)
        # The graphics driver runs these crates one test at a time; their work counters are process-wide.
        graphics = next(c for c in checks if c.id == "rust-crates:libs/libgfx-ref")
        self.assertEqual(graphics.argv[-2:], ["--", "--test-threads=1"])
        self.assertIn("libs/libfont", hc.serial_test_crates(ROOT))
        swift = next(c for c in checks if c.id == "swift:tools/breenix-runs")
        self.assertEqual(swift.argv, ["make", "unit-test"])
        # The EL2 handoff check boots a bare-metal image, so it runs only where QEMU is allowed.
        el2 = next(c for c in checks if c.id == "qemu-images:tests/arm64_el2_handoff_test.py")
        self.assertEqual(el2.guard_allow, ("qemu-system-aarch64",))
        self.assertNotIn("python-tests:tests/arm64_el2_handoff_test.py", ids)
        by_id = {c.id: c for c in checks}
        for name in ("effort_target_guard", "x86_qemu_policy"):
            self.assertIn(hc.HOST_TEST_TOOLS, by_id[f"python-tests:tests/{name}_test.py"].after)
        self.assertIn(hc.HOST_TEST_TOOLS, ids)
        excluded = {path for _, path, _ in exclusions}
        for name in ("blob_cache", "egl_init", "renderer"):
            path = f"tests/a3_qemu_{name}_test.py"
            self.assertNotIn(path, excluded)
            self.assertNotIn(f"python-tests:{path}", ids)
        self.assertIn("libs/libbreenix-libc", excluded)
        self.assertNotIn("rust-crates:libs/libbreenix-libc", ids)
        for path in hc.EXCLUDED:
            self.assertTrue((ROOT / path).exists(), f"stale exclusion: {path}")

    def test_discovery_reports_a_present_excluded_fixture(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fixture = root / "fixture.py"
            fixture.touch()
            exclusions = []
            with patch.dict(hc.EXCLUDED, {"fixture.py": "driven by a separate harness"}):
                self.assertEqual(hc._python_group(root, "python-tests", [fixture], exclusions), [])
            self.assertEqual(exclusions, [("python-tests", "fixture.py", "driven by a separate harness")])

    def test_missing_input_is_reported_as_a_skip(self):
        with tempfile.TemporaryDirectory() as directory:
            check = hc.Check(id="python-tests:fixture", group="python-tests",
                             argv=[sys.executable, "-c",
                                   "import sys; print('SKIP: missing fixture.elf'); sys.exit(77)"])
            record = hc.run_one(check, ROOT, directory, dict(os.environ))
            self.assertEqual(record["status"], "skip")
            self.assertEqual(record["diagnostic"], "SKIP: missing fixture.elf")
            report = hc.build_report([check], [], {check.id: record}, {})
            self.assertIn("Skipped checks", report)
            self.assertIn("missing fixture.elf", report)

    def test_case_skip_is_reported_after_unittest_progress(self):
        with tempfile.TemporaryDirectory() as directory:
            check = hc.Check(id="python-tests:fixture", group="python-tests",
                             argv=[sys.executable, "-c", "print('..FSKIP: Case.test_x: missing input')"])
            record = hc.run_one(check, ROOT, directory, dict(os.environ))
            self.assertEqual(record["status"], "pass")
            self.assertEqual(record["skipped_cases"], ["SKIP: Case.test_x: missing input"])


if __name__ == "__main__":
    unittest.main()
