# Main host checks, 2026-11-28

This inventory is the output of the standing runner, `scripts/host-checks.py`, run once on main
under ruling DEV-56(2a). It replaces the hand-assembled inventory of #3315. The failures are
triaged into root-cause clusters and fix lanes in
[host-checks-fix-plan-20261128.md](host-checks-fix-plan-20261128.md). Issue #3314 tracks the work.

## The run

- **Tree.** Branch head `7f9baa86`, which is main at `3a4e00cb` plus the runner commits. Those
  commits add `scripts/host-checks.py` and its test and edit no other file. Main moved on during the run, and the branch merges main
  `de567251` for landing. The results describe `3a4e00cb`, not `de567251`.
- **Host.** An Apple Silicon Mac on macOS 27, the pinned nightly Rust (`rustc 1.90.0-nightly
  706f244db`), Python 3.14.6 and Swift 6.4.2, with 10 jobs. The run started at 8:40 AM ET and
  its last check ended at 9:08 AM ET.
- **Reruns.** Two selective reruns followed runner corrections. `swift:tools/breenix-runs` reran
  through its `make unit-test` target, which builds the packaged app its resource test reads; the
  first run used a bare `swift test`. `rust-crates:libs/libbreenix` reran with the `std` feature
  its test targets require. `tests/host_checks_runner_test.py` reran at the corrected runner.
- **Boots.** 0. During the run a PATH guard refused `qemu-system-*` (except `--version`),
  `prlctl`, `vmrun`, `ssh`, `scp`, `sftp`, `gh`, `open`, `osascript`, `vigil-cli` and
  `terminal-notifier`, writing each refusal to `target/host-checks/results/guard.log`, which it
  creates on the first one. The run wrote 0 refusals and left no `guard.log`, so 0 of the 1,416
  checks tried to boot a machine or reach another host through those tools.
- **Leftovers.** 0 of the 1,416 records report a process left in the check's process group.
- **Worktree.** The run left five lockfiles in the worktree, listed at the end of the tables.

## Reproduce it

```sh
scripts/rust-fork.sh sync            # once per worktree: the pinned Rust library
scripts/host-checks.py run --jobs 10 # every check; logs and records in target/host-checks/results
scripts/host-checks.py report --inventory docs/plans/host-checks-inventory-20261128.md
```

`scripts/host-checks.py list` prints each check and its command, and `groups` names the groups.
`run --group G`, `run --check ID` and `run --failed` rerun only those checks and keep the other
records, so the report shows each check's latest run; a selective rerun is listed under the
full run's line. Each check's log is `target/host-checks/results/<group>/<name>.log` beside its
`.json` record. The report re-derives each failure's stage, first diagnostic and failed cases from
its log.

## What the runner covers

The 18 groups, against the gaps DEV-56(1) and the #3315 review named:

| Group | What it runs | New since #3315 |
| --- | --- | --- |
| `inputs` | `rust-fork.sh verify`, then `userspace/programs/build.sh --arch aarch64`, which stages the ARM64 test programs the `boot_tests` kernels include | Yes (was staged by hand) |
| `python-tests` | Each `tests/*.py` and `tests/*/*.py` with an entry point, a `TestCase` or test functions. An entry point runs as `python3 FILE`, a `TestCase` file without one under `unittest`, bare test functions under `pytest`, top-level code as `python3 FILE` | Partly: `tests/*/*.py` |
| `python-scripts` | `scripts/**/test_*.py` and `*_test.py` | Yes |
| `python-toolchain` | The standalone runners in `toolchain/tests`; the 22 a toolchain Cargo test drives with its own inputs, or that are helpers, are listed as not run | Yes |
| `python-userland` | `userland/**/test_*.py` (bbench) | Yes |
| `python-sdk` | `sdk/tests/*.py` | Yes |
| `python-tools` | Fixture harnesses under `tools/` | Yes |
| `shell-tests` | `tests/*.sh` | Yes |
| `rust-root-tests` | Each root-package target, `cargo test -p breenix --test NAME`, after one `cargo build -p breenix --tests --keep-going` | No |
| `rust-root-units` | Each other root-workspace member with tests (xtask, the ABI crates, libvt, libcollab, libsmb, smbfs, libclipboard) | Yes |
| `rust-host-crates` | Each `tools/*-host-tests` crate | No |
| `rust-crates` | Each standalone crate with tests, including libgfx-ref, libbui, breengel, breenish-js, the vendored `libs/libc` bindings, `tools/breenfs`, bsync, bdev, `tests/serial_rx_host`, `tests/persistent_install` and `scripts/metal/efi-stub`; a crate whose `[[test]]` targets require features runs with them | Yes |
| `rust-toolchain` | Each package of the toolchain workspace (bar, bas, bcc, bld, bmake, bnm, bobj, brt, elfcheck) | Yes |
| `rust-userland` | Each package of the userland workspace (bbench, bsshd, btest, bu-case, bu-sys, yes) | Yes |
| `swift` | `tools/breenix-runs` through `make unit-test` | Yes |
| `kernel-x86` | 32 profiles | 12 new |
| `kernel-arm64` | 24 profiles with the LLVM assembler | 8 new |
| `kernel-arm64-bas` | The shipped ARM64 profile with BAS | No |

The kernel profiles are the ones the gate, metal and launch scripts build. The table under each
group names the script. The new ones are `capture_selftest` on both architectures, the
`xhci_fault_inject`, `block_fence_inject`, `server_reboot_fault`, `watchdog_fault_inject`,
BreenFS commit-window, GT 710 clock, core and panic probe profiles from `metal-build`,
`disable_x86_prod_init`, `kthread_stress_test` on both architectures, `vmnet`,
`percpu_stack_custody_oracle`, `resume_pc_foreign_oracle`, `strand_inject_live_outgoing`,
`capture_lockup_oracle`, and `gpu_fault_acceptance` with and without `testing`. The runner refuses
to start if a build script names a kernel feature that no profile builds and that is not listed
as unbuilt with a reason; `tests/host_checks_runner_test.py` checks that the current tree has 0
such features. The kernel declares 73 features; the profiles build 39 of them. The 32 that no script
names (the ret, resume and eret PC oracles, `lr_poison_oracle`, the 8 coreproof mutations, the 4
capture self-test budget mutations, the 3 `test_*` faults, `receipt_drop_test`,
`usb_pointer_replay` and the 4 `force_*` repro knobs) are not built here; the fix plan lists
them for a decision.

Discovery reads only files git tracks, so the Rust library snapshot that `rust-fork.sh sync`
leaves in `rust-fork-hosted/` adds no checks. Checks that share a Cargo target directory hold one
lock and run in series. The kernel profiles build in `target/host-checks/kernel-*`, apart from the
root target directory the root tests use. The runner appends the Homebrew LLVM and
e2fsprogs directories to PATH when present, after the system tools.

### Not run, by rule

- **Clean room (DEV-56(2c)).** `tests/a3_qemu_blob_cache_test.py` and `tests/a3_qemu_egl_init_test.py`
  (f8b48d94) and `tests/a3_qemu_renderer_test.py` (fb129327) read QEMU implementation source and
  headers. DEV-56(2c) removes them. `tests/busybox_diff_test.py` extracts BusyBox's `editors/diff.c`
  from the vendored archive, patches it and splices its text into a host program; that is reading
  BusyBox source, and it waits on the coordinator's ruling (fix plan, decision 15). The other
  BusyBox harnesses only drive build scripts with fake tools or run BusyBox binaries:
  `libc_busybox_build_test.py` and `libc_busybox_install_test.py` run, and the toolchain
  `busybox_sh` runners are driven by their Cargo test.
- **Helpers.** `tests/gt710_synthetic.py`, `tests/vigil_record_fixture.py` and
  `tests/persistent_install/paired_image.py` are imported or driven by other checks.
- **Host libc tests.** `libs/libc/ctest`, `ctest-test` and `libc-test` belong to the vendored
  rust-lang `libc` bindings crate and test the bindings against the host's own C library and
  headers. They test macOS's C library, not Breenix's.
- **The kernel crate.** It has no host target; the kernel profiles build it and the
  `tools/*-host-tests` crates test it.

## Against #3315

The #3315 inventory counted 1,311 commands and 305 failures. This run counts 1,416 checks and 340
failures. The numbers are not directly comparable:

- this run adds the members of the groups #3315 did not run;
- it runs the Python checks without the PYTHONPATH that #3315 set by hand for 11 of them, so the
  import-path clusters in the fix plan hold the checks that fail on that alone;
- it runs the 432 root targets as this tree has them, including files other crates own;
- main moved from `136dd4b7` (#3315's last scoped run) to `3a4e00cb`, through the #3315 merge and
  #3318 (lock types and the lock validator).

The fix plan gives each failure's cause.

## Results

The tables below are generated. Regenerate them with `scripts/host-checks.py report --inventory`
after a run.

<!-- host-checks:begin (generated by scripts/host-checks.py report; do not edit) -->

Results at `7f9baa86` (Darwin 27.0.0 arm64; rustc 1.90.0-nightly (706f244db 2025-06-23); Python 3.14.6; 10 jobs; run started 2026-11-28T13:40:53+00:00).
Rerun at `8aa586dd` (2026-11-28T14:08:40+00:00): `python-tests:tests/host_checks_runner_test.py`, `swift:tools/breenix-runs`.
Rerun at `a8951a2c` (2026-11-28T14:25:09+00:00): `rust-crates:libs/libbreenix`.
Rerun at `49bb3907e6710ec93de79097cd0cd8d7b10e4531` (2026-11-28T15:07:38+00:00): `rust-crates:libs/breengel`, `rust-crates:libs/libbui`, `rust-crates:libs/libfont`, `rust-crates:libs/libgfx`, `rust-crates:libs/libgfx-ref`, `rust-crates:libs/libicon`, `rust-crates:libs/libimg`, `rust-crates:libs/libpixcheck`.

| Group | Checks | Passed | Failed | Timed out | Not run | Excluded |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| inputs | 2 | 2 | 0 | 0 | 0 | 0 |
| python-tests | 817 | 580 | 237 | 0 | 0 | 7 |
| python-scripts | 2 | 2 | 0 | 0 | 0 | 0 |
| python-toolchain | 13 | 2 | 11 | 0 | 0 | 22 |
| python-userland | 4 | 4 | 0 | 0 | 0 | 0 |
| python-sdk | 5 | 3 | 2 | 0 | 0 | 0 |
| python-tools | 1 | 1 | 0 | 0 | 0 | 0 |
| shell-tests | 2 | 0 | 2 | 0 | 0 | 0 |
| rust-root-tests | 434 | 360 | 72 | 0 | 2 | 0 |
| rust-root-units | 10 | 10 | 0 | 0 | 0 | 1 |
| rust-host-crates | 29 | 25 | 4 | 0 | 0 | 0 |
| rust-crates | 26 | 20 | 6 | 0 | 0 | 3 |
| rust-toolchain | 9 | 5 | 4 | 0 | 0 | 0 |
| rust-userland | 6 | 6 | 0 | 0 | 0 | 0 |
| swift | 1 | 1 | 0 | 0 | 0 | 0 |
| kernel-x86 | 32 | 32 | 0 | 0 | 0 | 0 |
| kernel-arm64 | 24 | 23 | 1 | 0 | 0 | 0 |
| kernel-arm64-bas | 1 | 1 | 0 | 0 | 0 | 0 |
| **Total** | **1418** | **1077** | **339** | **0** | **2** | **33** |

Uncounted preparation commands:

- `cargo build -p breenix --tests --keep-going`: fail, exit 101 (64.58 s). builds the root package's test targets once; the target checks then report their own results.

### kernel-x86 profiles

| Features | Exit | Warnings | Seconds | Built by |
| --- | ---: | ---: | ---: | --- |
| `production` | 0 | 0 | 107.93 | docker/qemu/run-x86-prod-profile-boot-test.sh, scripts/metal/metal-build |
| `disable_x86_prod_init` | 0 | 0 | 71.48 | docker/qemu/run-x86-prod-profile-boot-test.sh (anti-vacuity leg) |
| `testing` | 0 | 0 | 53.64 | run.sh, scripts/metal/metal-build |
| `testing,external_test_bins` | 0 | 0 | 58.08 | docker/qemu/run-boot-parallel.sh |
| `boot_tests` | 0 | 0 | 73.84 | docker/qemu/run-x86-boot-tests-only.sh |
| `boot_tests,testing,external_test_bins` | 0 | 0 | 58.79 | docker/qemu/run-x86-boot-tests.sh |
| `boot_tests,testing,external_test_bins,capture_selftest` | 0 | 0 | 79.01 | the capture self-test the x86 prod-profile gate refuses (docs/planning/green-program/failure-capture) |
| `testing,boot_tests,x86_staged_registry,btrt` | 0 | 0 | 72.44 | docker/qemu/run-x86-boot-tests.sh |
| `testing,btrt` | 0 | 0 | 61.61 | run.sh --btrt --x86 |
| `boot_tests,ext2_lock_race` | 0 | 0 | 48.64 | docker/qemu/run-ext2-lock-race-gate.sh |
| `boot_tests,ext2_lock_race,testing,external_test_bins` | 0 | 0 | 41.54 | docker/qemu/run-ext2-lock-race-gate.sh |
| `boot_tests,fs_fault_inject` | 0 | 0 | 52.88 | docker/qemu/run-fs-fault-gate.sh |
| `boot_tests,fs_fault_inject,testing,external_test_bins` | 0 | 0 | 54.74 | docker/qemu/run-fs-fault-gate.sh |
| `boot_tests,fs_fault_inject,fs_fault_disarm_short_read,testing,external_test_bins` | 0 | 0 | 68.03 | docker/qemu/run-fs-fault-gate.sh |
| `boot_tests,fs_fault_inject,fs_fault_disarm_eio,testing,external_test_bins` | 0 | 0 | 46.19 | docker/qemu/run-fs-fault-gate.sh |
| `boot_tests,fs_fault_inject,fs_fault_disarm_corrupt_inode,testing,external_test_bins` | 0 | 0 | 48.1 | docker/qemu/run-fs-fault-gate.sh |
| `interactive` | 0 | 0 | 48.09 | docker/qemu/run-interactive.sh |
| `kthread_test_only` | 0 | 0 | 50.86 | docker/qemu/run-kthread-parallel.sh |
| `kthread_stress_test` | 0 | 0 | 44.2 | xtask kthread-stress |
| `workqueue_test_only` | 0 | 0 | 48.16 | scripts/test-workqueue.sh |
| `dns_test_only` | 0 | 0 | 47.8 | docker/qemu/run-dns-test.sh |
| `blocking_recv_test` | 0 | 0 | 50.82 | docker/qemu/run-blocking-recv-test.sh |
| `nonblock_eagain_test` | 0 | 0 | 46.59 | docker/qemu/run-nonblock-eagain-test.sh |
| `vmnet` | 0 | 0 | 46.09 | src/bin/qemu-uefi.rs (vmnet network mode) |
| `xhci_fault_inject` | 0 | 0 | 33.86 | scripts/metal/metal-build |
| `block_fence_inject` | 0 | 0 | 34.94 | scripts/metal/metal-build |
| `server_reboot_fault` | 0 | 0 | 25.95 | scripts/metal/metal-build |
| `watchdog_fault_inject` | 0 | 0 | 26.64 | scripts/metal/metal-build |
| `breenfs_commit_window,breenfs_corrupt_inject` | 0 | 0 | 26.85 | scripts/metal/metal-build, scripts/metal/metal_power_cut.py |
| `gt710_clock_probe` | 0 | 0 | 27.8 | scripts/metal/metal-build |
| `gt710_core_probe` | 0 | 0 | 28.72 | scripts/metal/metal-build |
| `capture_panic_oracle` | 0 | 0 | 70.15 | scripts/metal/metal-build |

### kernel-arm64 profiles

| Features | Exit | Warnings | Seconds | Built by |
| --- | ---: | ---: | ---: | --- |
| `production` | 0 | 0 | 92.06 | docker/qemu/run-aarch64-prod-profile-boot-test.sh, scripts/vm-persistent.sh |
| `testing` | 0 | 0 | 64.27 | docker/qemu/run-aarch64-test-suite.sh, run.sh |
| `boot_tests` | 0 | 0 | 52.15 | docker/qemu/run-aarch64-boot-test-native.sh, -strict.sh |
| `boot_tests,capture_selftest` | 0 | 0 | 54.27 | the capture self-test the strict and prod-profile gates score |
| `boot_tests,strand_inject_live_outgoing` | 0 | 0 | 51.97 | docker/qemu/run-aarch64-boot-test-strict.sh |
| `boot_tests,percpu_stack_custody_oracle` | 0 | 0 | 73.59 | docker/qemu/run-aarch64-percpu-stack-custody-gate.sh |
| `boot_tests,resume_pc_foreign_oracle` | 0 | 0 | 50.9 | docker/qemu/run-aarch64-refusal-drain-gate.sh |
| `boot_tests,capture_lockup_oracle` | 0 | 0 | 68.75 | scripts/run-lockup-capture-oracle.sh |
| `arm_a_609` | 0 | 0 | 65.73 | docker/qemu/run-aarch64-arma609-arm.sh |
| `boot_tests,coreproof` | 101 | 0 | 12.96 | docker/qemu/run-coreproof-gate.sh with no component selected |
| `boot_tests,coreproof,coreproof_component_a` | 0 | 0 | 66.04 | docker/qemu/run-coreproof-gate.sh |
| `boot_tests,coreproof,coreproof_component_c` | 0 | 0 | 39.17 | docker/qemu/run-coreproof-gate.sh |
| `boot_tests,coreproof,coreproof_component_h` | 0 | 0 | 36.41 | docker/qemu/run-coreproof-gate.sh |
| `boot_tests,ext2_lock_race` | 0 | 0 | 46.67 | docker/qemu/run-ext2-lock-race-gate.sh |
| `boot_tests,fs_fault_inject` | 0 | 0 | 43.79 | docker/qemu/run-fs-fault-gate.sh |
| `boot_tests,fs_fault_inject,fs_fault_disarm_short_read` | 0 | 0 | 54.64 | docker/qemu/run-fs-fault-gate.sh |
| `boot_tests,fs_fault_inject,fs_fault_disarm_eio` | 0 | 0 | 51.31 | docker/qemu/run-fs-fault-gate.sh |
| `boot_tests,fs_fault_inject,fs_fault_disarm_corrupt_inode` | 0 | 0 | 43.0 | docker/qemu/run-fs-fault-gate.sh |
| `breenfs_commit_window,breenfs_corrupt_inject` | 0 | 0 | 36.65 | scripts/boot-interactive.sh |
| `gpu_fault_acceptance` | 0 | 0 | 40.35 | scripts/boot-interactive.sh (BREENIX_KERNEL_FEATURES) |
| `testing,gpu_fault_acceptance` | 0 | 0 | 41.8 | scripts/boot-interactive.sh --tests (BREENIX_KERNEL_FEATURES) |
| `kthread_stress_test` | 0 | 3 | 38.2 | kernel/src/main_aarch64.rs stress entry (xtask kthread-stress) |
| `server_reboot_fault` | 0 | 0 | 37.79 | scripts/vm-persistent.sh |
| `watchdog_fault_inject` | 0 | 0 | 44.98 | scripts/vm-persistent.sh |

### kernel-arm64-bas profiles

| Features | Exit | Warnings | Seconds | Built by |
| --- | ---: | ---: | ---: | --- |
| `production` | 0 | 0 | 92.49 | toolchain/kernel-assembly milestone (BREENIX_KERNEL_ASSEMBLER=bas) |

### Kernel compiler warnings

```text
kernel-arm64:kthread_stress_test
    warning: unreachable statement
    warning: value assigned to `init_launch` is never read
    warning: unused variable: `init_elf`
```

### python-tests failures (237)

```text
tests/ahci_completion_timeout_test.py  exit 1
    error[E0609]: no field `wait_by` on type `&CmdToken`
tests/bld_allocation_budget.py  exit 2
    bld_allocation_budget.py: error: the following arguments are required: objects, archive
tests/boot_interactive_qmp_test.py  exit 1
    AssertionError: True is not false : a one-case run must not register with Vigil
tests/boot_progress_test.py  exit 1
    AssertionError: True is not false
tests/breenfs_commit_preemption_test.py  exit 1
    AssertionError: 'preemption_point();' not found in '{\n        self.publishable()?;\n        let result = self.settle_changes();\n        self.result(result)?;\n        #[cfg(test)]\n        self.check_space_state();\n …
tests/breenfs_orphan_observation_test.py  exit 1
    AssertionError: '16' not found in 'filesystem needs exactly one valid ROOT record'
tests/breenfs_unmount_host.py  exit 1
    AssertionError: existing UFS path changed
tests/breenfs_wait_retry_test.py  exit 1
    error[E0432]: unresolved import `super::cache::PressureWait`
tests/breengel_console_observation_test.py  exit 1
    ValueError: substring not found
tests/breengel_inflight_screen_test.py  exit 1
    ValueError: substring not found
tests/breengel_runtime_display_test.py  exit 1
    TypeError: cannot unpack non-iterable int object
tests/breengel_scale2_ownership_test.py  exit 1
    ValueError: substring not found
tests/breengel_x86_image_test.py  exit 1
    subprocess.CalledProcessError: Command '['/bin/bash', '-e', '-c', '\n            mkdir -p "$MOUNT_DIR"/usr/share/fonts\n            font_count=0\n            for font_file in "$PROJECT_ROOT/fonts"/*.ttf; do\n           …
tests/bwm_check_storage_test.py  exit 1
    AssertionError: 1 != 0 : error[E0609]: no field `costs` on type `CheckWorkspace`
tests/bwm_completed_frame_timing_test.py  exit 1
    error[E0609]: no field `presented_ns` on type `Timing`
tests/bwm_hold_deadline_test.py  exit 1
    AssertionError: 'wake::wait_ns(timeout, pacing_ns(), hold)' not found in '//! Breenix Window Manager (bwm) — Pure Compositor + Input Router\n//!\n//! Discovers Breengel client windows registered on the window interface …
tests/bwm_input_buffer_test.py  exit 1
    error[E0610]: `u64` is a primitive type and therefore doesn't have fields
tests/bwm_memory_bound_test.py  exit 1
    error[E0433]: cannot find module or crate `libuitest` in this scope
tests/bwm_prompt_report_test.py  exit 1
    error[E0599]: no method named `check_while` found for mutable reference `&mut Compositor` in the current scope
tests/bwm_startup_failure_test.py  exit 1
    AssertionError: True is not false
tests/canvas_wait_test.py  exit 1
    error[E0433]: failed to resolve: could not find `park` in `task`
tests/cargo_image_stage_test.py  exit 1
    ModuleNotFoundError: No module named 'tests'
tests/cargo_port_test.py  exit 1
    subprocess.CalledProcessError: Command '['llvm-readelf', '-h', '-d', PosixPath('userspace/programs/target/kd/libc.so')]' returned non-zero exit status 1.
tests/cargo_suite_test.py  exit 1
    AssertionError: '4af0de1d89b99abdf23e4164ee821af89e2b12ebd13b630eb27e05d37c14b6c9' != 'd2e8fbde0080ee2ced108abb5175f2d1dd8afc732ed2a1fbafba477835da0b86'
tests/console_fs_logging_test.py  exit 1
    AssertionError: path printed as a byte array: "sys_link: failed: {:?}", e
tests/console_gpu_admission_test.py  exit 1
    AssertionError: 'screen::await_binding()' not found in 'fn read_back(tgid: u64, a: &mut abi::Readback, observer: Observer, arg: Option<u64>) -> Result<u64, Refused> {\n    read_back_impl(tgid, a, observer, arg, None)\n}'
tests/console_gpu_owner_path_test.py  exit 1
    ValueError: substring not found
tests/cxx_runtime_probe_test.py  exit 1
    AssertionError: False is not true : run scripts/create_ext2_disk.sh --arch aarch64 first
tests/cxx_runtime_test.py  exit 1
    subprocess.CalledProcessError: Command '('git', '-C', PosixPath('rust-fork/src/llvm-project'), 'rev-parse', 'HEAD')' returned non-zero exit status 128.
tests/demo_attach_probe_test.py  exit 1
    ValueError: max() iterable argument is empty
tests/demo_review_test.py  exit 1
    ValueError: max() iterable argument is empty
tests/demos_resize_geometry_test.py  exit 1
    error[E0433]: failed to resolve: there are too many leading `super` keywords
tests/desktop_gpu_admission_test.py  exit 1
    error[E0433]: failed to resolve: could not find `window` in `libbreenix`
tests/display_consumer_admission_test.py  exit 1
    AssertionError: 1 != 0 : error[E0599]: no method named `current_mode` found for struct `Modes` in the current scope
tests/e6_abi_test.py  exit 2
    e6_abi_test.py: error: the staged sysroot root is required
tests/e6_runtime_test.py  exit 2
    e6_runtime_test.py: error: the staged runtime parent is required
tests/ext2_create_io_test.py  exit 1
    error[E0432]: unresolved imports `crate::block::BlockDevice`, `crate::block::BlockError`
tests/ext2_mount_data_io_test.py  exit 1
    ValueError: substring not found
tests/ext2_orphan_bitmap_test.py  exit 1
    error[E0599]: no method named `remount_read_only` found for struct `ext2::mount_device::MountDevice` in the current scope
tests/ext2_removal_pressure_test.py  exit 1
    ValueError: substring not found
tests/ext2_sparse_extension_test.py  exit 1
    AssertionError: error[E0425]: cannot find function `zero_file_tail` in this scope
tests/gen_stage_boot_markers_test.py  exit 1
    AssertionError: 1 != 0 : userspace/programs/src/suite_breengel/stage_boot_markers.in is missing or stale: run scripts/gen-stage-boot-markers.py
tests/gpu_batch_wait_test.py  exit 1
    error[E0609]: no field `warm_required` on type `&Ctx`
tests/gpu_expect_test.py  exit 1
    AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed composition/takeover-giveback tile, key 20 ms, elapsed 250 …
tests/gpu_large_target_view_test.py  exit 1
    error[E0609]: no field `extra_modes` on type `Modes`
tests/gpu_test_control_reset_test.py  exit 1
    error[E0425]: cannot find function `arch_without_interrupts` in the crate root
tests/gt710_alpha_report_test.py  exit 1
    ValueError: missing checkpoint isolation/client-cannot-scanout end
tests/gt710_aperture_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_artifact_memory_test.py  exit 1
    error[E0425]: cannot find value `resource_row` in this scope
tests/gt710_bar_flush_test.py  exit 1
    error[E0599]: no method named `live` found for mutable reference `&mut impl Io` in the current scope
tests/gt710_batch_progress_test.py  exit 1
    error[E0609]: no field `warm_required` on type `&&Context`
tests/gt710_bench_test.py  exit 1
    error: function `run_c5e` is never used
tests/gt710_breengel_evidence_test.py  exit 1
    AssertionError: 'FAIL' != 'PASS'
tests/gt710_breengel_full_test.py  exit 1
    ValueError: missing checkpoint composition/backend-error end
tests/gt710_breengel_selection_test.py  exit 1
    ValueError: missing checkpoint composition/backend-error end
tests/gt710_c1_test.py  exit 1
    error[E0425]: cannot find function `run_c6` in module `probe_gpu_bench`
tests/gt710_ce_pause_test.py  exit 1
    error[E0433]: failed to resolve: could not find `park` in `task`
tests/gt710_ce_transfers_test.py  exit 1
    IndexError: list index out of range
tests/gt710_channel_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_clock_report_test.py  exit 1
    ValueError: missing checkpoint isolation/client-cannot-scanout end
tests/gt710_clock_test.py  exit 1
    error: function `probe_reader` is never used
tests/gt710_cold_selection_test.py  exit 1
    AssertionError: 1 != 0
tests/gt710_completion_milestone_test.py  exit 1
    ValueError: console and GPU suites require production build.profile
tests/gt710_console_backing_test.py  exit 1
    error[E0599]: no method named `identify` found for struct `Arc<Pages>` in the current scope
tests/gt710_console_input_diagnostics_test.py  exit 1
    panicked at $TMPDIR/tmp5wbh5xkb/producer.rs:58:5: assertion failed: matches!(&failure, Err(breenix_suite::suite::CaseError::Fail(message)) if
tests/gt710_console_ribbon_test.py  exit 1
    panicked at $TMPDIR/tmpdhcvyjib/test.rs:37:3: assertion `left == right` failed
tests/gt710_console_trace_lock_test.py  exit 1
    error[E0433]: failed to resolve: could not find `window` in the crate root
tests/gt710_content_receipt_test.py  exit 1
    AssertionError: 1 != 0 : error[E0061]: this function takes 2 arguments but 3 arguments were supplied
tests/gt710_context_milestone_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_contexts_orchestration_test.py  exit 1
    error[E0425]: cannot find function `checked_traps` in this scope
tests/gt710_contexts_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_core_adapter_test.py  exit 1
    error[E0599]: no method named `present_complete` found for struct `NativeChannel` in the current scope
tests/gt710_core_ownership_test.py  exit 1
    error[E0433]: failed to resolve: could not find `console` in the crate root
tests/gt710_coverage_cost_test.py  exit 1
    KeyError: 'values'
tests/gt710_crc_ordering_test.py  exit 1
    error[E0061]: this function takes 2 arguments but 1 argument was supplied
tests/gt710_display_evidence_test.py  exit 1
    error[E0425]: cannot find function `restore_accepted` in module `native`
tests/gt710_display_restore_test.py  exit 1
    ValueError: substring not found
tests/gt710_draw_submission_test.py  exit 1
    error[E0308]: mismatched types
tests/gt710_fifo_present_test.py  exit 1
    AssertionError: 'Transition::for_mutation(tgid)?' not found in 'pub(super) fn set_mode(arg: u64, len: u64) -> Result<u64, i64> {\n    let tgid = caller()?;\n    if !owner(tgid) { return Err(EPERM); }\n    let detailed =…
tests/gt710_frame_retirement_test.py  exit 1
    error[E0063]: missing field `draw_groups` in initializer of `NativeChannel`
tests/gt710_gr_two_channel_test.py  exit 1
    error[E0433]: failed to resolve: could not find `gk208` in the crate root
tests/gt710_icons_admission_test.py  exit 1
    error[E0433]: failed to resolve: unresolved import
tests/gt710_inventory_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_isolation_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_latched_observation_test.py  exit 1
    ValueError: substring not found
tests/gt710_lifetime_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_logical_mode_path_test.py  exit 1
    error[E0433]: failed to resolve: could not find `serial_println` in the crate root
tests/gt710_native_console_record_test.py  exit 1
    panicked at $TMPDIR/tmpjag0empd/console.rs:48:2: assertion `left == right` failed
tests/gt710_native_install_test.py  exit 1
    error[E0432]: unresolved import `crate::gpu::dev::Device`
tests/gt710_native_update_test.py  exit 1
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `gpu_abi`
tests/gt710_observation_path_test.py  exit 1
    ValueError: substring not found
tests/gt710_output_perturb_test.py  exit 1
    error[E0425]: cannot find value `RESIDENT_CENSUS` in module `tc_op`
tests/gt710_owner_mode_restore_test.py  exit 1
    ValueError: substring not found
tests/gt710_panic_capture_identity_test.py  exit 1
    subprocess.CalledProcessError: Command '['git', 'merge-base', '--is-ancestor', 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa']' returned non-zero exit status 128.
tests/gt710_panic_route_test.py  exit 1
    subprocess.CalledProcessError: Command '['git', 'merge-base', '--is-ancestor', 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa']' returned non-zero exit status 128.
tests/gt710_panic_userd_test.py  exit 1
    error: couldn't read `$TMPDIR/tmpzn3cpg9n/@ROOT@/kernel/src/gpu/gk208/edid.rs`: No such file or directory (os error 2)
tests/gt710_performance_report_test.py  exit 1
    ValueError: missing checkpoint isolation/client-cannot-scanout end
tests/gt710_preemption_test.py  exit 1
    error[E0433]: failed to resolve: could not find `gpu` in the crate root
tests/gt710_present_acceptance_test.py  exit 1
    ValueError: substring not found
tests/gt710_present_miss_trace_test.py  exit 1
    error[E0433]: failed to resolve: could not find `window` in the crate root
tests/gt710_present_retirement_test.py  exit 1
    error[E0609]: no field `modes` on type `Display`
tests/gt710_present_test.py  exit 1
    AssertionError: '(0..1 + READBACK_BYTES / 4096).map(|i| dma.address(i))' not found in '/* fuc microcode for gf100 PGRAPH/HUB\n *\n * Copyright 2011 Red Hat Inc.\n *\n * Permission is hereby granted, free of charge, to a…
tests/gt710_presentation_selection_test.py  exit 1
    ValueError: missing checkpoint isolation/client-cannot-scanout end
tests/gt710_probe_console_test.py  exit 1
    error[E0425]: cannot find value `display_modes` in this scope
tests/gt710_probe_routes_test.py  exit 1
    AssertionError: Items in the first set but not the second:
tests/gt710_probe_startup_test.py  exit 1
    IndexError: list index out of range
tests/gt710_probe_window_test.py  exit 1
    IndexError: list index out of range
tests/gt710_profile_test.py  exit 1
    AttributeError: 'Driver' object has no attribute 'migration_phase'
tests/gt710_quad_coordinates_test.py  exit 1
    panicked at $TMPDIR/tmpmqdfaopd/encode.rs:1865:3: assertion `left == right` failed: convert each distinct rectangle coordinate once
tests/gt710_raster_phase_test.py  exit 1
    AssertionError: 1 != 0 : error[E0061]: this function takes 2 arguments but 3 arguments were supplied
tests/gt710_readback_aperture_test.py  exit 1
    AssertionError: 'console.width' not found in 'impl Reader {\n    pub(in crate::gk208) fn new(\n        regs: &mut Registers,\n        device: &pci::Device,\n        layout: &mut memory::Layout,\n        console: &super:…
tests/gt710_readback_fence_wait_test.py  exit 1
    error[E0433]: failed to resolve: unresolved import
tests/gt710_request_batch_test.py  exit 1
    ValueError: substring not found
tests/gt710_reset_mode_test.py  exit 1
    ValueError: substring not found
tests/gt710_reset_retirement_test.py  exit 1
    error[E0609]: no field `cpu_reading` on type `&Resource`
tests/gt710_resources_report_test.py  exit 1
    ValueError: missing checkpoint isolation/client-cannot-scanout end
tests/gt710_restart_state_test.py  exit 1
    error[E0560]: struct `Monitor<'_>` has no field named `resident_polls`
tests/gt710_retained_acceptance_test.py  exit 1
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `gpu_abi`
tests/gt710_retained_verdict_test.py  exit 1
    AssertionError: 1 != 0
tests/gt710_runner_restore_test.py  exit 1
    ValueError: substring not found
tests/gt710_runtime_upload_test.py  exit 1
    error[E0425]: cannot find function `upload_slot_with` in module `gt710_artifacts`
tests/gt710_scanout_extent_test.py  exit 1
    error[E0061]: this function takes 4 arguments but 3 arguments were supplied
tests/gt710_session_present_failure_test.py  exit 1
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `gpu_abi`
tests/gt710_shapes_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_source_alias_test.py  exit 1
    error[E0425]: cannot find value `phase` in this scope
tests/gt710_stage_proc_test.py  exit 1
    error[E0425]: cannot find function `get_monotonic_time_ns` in module `crate::time`
tests/gt710_stall_snapshot_test.py  exit 1
    error[E0308]: mismatched types
tests/gt710_stream_overflow_test.py  exit 1
    ValueError: substring not found
tests/gt710_submitted_receipt_test.py  exit 1
    AssertionError: 1 != 0 : error[E0061]: this function takes 2 arguments but 3 arguments were supplied
tests/gt710_trap_ack_capture_test.py  exit 1
    error[E0308]: mismatched types
tests/gt710_two_boot_acceptance_test.py  exit 1
    ValueError: core producer capture incomplete, dirty, gapped or wrong commit
tests/gt710_ui_step_test.py  exit 1
    TypeError: UiStep.test_launch_shape_completion_marker.<locals>.<lambda>() got an unexpected keyword argument 'only'
tests/gt710_upload_cost_test.py  exit 1
    error[E0609]: no field `cpu_reading` on type `&mut Resource`
tests/gt710_upload_lifetime_test.py  exit 1
    error[E0609]: no field `categories` on type `Suite`
tests/gt710_vbios_perf_test.py  exit 1
    subprocess.CalledProcessError: Command '['taskpolicy', '-b', 'rustc', '--edition=2021', '-Dwarnings', '--test', '$TMPDIR/tmp_y6mhpjp/test.rs', '-o', '$TMPDIR/tmp_y6mhpjp/test']' returned non-zero exit status 1.
tests/gt710_vm_report_test.py  exit 1
    ModuleNotFoundError: No module named 'metal_persist'
tests/gt710_window_front_test.py  exit 1
    error[E0433]: failed to resolve: could not find `pipeline` in `super`
tests/gt710_window_lifetime_test.py  exit 1
    error[E0433]: failed to resolve: could not find `pipeline` in `super`
tests/gt710_wm_fence_wait_test.py  exit 1
    AssertionError: 'let id = wait_for_completion(None, true, false,' not found in 'pub(super) fn composite_present_time(fence: u64, content_ready_ns: u64) -> Result<u64, i64> {\n    #[cfg(target_arch = "x86_64")]\n    if d…
tests/gt710_wm_step_test.py  exit 1
    AssertionError: 0 != 1
tests/gt710_worker_fence_wait_test.py  exit 1
    error[E0433]: failed to resolve: could not find `park` in `task`
tests/guskit_canvas_redraw_test.py  exit 1
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `session_dialog`
tests/guskit_picker_render_test.py  exit 1
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `session_dialog`
tests/guskit_session_title_test.py  exit 1
    error[E0425]: cannot find value `resize` in this scope
tests/guskit_sharegone_order_test.py  exit 1
    error[E0425]: cannot find function `phase` in this scope
tests/i6300esb_mmio_test.py  exit 1
    subprocess.CalledProcessError: Command '['/opt/homebrew/opt/llvm/bin/llvm-nm', '-n', '-C', 'target/aarch64-breenix-kernel/release/kernel-aarch64']' returned non-zero exit status 1.
tests/init_bsshd_receipt_test.py  exit 1
    ValueError: cutover boot did not supply its verification receipts
tests/input_pressure_test.py  exit 1
    error[E0433]: failed to resolve: could not find `pipeline` in `window`
tests/input_watermark_order_test.py  exit 1
    error[E0433]: failed to resolve: could not find `clock` in the crate root
tests/k6_link_record_test.py  exit 1
    ValueError: cannot resolve -lc in the linker's -L directories
tests/libc_busybox_install_test.py  exit 1
    ValueError: substring not found
tests/libc_host_test.py  exit 2
    libc_host_test.py: error: the following arguments are required: archive
tests/libc_stdlib_host.py  exit 1
    error[E0432]: unresolved import `crate::lifecycle`
tests/llvm_port_test.py  exit 1
    subprocess.CalledProcessError: Command '('git', '-C', PosixPath('rust-fork/src/llvm-project'), 'rev-parse', 'HEAD')' returned non-zero exit status 128.
tests/loader_stack_reservation_test.py  exit 1
    ValueError: substring not found
tests/metal_breenfs_install_recovery_test.py  exit 1
    TypeError: StoppedUpgradeTest.test_upgrade_replaces_only_the_admitted_next_and_keeps_current_and_rescue.<locals>.<lambda>() got an unexpected keyword argument 'writable_root'
tests/metal_console_test.py  exit 1
    AttributeError: 'Driver' object has no attribute 'migration_phase'
tests/metal_persistent_test.py  exit 1
    FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/.config/breenix-metal/host.env'
tests/metal_prebuilt_test.py  exit 1
    AttributeError: 'types.SimpleNamespace' object has no attribute 'stub'
tests/metal_smb_test.py  exit 1
    AssertionError: 'users-hostssh smb-restart' not found in '#!/usr/bin/env bash\n# Installs the x86-metal tools from this checkout onto the boot host (docs/metal/README.md, "Deploying").\n#\n#   scripts/metal/metal-deploy…
tests/metal_tools_test.py  exit 1
    AssertionError: '7d13eeb7f255ef0f301d293a824d4cbcdb6025671a3334db524bd38ae434dd2d' != 'ce78728d038e3e6db31c79155e19454ff403b8e6ff4e1d4976f0c57ffced15e2'
tests/namei_path_host.py  exit 1
    error[E0061]: this function takes 2 arguments but 1 argument was supplied
tests/networking_resolve_image_test.py  exit 1
    AssertionError: 2 != 0 : Creating ext2 disk image...
tests/ns7_acceptance_test.py  exit 1
    error[E0425]: cannot find function `is_member` in module `sequence`
tests/persistent_migrate_test.py  exit 1
    AssertionError: 1052672 not less than 1048578
tests/persistent_namespace_host.py  exit 1
    ValueError: substring not found
tests/qemu_desktop_stage_test.py  exit 1
    ModuleNotFoundError: No module named 'vm_site'
tests/qemu_gl_test.py  exit 1
    AssertionError: 1 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
tests/qemu_pci_ecam_test.py  exit 1
    error[E0425]: cannot find function `active_boot_pa_limit` in this scope
tests/qemu_ui_launch_test.py  exit 1
    AssertionError: '82304' != '82242'
tests/remote_upgrade_test.py  exit 1
    AssertionError: False is not true : {'boot': '20261023T000000Z-metal', 'powerOn': 999, 'passed': False, 'sshAttempts': 4, 'error': 'ValueError: OpenSSH failed (exit 127)', 'completedAt': 1000}
tests/rust_host_libc_abi_test.py  exit 2
    rust_host_libc_abi_test.py: error: the following arguments are required: arch, deps
tests/rust_host_link_test.py  exit 2
    rust_host_link_test.py: error: the following arguments are required: check, --arch
tests/rust_host_probe_test.py  exit 1
    subprocess.CalledProcessError: Command '['llvm-readelf', '--elf-output-style=JSON', '--program-headers', '--symbols', PosixPath('userspace/programs/target/hosted/x86_64-breenix-hosted/release/rust-host-unwind-probe')]' …
tests/rust_link_image_stage_test.py  exit 1
    FileNotFoundError: [Errno 2] No such file or directory: '$TMPDIR/tmpi1m_pf1n/toolchain/rust-host/hosted-libc-x86_64.json'
tests/rust_link_suite_test.py  exit 1
    FileNotFoundError: [Errno 2] No such file or directory: 'toolchain/target/release/bld'
tests/rustc_port_test.py  exit 1
    AssertionError: 1 != 0 : Traceback (most recent call last):
tests/screen_acceptance_test.py  exit 1
    ValueError: GT 710 PCI function: expected one record, got 0
tests/screen_binding_test.py  exit 1
    error[E0425]: cannot find value `CRC` in this scope
tests/screen_evidence_test.py  exit 1
    error[E0433]: failed to resolve: could not find `CrcRequest` in `screen`
tests/screen_lifecycle_test.py  exit 1
    error: field `perturb_attempted` is never read
tests/screen_perturb_acceptance_test.py  exit 1
    ValueError: missing checkpoint device/no-fallback intent
tests/screen_sor_crc_test.py  exit 1
    ValueError: missing checkpoint isolation/client-cannot-scanout end
tests/screen_supervision_test.py  exit 1
    error[E0412]: cannot find type `AtomicBool` in this scope
tests/selfhost_mac_receipt.py  exit 1
    ValueError: not enough values to unpack (expected 2, got 0)
tests/serial_arm_order_test.py  exit 1
    error[E0433]: failed to resolve: could not find `tracing` in the crate root
tests/serial_tx_drain_test.py  exit 1
    error[E0599]: no function or associated item named `acquire_ordered` found for struct `Ownership` in the current scope
tests/server_target_test.py  exit 1
    ValueError: invalid VM boot identity
tests/smbfsd_idle_memory_test.py  exit 1
    AssertionError: 1 != 0 : error: function `getpid` is never used
tests/stage_boundary_test.py  exit 1
    error[E0425]: cannot find function `readback` in module `win`
tests/stall_launchers_test.py  exit 1
    AssertionError: 1 != 0 : UTC clock PASS source=UEFI guest=1795874185 host=1795874185.881 offset=-0.881s bracket=[1795874184.809,1795874185.881]
tests/suite_outcome_memory_test.py  exit 1
    error[E0609]: no field `gui` on type `Screen`
tests/suite_resume_test.py  exit 1
    PermissionError: [Errno 13] Permission denied: '/var/lib/breenix-metal'
tests/suite_runner_roles_test.py  exit 1
    AssertionError: 'pub [5310 chars]  // The desktop gui-apps subreaper owns the b[13809 chars]   }' != 'pub [5310 chars]  // A full run as PID 1 keeps the memory reco[11370 chars]   }'
tests/suite_verdict_test.py  exit 1
    AssertionError: 1 != 0 : FAIL: SUITE toolchain START cases=70 but the manifest lists 73 cases
tests/toolchain_bundle_test.py  exit 2
    toolchain_bundle_test.py: error: the following arguments are required: bundle
tests/toolchain_cc_corpus_test.py  exit 1
    AssertionError: 1 != 0 : scripts/build-toolchain.sh: line 39: BREENIX_TOOLCHAIN_CLANG: set the pinned absolute Clang path
tests/toolchain_inventory_test.py  exit 1
    AssertionError: 0 != 1 :
tests/toolchain_suite_linker_test.py  exit 1
    KeyError: 'TOOLCHAIN_ARM_BUNDLE'
tests/toolchain_sysroot_test.py  exit 2
    toolchain_sysroot_test.py: error: the following arguments are required: --clang, --lld, --ar
tests/ufs_reclaim_host.py  exit 1
    error[E0433]: failed to resolve: could not find `flock` in `fs`
tests/ufs_unmount_host.py  exit 1
    error[E0425]: cannot find value `target` in this scope
tests/ui_app_control_test.py  exit 1
    ValueError: max() iterable argument is empty
tests/ui_bundle_disk_test.py  exit 1
    AssertionError: 1 != 0
tests/ui_canonical_test.py  exit 101
    error: direct cast of function item into an integer
tests/ui_capture_test.py  exit 101
    error[E0432]: unresolved import `breengel::tree`
tests/ui_case_phases_test.py  exit 1
    error: method `failure_records` is never used
tests/ui_config_isolation_test.py  exit 1
    error[E0425]: cannot find function `heap_case` in this scope
tests/ui_control_watchdogs_test.py  exit 1
    error: field `mutations` is never read
tests/ui_stored_frames_test.py  exit 101
    error[E0433]: cannot find module or crate `libbreenix` in this scope
tests/ui_teardown_trace_test.py  exit 1
    AssertionError: error[E0433]: failed to resolve: unresolved import
tests/uitest_arena_test.py  exit 1
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libbreenix`
tests/uitest_capture_busy_test.py  exit 1
    AssertionError: 1 != 0 : error[E0425]: cannot find function `during` in this scope
tests/uitest_collect_test.py  exit 1
    error[E0425]: cannot find function `readback` in module `window`
tests/uitest_devices_runtime_test.py  exit 1
    error[E0433]: failed to resolve: could not find `messages` in the crate root
tests/uitest_fixture_creation_test.py  exit 1
    AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libbreenix`
tests/uitest_local_collect_test.py  exit 1
    error[E0425]: cannot find value `init_desktop` in this scope
tests/uitest_ownership_runtime_test.py  exit 1
    AssertionError: 1 != 0 : error[E0425]: cannot find function `outputs` in module `self`
tests/uitest_pin_cache_test.py  exit 1
    AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libbreenix`
tests/uitest_startup_regression_test.py  exit 1
    AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `startup` in the crate root
tests/uitest_startup_success_test.py  exit 1
    AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `process` in `libbreenix`
tests/uitest_startup_trace_test.py  exit 1
    AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `process` in `libbreenix`
tests/userspace_incremental_test.py  exit 1
    AssertionError: 1795874260574012978 != 1795874260448940625
tests/vfs_statfs_fixture_test.py  exit 1
    subprocess.CalledProcessError: Command '['$TMPDIR/tmpqwdd_8sc/build-fixture']' returned non-zero exit status 101.
tests/virtio_blk_pci_driver_test.py  exit 1
    error[E0432]: unresolved imports `crate::task::park`, `crate::task::park`
tests/virtio_block_timeout_test.py  exit 1
    error[E0412]: cannot find type `IoContext` in this scope
tests/vm_candidate_test.py  exit 1
    AssertionError: 1 != 0 : Traceback (most recent call last):
tests/vm_clock_verdict_test.py  exit 1
    AssertionError: 'PASS: SUITE time DONE passed=92 failed=0' not found in 'UTC clock FAIL: missing guest UTC epoch record\nFAIL: SUITE time DONE passed=92 failed=0 skipped=0 total=92: memory allowance 64 differs from MEMO…
tests/vm_suite_disk_test.py  exit 1
    AssertionError: 1 != 0 : FAIL: SUITE disk DONE passed=1 failed=0 skipped=0 total=1: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48
tests/watchdog_worker_test.py  exit 1
    error[E0412]: cannot find type `W` in this scope
tests/window_claim_end_test.py  exit 1
    error[E0433]: failed to resolve: could not find `events` in the crate root
tests/window_pipeline_tail_test.py  exit 1
    error[E0433]: failed to resolve: unresolved import
tests/wm_elapsed_test.py  exit 1
    error[E0425]: cannot find function `hostpointer_acked` in module `breenix_suite::suite`
tests/wm_focus_release_test.py  exit 1
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `breenix_suite`
tests/wm_pointer_removal_test.py  exit 1
    FileNotFoundError: [Errno 2] No such file or directory: '$TMPDIR/tmpjph7v7mu/suite-verdict.txt'
tests/x86_console_status_serial_test.py  exit 1
    panicked at $TMPDIR/x86-console-status-57p3d7ak/check.rs:259:2: assertion failed: serial.contains("SUITE console DONE")
tests/x86_qemu_policy_test.py  exit 1
    AssertionError: False is not true : Missing qemu-uefi; run scripts/build-host-test-tools.sh from the repository root
```

### python-toolchain failures (11)

```text
toolchain/tests/bar/run.py  exit 2
    run.py: error: the following arguments are required: --bar
toolchain/tests/bas/run.py  exit 2
    run.py: error: the following arguments are required: --bas, --elfcheck
toolchain/tests/bcc/c17_corpus.py  exit 1
    KeyError: 'BREENIX_TOOLCHAIN_CLANG'
toolchain/tests/bcc/interop.py  exit 2
    interop.py: error: the following arguments are required: --bcc, --bas, --bld, --rust
toolchain/tests/bcc/linux_dev.py  exit 2
    linux_dev.py: error: the following arguments are required: --bld, --runtime
toolchain/tests/bcc/records.py  exit 1
    TypeError: check() missing 3 required positional arguments: 'bas', 'bld', and 'work'
toolchain/tests/bcc/varargs.py  exit 2
    varargs.py: error: the following arguments are required: bcc, bas, bld
toolchain/tests/bcc/x87.py  exit 2
    x87.py: error: the following arguments are required: bcc, bas, bld
toolchain/tests/bmake/project_host.py  exit 2
    project_host.py: error: the following arguments are required: --bin-dir, --libc
toolchain/tests/elfcheck/run.py  exit 2
    run.py: error: the following arguments are required: --clang, --lld, --elfcheck
toolchain/tests/libc-suite/run.py  exit 2
    run.py: error: the following arguments are required: --tools, --libc, --brt, --llvm-nm
```

### python-sdk failures (2)

```text
sdk/tests/build_root_test.py  exit 1
    ModuleNotFoundError: No module named 'userspace_generation'
sdk/tests/rust_vendor_test.py  exit 1
    AssertionError: 'path =' unexpectedly found in '[package]\nname = "libbreenix"\nversion = "0.1.0"\nedition = "2021"\nauthors = ["Ryan Breen"]\ndescription = "Breenix userspace system call library"\nlicense = "PolyForm-N…
```

### shell-tests failures (2)

```text
tests/screen_proof_contract_check.sh  exit 1
    claim-lint: 3 finding(s) across 1 file(s) [whole files]. Discharge a legitimate claim with a same-paragraph `claim-lint:ok: <citation>` annotation naming an N-of-M count, a resolving path, an issue, or a review. See doc…
tests/vm-persistent-test.sh  exit 1
    ModuleNotFoundError: No module named 'transfer_fixture'
```

### rust-root-tests failures (72)

```text
atomic_fixed_picture_test  exit 101  build
    error[E0425]: cannot find value `production_pattern` in this scope
block_request_lifetime_structure  exit 101  test
    panicked at tests/block_request_lifetime_structure.rs:812:5: assertion `left == right` failed: guard wedge-call census changed across 60 discovered driver Rust files
boot_ribbon_capture_test  exit 101  build
    error: couldn't read `target/debug/build/breenix-a63b2c5dc61c3f4f/out/boot_ribbon.rs`: No such file or directory (os error 2)
breengel_gpu_only  exit 101  test
    panicked at tests/breengel_gpu_only.rs:344:9: userspace/programs: PNG encoder reachable through userspace/programs/../../libs/libuitest/Cargo.toml
bterm_session  exit 101  test
    panicked at tests/bterm_session.rs:21:5: assertion `left == right` failed: shell did not receive SIGHUP
bwm_core_input  exit 101  build
    error[E0433]: failed to resolve: could not find `render_requirements` in the crate root
bwm_input_backlog_structure  exit 101  test
    panicked at tests/bwm_input_backlog_structure.rs:25:9: assertion failed: ops.contains("take_while(|e| w.ring.try_push(*e))")
bwm_launch_points  exit 101  test
    panicked at tests/bwm_launch_points.rs:12:5: assertion `left == right` failed
bwm_shutdown  exit 101  test
    panicked at tests/bwm_shutdown.rs:87:55: called `Option::unwrap()` on a `None` value
bwm_structure  exit 101  test
    panicked at tests/bwm_structure.rs:104:42: called `Option::unwrap()` on a `None` value
completion_killable  exit 101  test
    panicked at tests/completion_killable.rs:12:53: called `Option::unwrap()` on a `None` value
completion_killable_runtime  exit 101  build
    error[E0432]: unresolved import `crate::task::park`
console_fixed_picture_test  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `oracle`
console_panel_vt_test  exit 101  build
    error: expected one of `!` or `::`, found `UPDATE_METHOD`
console_read_structure  exit 101  test
    panicked at tests/console_read_structure.rs:71:5: assertion `left == right` failed
console_restore_test  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `raster`
context_restore_structure  exit 101  test
    panicked at tests/context_restore_structure.rs:4643:5: assertion `left == right` failed
coreproof_component_h_structure  exit 101  test
    panicked at tests/coreproof_component_h_structure.rs:33:9: no `.scheduler_ptr` access exists; the census parser has drifted off the source
dhcp_client  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `log`
dispatch_strand_census_behavior  exit 101  build
    error[E0433]: failed to resolve: unresolved import
exec_lock_order_structure  exit 101  test
    panicked at tests/exec_lock_order_structure.rs:1848:6: T7 validation: "init main must call run_exec_smoke exactly once per architecture, found 0"
exec_segments  exit 101  test
    panicked at tests/exec_segments.rs:606:33: userspace/programs/target/x86_64-breenix/release is missing: build userspace for x86_64 first
green_program_envelope_structure  exit 101  test
    panicked at tests/green_program_envelope_structure.rs:640:5: assertion `left == right` failed: x86's ENOSYS-stub syscall set changed from [GetTime] to ["FbDraw", "FbInfo", "FbMmap", "GetTime"]. This is the exact axis #7…
gt710_bench_test  exit 101  test
    panicked at tests/gt710_bench_test.rs:213:5: assertion `left == right` failed
gt710_c2_test  exit 101  test
    panicked at tests/gt710_c2_test.rs:335:81: called `Result::unwrap()` on an `Err` value: NotPresent
gt710_coverage_cost_test  exit 101  build
    error[E0425]: cannot find function, tuple struct or tuple variant `RUNTIME_TRANSLATE` in module `encode`
gt710_modeset_test  exit 101  test
    panicked at tests/gt710_modeset_test.rs:454:5: assertion failed: modes.contains(&dmt_75())
gt710_probe_encode_test  exit 101  test
    panicked at tests/gt710_probe_encode_test.rs:164:93: called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: "No such file or directory" }
gt710_sampled_encode_test  exit 101  test
    panicked at tests/gt710_sampled_encode_test.rs:366:124: called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: "No such file or directory" }
gui_apps_shell_output  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `breenish_js`
guskit_argv  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libcollab`
guskit_collab  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libcollab`
guskit_session_dialog  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libcollab`
image_panel_test  exit 101  build
    error: environment variable `BREENIX_PANEL_ROOT` not defined at compile time
init_desktop_structure  exit 101  test
    panicked at tests/init_desktop_structure.rs:32:5: assertion failed: forwarding.contains("line.starts_with(b\"[bwm] Breenix Window Manager starting\")")
input_driver_coverage  exit 101  test
    panicked at tests/input_driver_coverage.rs:29:9: missing coverage row: absolute device pending Q1
input_replay_worker  exit 101  test
    panicked at tests/input_replay_worker.rs:159:5: assertion `left == right` failed
input_stream_structure  exit 101  test
    panicked at tests/input_stream_structure.rs:191:5: architecture conditionals in input core: ["kernel/src/input/stream.rs: #[cfg(target_arch=\"x86_64\")]", "kernel/src/input/host/diagnostics.rs: #[cfg(target_arch=\"x86_6…
libc-malloc-interim-cases  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `stdlib`
libc-string-words-cases  exit 101  build
    error[E0583]: file not found for module `mem_asm`
libc_alloc_cache  exit 101  build
    error: macro-expanded `extern crate` items cannot shadow names passed with `--extern`
libc_shell_foundation_host  exit 101  build
    error[E0433]: failed to resolve: could not find `crt` in the crate root
libc_termios  exit 101  build
    error[E0425]: cannot find function `syscall0` in module `raw`
loopback_pump_structure  exit 101  build
    error[E0425]: cannot find function `note_pinned_hold` in this scope
metal_breenfs_upgrade  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `metal_efi`
metal_replace_usr_host  exit 101  build
    error[E0432]: unresolved import `crate::live_flash`
metal_replace_usr_reconcile  exit 101  build
    error[E0432]: unresolved import `crate::live_flash`
metal_slot_transaction  exit 101  build
    error[E0432]: unresolved import `crate::live_flash`
metal_userland_flash  exit 101  build
    error[E0432]: unresolved import `crate::live_flash`
screen_capture_test  exit 101  build
    error[E0432]: unresolved import `screen_capture`
sdk_isolation  exit 101  test
    panicked at tests/sdk_isolation.rs:138:9: sdk/tests/build_root_test.py failed
service_logs_recovery  exit 101  test
    panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
softirq_deferral_structure  exit 101  test
    panicked at tests/softirq_deferral_structure.rs:113:5: assertion failed: std::process::Command::new("rustfmt").current_dir(root).args(["--check",
strand_handoff_structure  exit 101  test
    panicked at tests/strand_handoff_structure.rs:1927:5: injection gate reads this CPU's idle_thread
subreaper_reparent  exit 101  build
    error[E0433]: failed to resolve: could not find `memory` in the crate root
suite_intent_test  exit 101  build
    error[E0433]: failed to resolve: there are too many leading `super` keywords
suite_manifests  exit 101  test
    panicked at tests/suite_manifests.rs:1083:5: suite manifest problems:
suite_screen_test  exit 101  build
    error[E0433]: failed to resolve: there are too many leading `super` keywords
teardown_rustfmt_structure  exit 101  test
    panicked at tests/teardown_rustfmt_structure.rs:12:5: full-provider rustfmt failed: Diff in kernel/src/tracing/providers/teardown.rs:1406:
teardown_structure  exit 101  test
    panicked at tests/teardown_structure.rs:14859:5: assertion `left == right` failed
ttbr0_shadow_reconciliation_structure  exit 101  test
    panicked at tests/ttbr0_shadow_reconciliation_structure.rs:2596:5: these sites build an ASID field themselves instead of calling `bind_process_root`, so the ASID they install is not one the allocator gave that address s…
tty_irq_pm_structure  exit 101  test
    panicked at tests/tty_irq_pm_structure.rs:691:50: #821 rule 6: "found 2 input entries; this rule was written against at least 4, and a census that fell below that is a rule that stopped looking"
ui_canonical  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libgfx_ref`
ui_capture_app  exit 101  build
    error[E0432]: unresolved import `breengel::tree`
ui_captures  exit 101  build
    error[E0432]: unresolved imports `crate::errno`, `crate::io`, `crate::time`, `crate::types`
ui_click_target  exit 101  build
    error[E0599]: no method named `hit_content` found for reference `&Window` in the current scope
ui_pointer_script  exit 101  build
    error[E0412]: cannot find type `SessionHandle` in this scope
userspace_markers  exit 101  test
    panicked at tests/userspace_markers.rs:138:48: called `Result::unwrap()` on an `Err` value: Error { kind: InvalidData, message: "stream did not contain valid UTF-8" }
window_hit_test  exit 101  test
    panicked at tests/window_hit_test.rs:36:5: assertion `left == right` failed
window_input_backpressure_structure  exit 101  test
    panicked at tests/window_input_backpressure_structure.rs:20:5: assertion failed: ops.contains("take_while(|e| w.ring.try_push(*e))")
x86_boot_tests_profile_structure  exit 101  test
    panicked at tests/x86_boot_tests_profile_structure.rs:112:5: assertion `left == right` failed
x86_madt_reader_bounds  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `alloc`
```

### rust-host-crates failures (4)

```text
tools/console-host-tests  exit 101  build
    error[E0433]: failed to resolve: could not find `input` in the crate root
tools/ipc-host-tests  exit 101  test
    process didn't exit successfully: `tools/ipc-host-tests/target/debug/deps/ipc_host_tests-3e63575912a2bda5` (signal: 6, SIGABRT: process abort signal)
tools/kmem-host-tests  exit 101  test
    panicked at tests/oom_inventory.rs:422:5: 1 of 1487 runtime allocation sites have no inventory row, for example:
tools/ui-host-tests  exit 101  test
    test tests::passive_events_acknowledge_without_repainting_and_strokes_still_preview ... FAILED (signal: 12, SIGSYS: bad system call)
```

### rust-crates failures (6)

```text
libs/bgl  exit 101  build
    error[E0063]: missing field `handed` in initializer of `Context`
libs/ld-breenix  exit 101  test
    panicked at tests/loader_host.rs:34:5: build the interpreter first: libs/ld-breenix/../../userspace/programs/target/kd/ld-breenix.so
libs/libbreenix  exit 101  build
    error[E0433]: failed to resolve: could not find `render_requirements` in the crate root
libs/libbreenix-libc  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `std`
scripts/metal/efi-stub  exit 101  build
    error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libbreenix`
tools/breenfs  exit 101  build
    error[E0433]: failed to resolve: could not find `btree` in `super`
```

### rust-toolchain failures (4)

```text
bas  exit 101  test
    panicked at bas/tests/bas_kernel.rs:230:5: Traceback (most recent call last):
bcc  exit 101  test
    panicked at bcc/tests/abi.rs:47:5: exit status: 2
bld  exit 101  test
    panicked at bld/tests/bld.rs:38:9: parts.a(unused.o): expected an ELF archive member
bmake  exit 101  test
    panicked at bmake/tests/busybox_sh.rs:13:5: phases_chain_from_predecessor_hashes failed:
```

### kernel-arm64 failures (1)

```text
boot_tests,coreproof  exit 101  build
    error[E0432]: unresolved imports `super::sites::SiteId`, `super::sites::ALL`
```

### Failed cases inside commands with more than one

```text
python-tests:tests/breenfs_commit_preemption_test.py (2)
    __main__.CommitPreemption.test_space_range_preempts_while_walking_and_collecting_items
    __main__.CommitPreemption.test_waits_park_with_the_count_released
python-tests:tests/breengel_runtime_display_test.py (2)
    __main__.BreenGLRuntimeDisplay.test_g27_mode_one_is_accepted_and_other_inventories_refused
    __main__.BreenGLRuntimeDisplay.test_gpu_dispatch_still_requires_both_g20_modes
python-tests:tests/cargo_suite_test.py (2)
    __main__.CargoSuite.test_aarch64_suite_and_twin_replay
    __main__.CargoSuite.test_suite_and_twin_replay
python-tests:tests/cxx_runtime_test.py (4)
    __main__.CxxRuntimeTest.test_archives_build_both_arches
    __main__.CxxRuntimeTest.test_configure_follows_ruling_86
    __main__.CxxRuntimeTest.test_header_changes_keep_c_objects_identical
    __main__.CxxRuntimeTest.test_platform_module_static_only
python-tests:tests/demo_review_test.py (2)
    __main__.Review.test_confetti_frame_batches_200_particles
    __main__.Review.test_demo_resize_publishes_every_ball_inside
python-tests:tests/ext2_mount_data_io_test.py (2)
    __main__.MountDataIo.test_reserved_blocks_transfer_without_namespace_and_publish_after_data
    __main__.MountDataIo.test_service_releases_namespace_before_data_write
python-tests:tests/ext2_removal_pressure_test.py (2)
    __main__.RemovalPressure.test_removal_keeps_exclusion_shrink_wait_and_errors_on_both_mounts
    __main__.RemovalPressure.test_unlink_and_rmdir_use_a_nonallocating_guard
python-tests:tests/gt710_alpha_report_test.py (3)
    __main__.AlphaReport.test_final_head_proof_binds_pr_and_driver_exit_cause
    __main__.AlphaReport.test_retained_definition_scores_alpha_and_refuses_bad_evidence
    __main__.AlphaReport.test_alpha_row_judges_each_selected_case
python-tests:tests/gt710_breengel_evidence_test.py (4)
    __main__.Evidence.test_composition_accepts_matching_latched_observations
    __main__.Evidence.test_composition_rejects_missing_scanout_row
    __main__.Evidence.test_composition_rejects_unconfirmed_observation
    __main__.Evidence.test_composition_rejects_wrong_binding_record_naming_requested_resource
python-tests:tests/gt710_breengel_selection_test.py (5)
    __main__.BreengelSelection.test_composition_scorer_rejects_missing_and_failed_selected_cases
    __main__.BreengelSelection.test_scorer_allows_failures_only_outside_selection
    __main__.BreengelSelection.test_scorer_rejects_missing_and_failed_selected_cases
    __main__.BreengelSelection.test_scorer_requires_each_picture_digest
    __main__.BreengelSelection.test_stage_scorer_rejects_missing_and_failed_added_cases
python-tests:tests/gt710_cold_selection_test.py (3)
    __main__.ColdSelection.test_completed_selection_keeps_case_and_upload_checks
    __main__.ColdSelection.test_ordinary_aggregate_uses_the_same_refusal_rule
    __main__.ColdSelection.test_tail_is_bound_and_disk_failure_stays_a_failure
python-tests:tests/gt710_completion_milestone_test.py (2)
    __main__.CompletionMilestone.test_completion_record_reaches_its_milestone_validator
    __main__.CompletionMilestone.test_graphics_record_reaches_its_milestone_validator
python-tests:tests/gt710_coverage_cost_test.py (2)
    __main__.CoverageCost.test_compact_producer_round_trip_and_refusals
    __main__.CoverageCost.test_encoded_stream_cost
python-tests:tests/gt710_logical_mode_path_test.py (2)
    __main__.LogicalModePath.test_mode_hook_publishes_only_confirmed_switches
    __main__.LogicalModePath.test_viewport_is_in_the_notified_update_and_high_console_avoids_userd
python-tests:tests/gt710_performance_report_test.py (2)
    __main__.PerformanceReport.test_full_gate_and_mutations
    __main__.PerformanceReport.test_complete_86_capture_reaches_the_six_performance_failures
python-tests:tests/gt710_present_miss_trace_test.py (2)
    __main__.PresentMissTrace.test_middle_frame_survives_and_success_is_silent
    __main__.PresentMissTrace.test_miss_definitions
python-tests:tests/gt710_present_retirement_test.py (2)
    __main__.PresentRetirement.test_completed_native_repaint_retires_the_logical_client_binding
    __main__.PresentRetirement.test_return_to_console_releases_copy_sources_but_preserves_pending_count
python-tests:tests/gt710_readback_fence_wait_test.py (5)
    __main__.ReadbackFenceWait.test_composition_render_completes_without_a_tick_handoff
    __main__.ReadbackFenceWait.test_present_acceptance_completes_without_a_tick_handoff
    __main__.ReadbackFenceWait.test_readback_completes_on_receipt_without_a_tick_handoff
    __main__.ReadbackFenceWait.test_submit_admission_completes_on_receipt_without_a_tick_handoff
    __main__.ReadbackFenceWait.test_window_replay_completes_without_a_tick_handoff
python-tests:tests/gt710_reset_retirement_test.py (2)
    __main__.ResetRetirement.test_lost_native_resource_releases_its_registry_pin
    __main__.ResetRetirement.test_retired_native_context_drops_registry_after_reset
python-tests:tests/gt710_resources_report_test.py (4)
    __main__.ResourcesReport.test_screen_records_are_additive_but_still_validated
    __main__.ResourcesReport.test_standard_wait_record_belongs_to_the_running_manifest_case
    __main__.ResourcesReport.test_suite_records_all_results_but_requires_only_step_passes
    __main__.ResourcesReport.test_capture_binds_two_completed_clean_boots_and_report
python-tests:tests/gt710_retained_verdict_test.py (3)
    __main__.RetainedVerdict.test_breengel_cli_saves_pass_and_failed_selected_case
    __main__.RetainedVerdict.test_canonical_verdict_recomputes_saved_breengel_result
    __main__.RetainedVerdict.test_local_replay_preserves_runtime_identity_and_refuses_runtime_changes
python-tests:tests/gt710_stall_snapshot_test.py (2)
    __main__.StallSnapshot.test_first_refusing_registers_survive_zero_reads_until_worker_takes_them
    __main__.StallSnapshot.test_two_engine_faults_and_forced_reset_capture_once_outside_core
python-tests:tests/gt710_two_boot_acceptance_test.py (4)
    __main__.TwoBootAcceptance.test_acceptance_retains_each_boot_binding_and_named_control
    __main__.TwoBootAcceptance.test_both_captures_require_the_requested_build_tools_and_clean_exit
    __main__.TwoBootAcceptance.test_explicit_final_producer_sha_keeps_retained_capture_identities
    __main__.TwoBootAcceptance.test_producer_requires_gpu_capture_as_well_as_console_and_core
python-tests:tests/k6_link_record_test.py (2)
    __main__.K6LinkRecord.test_k6_link_lines_recorded
    __main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64
python-tests:tests/llvm_port_test.py (3)
    __main__.LlvmPortTest.test_configure_follows_ruling_90
    __main__.LlvmPortTest.test_llvm_libraries_build_both_arches
    __main__.LlvmPortTest.test_support_patch_leaves_pinned_llvm_clean
python-tests:tests/metal_console_test.py (5)
    __main__.ConsoleTest.test_console_completion_requires_disk_evidence
    __main__.ConsoleTest.test_console_input_options_are_validated_before_host_access
    __main__.ConsoleTest.test_wrong_password_right_password_computation_and_reacquisition_are_required
    __main__.ConsoleTest.test_staged_shadow_permissions_and_target_and_malformed_hash_refusal
    __main__.ConsoleTest.test_suite_replay_chunks_fit_the_uart_without_interactive_delays
python-tests:tests/metal_persistent_test.py (4)
    __main__.DriverPersistentTest.test_default_flash_stages_only_kernel_slots
    __main__.DriverPersistentTest.test_kernel_only_stages_next_with_current_userland_and_no_partition_extents
    __main__.LayoutTest.test_slot_image_carries_its_immutable_userland_identity
    __main__.LayoutTest.test_three_large_slots_fit_and_oversized_upgrades_fail_before_request_creation
python-tests:tests/metal_smb_test.py (2)
    __main__.SmbStagingTest.test_deployed_metal_run_starts
    __main__.SmbStagingTest.test_boot_starts_helper_only_for_network_shares_and_deploy_packs_it
python-tests:tests/metal_tools_test.py (8)
    __main__.DriverTest.test_arm_busybox_allowances_match_acceptance
    __main__.DriverTest.test_linux_evidence_write_failure_still_closes_record
    __main__.DriverTest.test_scorer_launch_failure_still_releases_the_boot
    __main__.DriverTest.test_storage_boots_wait_only_for_what_their_shape_can_produce
    __main__.PublicRepositoryTest.test_tools_carry_no_site_values
    __main__.RootStagingTest.test_modes_and_guest_site_are_read_back_from_the_staged_image
    __main__.ScreenPictureUploadTest.test_proof_gpu_ordered_parts_and_shared_cap
    __main__.StagingTest.test_build_pushes_only_stub_sources_and_replaces_stage
python-tests:tests/qemu_gl_test.py (7)
    __main__.BootInteractiveGpuGlTest.test_a_named_gl_binary_replaces_the_installed_one
    __main__.BootInteractiveGpuGlTest.test_a_refused_attestation_fails_the_boot
    __main__.BootInteractiveGpuGlTest.test_a_run_without_a_window_has_spice_gl_and_no_display
    __main__.BootInteractiveGpuGlTest.test_console_selects_its_gpu_without_an_extra_option
    __main__.BootInteractiveGpuGlTest.test_selected_headless_watch_runs_with_system_bash
    __main__.BootInteractiveGpuGlTest.test_the_window_uses_cocoa_gl_on_the_gl_binary_with_the_gl_device
    __main__.BootInteractiveGpuGlTest.test_without_the_option_nothing_changes
python-tests:tests/qemu_ui_launch_test.py (5)
    __main__.LauncherTest.test_accelerator_wrapper_keeps_qos_on_payload_threads
    __main__.LauncherTest.test_accelerator_wrapper_uses_exported_qos_launcher
    __main__.LauncherTest.test_background_parent_does_not_background_the_boot
    __main__.LauncherTest.test_the_helper_runs_a_command_through_the_launcher
    __main__.LauncherTest.test_the_program_keeps_the_launcher_process_id
python-tests:tests/remote_upgrade_test.py (3)
    __main__.UpgradePinRecovery.test_migration_verification_syncs_using_installed_utility
    __main__.UpgradePinRecovery.test_reclaimed_layout_learns_the_new_pin_through_the_console
    __main__.UpgradePinRecovery.test_stale_pin_recovers_only_through_console_and_strict_authenticated_probe
python-tests:tests/rust_host_probe_test.py (2)
    __main__.StartupProbeTest.test_arm_rust_host_build_matches_sequence_elf
    __main__.StartupProbeTest.test_arm_sequence_image_ready
python-tests:tests/rust_link_suite_test.py (4)
    tests.rust_link_suite_test.RustLinkSuite.test_aarch64_rlib_members_skipped
    tests.rust_link_suite_test.RustLinkSuite.test_aarch64_suite_and_replay
    tests.rust_link_suite_test.RustLinkSuite.test_rlib_members_skipped
    tests.rust_link_suite_test.RustLinkSuite.test_suite_and_replay
python-tests:tests/rustc_port_test.py (6)
    __main__.RustcPort.test_aarch64_float_passing_recorded
    __main__.RustcPort.test_aarch64_libc_so_one_process_state
    __main__.RustcPort.test_aarch64_rustc_is_dynamic_breenix_elf
    __main__.RustcPort.test_arm_k5_pinned_inputs
    __main__.RustcPort.test_rustc_is_dynamic_breenix_elf
    __main__.RustcPort.test_x2_driver_uses_breenix_errno_location
python-tests:tests/serial_tx_drain_test.py (2)
    __main__.Regression.test_race
    __main__.Regression.test_skipped_sender_keeps_next_record_queued
python-tests:tests/server_target_test.py (2)
    __main__.ServerTarget.test_qemu_watchdog_runner_retains_each_verdict_before_poweroff_and_files_vigil
    __main__.ServerTarget.test_vm_generation_proofs_keep_exact_head_receipt_shape
python-tests:tests/suite_resume_test.py (2)
    __main__.ResumeTest.test_metal_collects_failed_suites_until_exact_sequence_done
    __main__.ResumeTest.test_vm_waiter_does_not_score_on_a_failed_suite
python-tests:tests/suite_runner_roles_test.py (3)
    __main__.RunnerRoles.test_only_admitted_role_branches_change_the_runner
    __main__.RunnerRoles.test_pid_one_bodies_equal_main
    __main__.RunnerRoles.test_sequence_has_only_the_two_d4_role_gates
python-tests:tests/ui_app_control_test.py (6)
    __main__.Controls.test_answer_replay_does_not_recapture_the_same_tree
    __main__.Controls.test_modifier_release_after_last_window_closes
    __main__.Controls.test_peer_checks_share_one_tree_snapshot
    __main__.Controls.test_pointer_waits_and_capture_are_reported
    __main__.Controls.test_ready_resize_receipts_do_not_sleep
    __main__.Controls.test_tree_capture_avoids_pixels_but_frame_capture_keeps_them
python-tests:tests/ui_control_watchdogs_test.py (2)
    __main__.ControlWatchdogs.test_peer_inventory_and_ten_second_watchdogs
    __main__.ControlWatchdogs.test_watchdog_durations_survive_forks
python-tests:tests/uitest_startup_success_test.py (2)
    __main__.StartupSuccess.test_every_start_reports_one_bounded_phase_line
    __main__.StartupSuccess.test_startup_verdict_measurement_boundaries
python-tests:tests/wm_pointer_removal_test.py (2)
    __main__.PointerRemoval.test_manifest_capture_passes
    __main__.PointerRemoval.test_scorer_uses_manifest_size_instead_of_another_literal
python-sdk:sdk/tests/build_root_test.py (4)
    __main__.LocalPathScanTests.test_library_code_text_fails_in_the_rlibs
    __main__.LocalPathScanTests.test_library_text_fails_anywhere_else
    __main__.LocalPathScanTests.test_library_text_passes_in_the_sysroot_rlibs
    __main__.LocalPathScanTests.test_other_home_paths_fail_in_the_rlibs
rust-root-tests:block_request_lifetime_structure (3)
    driver_guard_wedge_call_population_is_pinned
    driver_completion_wait_population_is_pinned
    every_wedged_driver_gate_refuses_inside_lock
rust-root-tests:breengel_gpu_only (2)
    png_encoder_is_unreachable_from_upload_capable_crates
    production_dependencies_and_upload_sites_are_gpu_only
rust-root-tests:bwm_input_backlog_structure (2)
    close_survives_overflow_and_retries_until_the_client_drains
    a_slow_client_receives_discrete_events_in_order_and_motion_keeps_barriers
rust-root-tests:context_restore_structure (5)
    inline_schedule_trampoline_retains_the_redundant_elr_guard
    fatal_exception_reports_never_take_blocking_scheduler_accessors
    fatal_scheduler_census_m_a_rejects_blocking_call_at_fixed_site
    fatal_scheduler_census_m_b_rejects_blocking_call_in_direct_fatal_callee
    fatal_scheduler_census_m_e_rejects_blocking_call_in_transitive_callee
rust-root-tests:exec_lock_order_structure (3)
    exec_smoke_is_wired_into_both_boot_paths
    negative_sys_execv_with_frame_apply_before_drop_is_rejected
    negative_sys_execv_with_frame_missing_drop_is_rejected
rust-root-tests:green_program_envelope_structure (5)
    x86_syscall_dispatch_enosys_stubs_are_exactly_gettime
    item5_mutation_proof
    x86_tty_oracle_runs_with_no_persistent_background_process
    aarch64_tty_oracle_runs_with_exactly_one_persistent_background_process
    item1_mutation_proof
rust-root-tests:gt710_c2_test (2)
    c3_pll_coefficients_and_lock_before_source_at_the_three_authorized_targets
    coefficients_match_original_nouveau_for_both_targets
rust-root-tests:gt710_modeset_test (2)
    captured_sink_selects_preferred_detailed_timing_despite_faster_established_mode
    captured_sink_uses_preferred_raster_and_exact_fractional_pll
rust-root-tests:init_desktop_structure (4)
    supervised_bwm_forwards_its_startup_banner
    desktop_is_shared_and_does_not_start_gettys
    supervised_bwm_forwards_measured_check_costs
    supervised_desktop_errors_are_not_hidden_by_stdout_filtering
rust-root-tests:input_replay_worker (2)
    mailbox_keeps_scheduler_queries_lock_free_and_serializes_transactions
    sigkill_after_take_keeps_worker_custody_until_answer
rust-root-tests:loopback_pump_structure (3)
    pinned_hold_credits_deliver_once_on_the_home_cpu
    forced_stalled_home_retention
    forced_offline_home_declines_retention
rust-root-tests:sdk_isolation (6)
    __main__.LocalPathScanTests.test_library_code_text_fails_in_the_rlibs
    __main__.LocalPathScanTests.test_library_text_fails_anywhere_else
    __main__.LocalPathScanTests.test_library_text_passes_in_the_sysroot_rlibs
    __main__.LocalPathScanTests.test_other_home_paths_fail_in_the_rlibs
    sdk_host_tools
    only_the_sdk_suite_reaches_the_sdk
rust-root-tests:service_logs_recovery (6)
    recovers_interrupted_rotation
    ring_overrun_is_reported
    external_log_changes_do_not_strand_the_cursor
    failed_cursor_publish_rolls_back_real_rotation_and_restores_partial_input
    recovers_unpublished_append_and_keeps_stopped_records
    truncates_torn_line
rust-root-tests:strand_handoff_structure (2)
    injection_stimulus_default_is_idle_gated_and_live_widening_is_cfg_only
    strand_handoff_structure_is_pinned_without_line_numbers
rust-root-tests:teardown_structure (4)
    external_schedule_from_kernel_calls_keep_reclamation_off_blocked_handoffs
    box_leak_box_new_census_is_empty_and_nonvacuous
    keyed_row_lookups_go_through_the_tombstone_predicates
    drop_body_static_locks_are_irqsafe_by_derived_census
rust-root-tests:ttbr0_shadow_reconciliation_structure (2)
    the_asid_tag_is_constructed_in_one_place
    every_shadow_publish_has_an_accounted_asid
rust-root-tests:tty_irq_pm_structure (2)
    every_tty_input_irq_handler_is_free_of_a_blocking_acquisition
    deliberately_broken_copies_redden_the_rules
rust-toolchain:bcc (4)
    bitfields_and_packed_bcc_to_clang
    va_arg_after_gp_exhaustion
    struct_int_double_by_value_bcc_to_clang
    x87_return_roundtrip
rust-toolchain:bld (3)
    r_keeps_relocations_rebased
    relocatable_nostdlib_keeps_explicit_archive_inputs
    r_output_links_like_its_parts
rust-toolchain:bmake (3)
    phases_chain_from_predecessor_hashes
    object_group_chain_equals_directory_goal
    mac_hosted_build_lists_same_applets
rust-crates:libs/ld-breenix (10)
    ld_breenix_is_self_contained_dyn
    aarch64::ld_breenix_is_self_contained_dyn
    relocate_is_error_not_panic
    aarch64::tls_kinds_resolve_aarch64
    aarch64::relocate_is_error_not_panic
    libc_host::dlsym_follows_scope_order
    aarch64::two_dso_fixture_resolves_every_value_aarch64
    dtpmod64_gets_module_id
    two_dso_fixture_resolves_every_value
    executable_relocates_from_mapped_metadata
```

### Not run, with the reason

| Group | Path | Reason |
| --- | --- | --- |
| python-tests | `tests/a3_qemu_blob_cache_test.py` | clean-room: reads QEMU implementation source and headers (DEV-56(2c)) |
| python-tests | `tests/a3_qemu_egl_init_test.py` | clean-room: reads QEMU implementation source and headers (DEV-56(2c)) |
| python-tests | `tests/a3_qemu_renderer_test.py` | clean-room: reads QEMU implementation source (DEV-56(2c)) |
| python-tests | `tests/busybox_diff_test.py` | clean-room: extracts BusyBox's diff.c from the vendored archive and splices its text into a host program (DEV-56(2c)) |
| python-tests | `tests/gt710_synthetic.py` | helper module imported by the gt710_memx tests |
| python-tests | `tests/vigil_record_fixture.py` | helper module imported by the Vigil record tests |
| python-toolchain | `toolchain/tests/bas/aarch64_integer.py` | helper module with no entry point |
| python-toolchain | `toolchain/tests/bas/aarch64_memory.py` | helper module with no entry point |
| python-toolchain | `toolchain/tests/bas/integer.py` | helper module with no entry point |
| python-toolchain | `toolchain/tests/bas_kernel/compare.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bas_kernel/compare_a64.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/aarch64_return_42_exit_status.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/constraint_paragraphs.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/gnu.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/libc_suite.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/linux_dev_aarch64.py` | helper module with no entry point |
| python-toolchain | `toolchain/tests/bcc/return_42_exit_status.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/scalar_calls.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/stages_agree_bytewise.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/busybox_sh/run.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/cconf/run.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/elfcheck/fixtures.py` | helper module with no entry point |
| python-toolchain | `toolchain/tests/elfcheck/fixtures_exec.py` | helper module with no entry point |
| python-toolchain | `toolchain/tests/elfcheck/write_fixtures.py` | driven by a toolchain Cargo test, which passes its inputs |
| python-toolchain | `toolchain/tests/bcc/aggregates.py` | takes a case list; driven by toolchain/tests/bcc/c17_corpus.py |
| python-toolchain | `toolchain/tests/busybox_sh/audit.py` | takes a mode and two directories; driven by toolchain/tests/busybox_sh/check_receipts.sh |
| python-toolchain | `toolchain/tests/busybox_sh/check_image_parity.py` | takes six positional inputs; driven by toolchain/tests/busybox_sh/run_image_checks.sh |
| python-toolchain | `toolchain/tests/cconf/fake_cc.py` | fixture compiler driven by toolchain/tests/cconf/run.py |
| python-tests | `tests/persistent_install/paired_image.py` | helper driven by tests/persistent_install/paired_image.rs |
| rust-root-units | `kernel` | no host target; the kernel-* groups build it and tools/*-host-tests test it |
| rust-crates | `libs/libc/ctest` | the vendored rust-lang libc crate's header-test generator; tests the host platform's C library, not Breenix's |
| rust-crates | `libs/libc/ctest-test` | the vendored rust-lang libc crate's header-test generator; tests the host platform's C library, not Breenix's |
| rust-crates | `libs/libc/libc-test` | the vendored rust-lang libc crate's binding test against the host's C headers; tests macOS's C library, not Breenix's |

### Files the run left in the worktree

```text
 M libs/libicon/Cargo.lock
?? libs/bgl/Cargo.lock
?? libs/breengel/Cargo.lock
?? libs/libimg-encode/Cargo.lock
?? libs/libuitest/Cargo.lock
```

### Run records for checks that have since left the tree

- `rust-root-tests:frame_allocator_contiguous`: pass

<!-- host-checks:end -->
